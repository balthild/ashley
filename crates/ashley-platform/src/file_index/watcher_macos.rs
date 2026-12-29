//! Multi-volume macOS `FSEvents` watcher with per-device persistent event IDs.
//!
//! Uses `FSEventStreamCreateRelativeToDevice` scheduled on a serial
//! `QOS_CLASS_UTILITY` GCD queue (zero idle threads, safe on File Provider
//! paths where `open()` + `DispatchSource` can hang). Each mounted volume
//! covered by `FileIndexConfig::roots` (including nested mounts such as a
//! separate case-sensitive APFS volume mounted at `~/Projects`) gets its own
//! stream keyed by `(dev_t, volume_uuid)` so offline changes catch up cleanly
//! via `sinceWhen` across restarts.

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::{self, NonNull};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use objc2_core_foundation::{CFArray, CFRetained, CFString};
use objc2_core_services::{
	ConstFSEventStreamRef, FSEventStreamCallback, FSEventStreamContext, FSEventStreamCreateFlags,
	FSEventStreamEventFlags, FSEventStreamEventId, FSEventStreamGetLatestEventId,
	FSEventStreamInvalidate, FSEventStreamRef, FSEventStreamRelease, FSEventStreamStart,
	FSEventStreamStop, FSEventsGetCurrentEventId, kFSEventStreamCreateFlagFileEvents,
	kFSEventStreamCreateFlagWatchRoot, kFSEventStreamEventFlagEventIdsWrapped,
	kFSEventStreamEventFlagHistoryDone, kFSEventStreamEventFlagItemCloned,
	kFSEventStreamEventFlagItemCreated, kFSEventStreamEventFlagItemModified,
	kFSEventStreamEventFlagItemRemoved, kFSEventStreamEventFlagItemRenamed,
	kFSEventStreamEventFlagKernelDropped, kFSEventStreamEventFlagMount,
	kFSEventStreamEventFlagMustScanSubDirs, kFSEventStreamEventFlagRootChanged,
	kFSEventStreamEventFlagUnmount, kFSEventStreamEventFlagUserDropped,
};

use crate::file_index::service::WatchBatch;
use crate::file_index::{FileIndexConfig, VolumeCursor};

const FSEVENT_STREAM_EVENT_ID_SINCE_NOW: FSEventStreamEventId = u64::MAX;
const QOS_CLASS_UTILITY: u32 = 0x11;
const DISPATCH_TIME_NOW: u64 = 0;
const FSEVENTS_LATENCY_SECS: f64 = 0.25;
const BATCH_DEBOUNCE: Duration = Duration::from_millis(300);
const APFS_DATA_VOLUME_PREFIX: &str = "/System/Volumes/Data";

const SUBTREE_RESCAN_FLAGS: FSEventStreamEventFlags = kFSEventStreamEventFlagMustScanSubDirs
	| kFSEventStreamEventFlagUserDropped
	| kFSEventStreamEventFlagKernelDropped
	| kFSEventStreamEventFlagEventIdsWrapped;

const TOPOLOGY_FLAGS: FSEventStreamEventFlags = kFSEventStreamEventFlagRootChanged
	| kFSEventStreamEventFlagMount
	| kFSEventStreamEventFlagUnmount;

const STRUCTURAL_ITEM_FLAGS: FSEventStreamEventFlags = kFSEventStreamEventFlagItemCreated
	| kFSEventStreamEventFlagItemRemoved
	| kFSEventStreamEventFlagItemRenamed
	| kFSEventStreamEventFlagItemCloned;

type DispatchQueue = *mut c_void;
type DispatchQueueAttr = *mut c_void;
type DispatchTime = u64;
type DispatchFunction = unsafe extern "C" fn(*mut c_void);

unsafe extern "C" {
	fn dispatch_queue_attr_make_with_qos_class(
		attr: DispatchQueueAttr,
		qos_class: u32,
		relative_priority: c_int,
	) -> DispatchQueueAttr;
	fn dispatch_queue_create(label: *const c_char, attr: DispatchQueueAttr) -> DispatchQueue;
	fn dispatch_release(object: *mut c_void);
	fn dispatch_time(when: DispatchTime, delta: i64) -> DispatchTime;
	fn dispatch_after_f(
		when: DispatchTime,
		queue: DispatchQueue,
		context: *mut c_void,
		work: DispatchFunction,
	);
	fn FSEventStreamCreateRelativeToDevice(
		allocator: *const c_void,
		callback: FSEventStreamCallback,
		context: *mut FSEventStreamContext,
		device_to_watch: libc::dev_t,
		paths_to_watch_relative_to_device: *const c_void,
		since_when: FSEventStreamEventId,
		latency: f64,
		flags: FSEventStreamCreateFlags,
	) -> FSEventStreamRef;
	fn FSEventStreamSetDispatchQueue(stream_ref: FSEventStreamRef, queue: DispatchQueue);
	fn FSEventsCopyUUIDForDevice(dev: libc::dev_t) -> *const c_void;
	fn FSEventsGetLastEventIdForDeviceBeforeTime(dev: libc::dev_t, time: f64)
	-> FSEventStreamEventId;
	fn CFAbsoluteTimeGetCurrent() -> f64;
	fn CFUUIDCreateString(allocator: *const c_void, uuid: *const c_void)
	-> Option<NonNull<CFString>>;
	fn CFRelease(cf: *const c_void);
}

#[derive(Debug, Clone)]
struct WatchedTarget {
	dev: libc::dev_t,
	mount_point: PathBuf,
	volume_uuid: String,
	/// Single path relative to `mount_point` (Apple's `FSEventStreamCreateRelativeToDevice`
	/// accepts at most one path per stream).
	relative_path: String,
	/// Canonical host path corresponding to `mount_point.join(relative_path)`.
	canonical_root: PathBuf,
	/// Configured (un-canonicalized) root path as indexed in `FileIndex` (for example
	/// `/var/folders/...` when macOS canonicalizes it to `/private/var/folders/...`).
	indexed_root: PathBuf,
}

/// Discovers every mounted volume touched by `roots` (including nested volume mounts
/// underneath a root such as a separate APFS volume at `~/Projects`) and returns a
/// conservative pre-scan [`VolumeCursor`] for each unique volume.
pub fn discover_current_volume_cursors(roots: &[PathBuf]) -> Vec<VolumeCursor> {
	let targets = discover_watched_targets(roots);
	let mut seen_mounts: HashSet<String> = HashSet::new();
	let mut cursors = Vec::new();
	let now_cf = unsafe { CFAbsoluteTimeGetCurrent() };

	for target in targets {
		let mount_str = target.mount_point.to_string_lossy().into_owned();
		if !seen_mounts.insert(mount_str.clone()) {
			continue;
		}
		let event_id = current_device_event_id(target.dev, now_cf);
		cursors.push(VolumeCursor {
			mount_point: mount_str,
			volume_uuid: target.volume_uuid,
			last_event_id: event_id,
		});
	}
	cursors
}

fn current_device_event_id(dev: libc::dev_t, now_cf: f64) -> u64 {
	// SAFETY: `FSEventsGetLastEventIdForDeviceBeforeTime` is a pure query against
	// `fseventsd` returning a conservative event ID for `dev`.
	let id = unsafe { FSEventsGetLastEventIdForDeviceBeforeTime(dev, now_cf) };
	if id == 0 || id == FSEVENT_STREAM_EVENT_ID_SINCE_NOW {
		// SAFETY: `FSEventsGetCurrentEventId` has no preconditions.
		unsafe { FSEventsGetCurrentEventId() }
	} else {
		id
	}
}

fn volume_uuid_for_device(dev: libc::dev_t) -> Option<String> {
	// SAFETY: `FSEventsCopyUUIDForDevice` returns a retained `CFUUIDRef` or NULL.
	let uuid_ref = unsafe { FSEventsCopyUUIDForDevice(dev) };
	if uuid_ref.is_null() {
		return None;
	}
	// SAFETY: `uuid_ref` is a valid non-null `CFUUIDRef`; both `CFUUIDCreateString`
	// result and `uuid_ref` are properly released.
	let cf_str = unsafe {
		let ptr = CFUUIDCreateString(ptr::null(), uuid_ref);
		CFRelease(uuid_ref);
		ptr.map(|nn| CFRetained::from_raw(nn))
	}?;
	Some(cf_str.to_string())
}

fn stat_dev(path: &Path) -> Option<libc::dev_t> {
	let cpath = CString::new(path.as_os_str().as_bytes()).ok()?;
	let mut st: libc::stat = unsafe { std::mem::zeroed() };
	// SAFETY: `cpath` is NUL-terminated and `st` is valid writable memory.
	let rc = unsafe { libc::stat(cpath.as_ptr(), &raw mut st) };
	if rc == 0 { Some(st.st_dev) } else { None }
}

fn statfs_mount_point(path: &Path) -> Option<PathBuf> {
	let cpath = CString::new(path.as_os_str().as_bytes()).ok()?;
	let mut sfs: libc::statfs = unsafe { std::mem::zeroed() };
	// SAFETY: `cpath` is NUL-terminated and `sfs` is valid writable memory.
	let rc = unsafe { libc::statfs(cpath.as_ptr(), &raw mut sfs) };
	if rc != 0 {
		return None;
	}
	// SAFETY: `f_mntonname` is a NUL-terminated C string filled by `statfs`.
	let raw = unsafe { CStr::from_ptr(sfs.f_mntonname.as_ptr()) }
		.to_string_lossy()
		.into_owned();
	Some(normalize_mount_point(&raw))
}

fn normalize_mount_point(raw: &str) -> PathBuf {
	if raw == APFS_DATA_VOLUME_PREFIX {
		PathBuf::from("/")
	} else if let Some(rest) = raw.strip_prefix(APFS_DATA_VOLUME_PREFIX)
		&& rest.starts_with('/')
	{
		PathBuf::from(rest)
	} else {
		PathBuf::from(raw)
	}
}

fn enumerate_local_mount_points() -> Vec<PathBuf> {
	// SAFETY: Passing NULL retrieves the current number of mounted filesystems.
	let count = unsafe { libc::getfsstat(ptr::null_mut(), 0, libc::MNT_NOWAIT) };
	if count <= 0 {
		return Vec::new();
	}
	let cap = count as usize + 8;
	let mut buf: Vec<libc::statfs> = vec![unsafe { std::mem::zeroed() }; cap];
	let buf_bytes = (cap * std::mem::size_of::<libc::statfs>()) as c_int;
	// SAFETY: `buf` has room for `cap` `statfs` structs.
	let filled = unsafe { libc::getfsstat(buf.as_mut_ptr(), buf_bytes, libc::MNT_NOWAIT) };
	if filled <= 0 {
		return Vec::new();
	}

	let mut mounts = Vec::with_capacity(filled as usize);
	for entry in &buf[..filled as usize] {
		if (entry.f_flags & (libc::MNT_LOCAL as u32)) == 0 {
			continue;
		}
		// SAFETY: `f_mntonname` is a NUL-terminated C string filled by `getfsstat`.
		let raw = unsafe { CStr::from_ptr(entry.f_mntonname.as_ptr()) }
			.to_string_lossy()
			.into_owned();
		mounts.push(normalize_mount_point(&raw));
	}
	mounts
}

fn discover_watched_targets(roots: &[PathBuf]) -> Vec<WatchedTarget> {
	let all_mounts = enumerate_local_mount_points();
	let mut targets: Vec<WatchedTarget> = Vec::new();
	let mut seen_keys: HashSet<(libc::dev_t, String)> = HashSet::new();

	for root in roots {
		if !root.is_dir() {
			continue;
		}
		let canonical = std::fs::canonicalize(root).unwrap_or_else(|_| root.clone());
		if let Some(dev) = stat_dev(&canonical)
			&& let Some(mount_point) = statfs_mount_point(&canonical)
			&& let Some(uuid) = volume_uuid_for_device(dev)
		{
			let rel = relative_to_mount(&canonical, &mount_point);
			if seen_keys.insert((dev, rel.clone())) {
				targets.push(WatchedTarget {
					dev,
					mount_point,
					volume_uuid: uuid,
					relative_path: rel,
					canonical_root: canonical.clone(),
					indexed_root: root.clone(),
				});
			}
		}

		// Discover any nested local volumes mounted underneath `root` (such as a
		// dedicated case-sensitive APFS volume mounted at `~/Projects`).
		for mount in &all_mounts {
			if mount == &canonical || !mount.starts_with(&canonical) {
				continue;
			}
			if let Some(dev) = stat_dev(mount)
				&& let Some(uuid) = volume_uuid_for_device(dev)
				&& seen_keys.insert((dev, String::new()))
			{
				let indexed_mount = mount
					.strip_prefix(&canonical)
					.map(|rel| root.join(rel))
					.unwrap_or_else(|_| mount.clone());
				targets.push(WatchedTarget {
					dev,
					mount_point: mount.clone(),
					volume_uuid: uuid,
					relative_path: String::new(),
					canonical_root: mount.clone(),
					indexed_root: indexed_mount,
				});
			}
		}
	}

	targets
}

fn relative_to_mount(path: &Path, mount_point: &Path) -> String {
	match path.strip_prefix(mount_point) {
		Ok(rel) => rel.to_string_lossy().trim_matches('/').to_owned(),
		Err(_) => String::new(),
	}
}

/// Active multi-volume macOS `FSEvents` watcher handle.
pub struct MacFileIndexWatcher {
	streams: Vec<FSEventStreamRef>,
	context: Arc<MultiStreamContext>,
}

// SAFETY: `FSEventStreamRef`s are only mutated on `&mut self` / `Drop` to stop,
// invalidate, and release them; shared state inside `MultiStreamContext` is Mutex-protected.
unsafe impl Send for MacFileIndexWatcher {}

impl MacFileIndexWatcher {
	/// Starts per-volume `FSEventStreamCreateRelativeToDevice` streams for all volumes
	/// under `config.roots`, resuming from matching persisted `saved_cursors` (`sinceWhen`)
	/// and immediately notifying the callback if any volume UUID changed or newly mounted.
	pub fn start<F>(
		config: &FileIndexConfig,
		saved_cursors: &[VolumeCursor],
		on_batch: F,
	) -> Result<Self, &'static str>
	where
		F: Fn(WatchBatch) + Send + Sync + 'static,
	{
		let targets = discover_watched_targets(&config.roots);
		if targets.is_empty() {
			return Err("no watchable macOS volumes found");
		}

		let queue = create_utility_serial_queue();
		if queue.is_null() {
			return Err("failed to create GCD dispatch queue");
		}

		let saved_by_mount: HashMap<&str, &VolumeCursor> = saved_cursors
			.iter()
			.map(|c| (c.mount_point.as_str(), c))
			.collect();

		let mut initial_cursors: HashMap<String, VolumeCursor> = HashMap::new();
		let mut initial_rescans: Vec<PathBuf> = Vec::new();
		let now_cf = unsafe { CFAbsoluteTimeGetCurrent() };

		let mut stream_specs: Vec<(WatchedTarget, FSEventStreamEventId)> = Vec::new();
		for target in targets {
			let mount_str = target.mount_point.to_string_lossy().into_owned();
			let since_when = match saved_by_mount.get(mount_str.as_str()) {
				Some(saved) if saved.volume_uuid == target.volume_uuid && saved.last_event_id > 0 => {
					initial_cursors.insert(mount_str, (*saved).clone());
					saved.last_event_id
				}
				_ => {
					let cur_id = current_device_event_id(target.dev, now_cf);
					initial_cursors.insert(
						mount_str,
						VolumeCursor {
							mount_point: target.mount_point.to_string_lossy().into_owned(),
							volume_uuid: target.volume_uuid.clone(),
							last_event_id: cur_id,
						},
					);
					if !saved_cursors.is_empty() {
						// Volume newly appeared or its FSEvents UUID rotated while offline.
						initial_rescans.push(target.indexed_root.clone());
					}
					FSEVENT_STREAM_EVENT_ID_SINCE_NOW
				}
			};
			stream_specs.push((target, since_when));
		}

		// Any previously persisted volume that is no longer mounted under roots needs pruning.
		for saved in saved_cursors {
			if !initial_cursors.contains_key(&saved.mount_point) {
				let mp = PathBuf::from(&saved.mount_point);
				if config.enclosing_root(&mp).is_some() {
					initial_rescans.push(mp);
				}
			}
		}

		let shared = Arc::new(MultiStreamContext {
			config: config.clone(),
			queue,
			state: Mutex::new(PendingBatchState {
				stopped: false,
				generation: 0,
				dirty_paths: HashSet::new(),
				rescan_subtrees: initial_rescans.into_iter().collect(),
				full_rescan: false,
				cursors: initial_cursors,
				history_done: false,
			}),
			callback: Mutex::new(Some(Box::new(on_batch))),
		});

		let mut streams = Vec::with_capacity(stream_specs.len());
		for (target, since_when) in stream_specs {
			let cf_path = CFString::from_str(&target.relative_path);
			let cf_refs = [&*cf_path];
			let paths_array = CFArray::from_objects(&cf_refs);

			let per_stream = Arc::new(StreamBinding {
				mount_point: target.mount_point,
				canonical_root: target.canonical_root,
				indexed_root: target.indexed_root,
				volume_uuid: target.volume_uuid,
				shared: Arc::clone(&shared),
			});

			let mut stream_ctx = FSEventStreamContext {
				version: 0,
				info: Arc::as_ptr(&per_stream).cast_mut().cast::<c_void>(),
				retain: Some(retain_stream_binding),
				release: Some(release_stream_binding),
				copyDescription: None,
			};

			let flags: FSEventStreamCreateFlags =
				kFSEventStreamCreateFlagFileEvents | kFSEventStreamCreateFlagWatchRoot;

			// SAFETY: `paths_array` holds a single valid `CFString`, `stream_ctx` retains/releases
			// `Arc<StreamBinding>`, and `fsevent_callback` matches `FSEventStreamCallback`.
			let stream = unsafe {
				FSEventStreamCreateRelativeToDevice(
					ptr::null(),
					Some(fsevent_callback),
					&raw mut stream_ctx,
					target.dev,
					(paths_array.as_opaque() as *const objc2_core_foundation::CFArray).cast(),
					since_when,
					FSEVENTS_LATENCY_SECS,
					flags,
				)
			};
			if stream.is_null() {
				continue;
			}

			// SAFETY: `stream` and `queue` are both valid and non-null.
			unsafe {
				FSEventStreamSetDispatchQueue(stream, queue);
			}
			// SAFETY: `stream` is scheduled on `queue`.
			if unsafe { FSEventStreamStart(stream) } {
				streams.push(stream);
			} else {
				unsafe {
					FSEventStreamInvalidate(stream);
					FSEventStreamRelease(stream);
				}
			}
		}

		if streams.is_empty() {
			shared.stop();
			return Err("failed to start any macOS FSEvents stream");
		}

		// Flush initial rescan notices immediately if any offline volume appeared/disappeared.
		let has_initial = shared
			.state
			.lock()
			.map(|s| !s.rescan_subtrees.is_empty())
			.unwrap_or(false);
		if has_initial {
			shared.schedule_debounced_flush();
		}

		Ok(Self {
			streams,
			context: shared,
		})
	}

	/// Stops and releases all active `FSEvents` streams.
	pub fn stop(&mut self) {
		for stream in self.streams.drain(..) {
			// SAFETY: each stream was started and is stopped/invalidated before release.
			unsafe {
				FSEventStreamStop(stream);
				FSEventStreamInvalidate(stream);
				FSEventStreamRelease(stream);
			}
		}
		self.context.stop();
	}
}

impl Drop for MacFileIndexWatcher {
	fn drop(&mut self) {
		self.stop();
	}
}

type BatchCallback = Box<dyn Fn(WatchBatch) + Send + Sync>;

struct PendingBatchState {
	stopped: bool,
	generation: u64,
	dirty_paths: HashSet<PathBuf>,
	rescan_subtrees: HashSet<PathBuf>,
	full_rescan: bool,
	cursors: HashMap<String, VolumeCursor>,
	history_done: bool,
}

struct MultiStreamContext {
	config: FileIndexConfig,
	queue: DispatchQueue,
	state: Mutex<PendingBatchState>,
	callback: Mutex<Option<BatchCallback>>,
}

// SAFETY: `queue` is an immutable GCD serial queue safe to dispatch to from any thread
// and released once in `Drop`.
unsafe impl Send for MultiStreamContext {}
unsafe impl Sync for MultiStreamContext {}

impl MultiStreamContext {
	fn stop(&self) {
		if let Ok(mut guard) = self.state.lock() {
			guard.stopped = true;
			guard.generation = guard.generation.wrapping_add(1);
			guard.dirty_paths.clear();
			guard.rescan_subtrees.clear();
			guard.full_rescan = false;
		}
		if let Ok(mut guard) = self.callback.lock() {
			let _ = guard.take();
		}
	}

	fn schedule_debounced_flush(self: &Arc<Self>) {
		let generation = {
			let mut guard = match self.state.lock() {
				Ok(g) => g,
				Err(_) => return,
			};
			if guard.stopped {
				return;
			}
			guard.generation = guard.generation.wrapping_add(1);
			guard.generation
		};

		let payload = Box::new(FlushPayload {
			ctx: Arc::clone(self),
			expected_gen: generation,
		});
		let delay_ns = BATCH_DEBOUNCE.as_nanos().min(i64::MAX as u128) as i64;
		// SAFETY: `queue` is valid and `flush_timer_cb` reclaims `payload`.
		unsafe {
			let when = dispatch_time(DISPATCH_TIME_NOW, delay_ns);
			dispatch_after_f(
				when,
				self.queue,
				Box::into_raw(payload).cast::<c_void>(),
				flush_timer_cb,
			);
		}
	}
}

impl Drop for MultiStreamContext {
	fn drop(&mut self) {
		if !self.queue.is_null() {
			// SAFETY: `queue` was created by `dispatch_queue_create` and owned by this context.
			unsafe { dispatch_release(self.queue) };
		}
	}
}

struct StreamBinding {
	mount_point: PathBuf,
	canonical_root: PathBuf,
	indexed_root: PathBuf,
	volume_uuid: String,
	shared: Arc<MultiStreamContext>,
}

struct FlushPayload {
	ctx: Arc<MultiStreamContext>,
	expected_gen: u64,
}

unsafe extern "C-unwind" fn retain_stream_binding(info: *const c_void) -> *const c_void {
	if info.is_null() {
		return ptr::null();
	}
	// SAFETY: `info` originates from `Arc::as_ptr` on a live `Arc<StreamBinding>`.
	unsafe { Arc::increment_strong_count(info.cast::<StreamBinding>()) };
	info
}

unsafe extern "C-unwind" fn release_stream_binding(info: *const c_void) {
	if info.is_null() {
		return;
	}
	// SAFETY: Balances `retain_stream_binding`.
	unsafe { Arc::decrement_strong_count(info.cast::<StreamBinding>()) };
}

unsafe extern "C" fn flush_timer_cb(raw: *mut c_void) {
	if raw.is_null() {
		return;
	}
	// SAFETY: Reclaims the boxed `FlushPayload` scheduled via `dispatch_after_f`.
	let payload = unsafe { Box::from_raw(raw.cast::<FlushPayload>()) };
	let batch = {
		let mut guard = match payload.ctx.state.lock() {
			Ok(g) => g,
			Err(_) => return,
		};
		if guard.stopped || guard.generation != payload.expected_gen {
			return;
		}
		let cursors: Vec<VolumeCursor> = guard.cursors.values().cloned().collect();
		WatchBatch {
			dirty_paths: guard.dirty_paths.drain().collect(),
			rescan_subtrees: guard.rescan_subtrees.drain().collect(),
			full_rescan: std::mem::take(&mut guard.full_rescan),
			volume_cursors: cursors,
			history_done: std::mem::take(&mut guard.history_done),
		}
	};

	if let Ok(cb_guard) = payload.ctx.callback.lock()
		&& let Some(cb) = cb_guard.as_ref()
	{
		cb(batch);
	}
}

unsafe extern "C-unwind" fn fsevent_callback(
	stream_ref: ConstFSEventStreamRef,
	client_callback_info: *mut c_void,
	num_events: usize,
	event_paths: NonNull<c_void>,
	event_flags: NonNull<FSEventStreamEventFlags>,
	event_ids: NonNull<FSEventStreamEventId>,
) {
	if client_callback_info.is_null() || num_events == 0 {
		return;
	}

	// SAFETY: `client_callback_info` is retained by `FSEventStream` for the stream's lifetime.
	let binding = unsafe { &*client_callback_info.cast::<StreamBinding>() };
	let paths_ptr = event_paths.as_ptr().cast::<*const c_char>();
	// SAFETY: CoreServices guarantees all three arrays have length `num_events`.
	let flags_slice = unsafe { std::slice::from_raw_parts(event_flags.as_ptr(), num_events) };
	let ids_slice = unsafe { std::slice::from_raw_parts(event_ids.as_ptr(), num_events) };
	// SAFETY: `stream_ref` is the live stream invoking this callback.
	let latest_id = unsafe { FSEventStreamGetLatestEventId(stream_ref) };

	let mut should_schedule = false;
	{
		let mut guard = match binding.shared.state.lock() {
			Ok(g) => g,
			Err(_) => return,
		};
		if guard.stopped {
			return;
		}

		let mount_key = binding.mount_point.to_string_lossy().into_owned();
		let mut max_id = latest_id;
		for &eid in ids_slice {
			if eid != FSEVENT_STREAM_EVENT_ID_SINCE_NOW && eid > max_id {
				max_id = eid;
			}
		}
		if max_id > 0 && max_id != FSEVENT_STREAM_EVENT_ID_SINCE_NOW {
			guard.cursors.insert(
				mount_key.clone(),
				VolumeCursor {
					mount_point: mount_key,
					volume_uuid: binding.volume_uuid.clone(),
					last_event_id: max_id,
				},
			);
		}

		for (i, &flags) in flags_slice.iter().enumerate() {
			if (flags & kFSEventStreamEventFlagHistoryDone) != 0 {
				guard.history_done = true;
				should_schedule = true;
				continue;
			}
			if (flags & TOPOLOGY_FLAGS) != 0 {
				guard.full_rescan = true;
				should_schedule = true;
				continue;
			}

			// SAFETY: `paths_ptr[i]` is a NUL-terminated UTF-8 path relative to the device.
			let c_path = unsafe { *paths_ptr.add(i) };
			if c_path.is_null() {
				continue;
			}
			let rel_str = unsafe { CStr::from_ptr(c_path) }.to_string_lossy();
			let canonical_path = resolve_device_relative_path(&binding.mount_point, &rel_str);
			let full_path = map_canonical_to_indexed(
				&canonical_path,
				&binding.canonical_root,
				&binding.indexed_root,
			);

			if (flags & SUBTREE_RESCAN_FLAGS) != 0 {
				let target = if binding.shared.config.tracks_path(&full_path) {
					full_path
				} else {
					binding.indexed_root.clone()
				};
				guard.rescan_subtrees.insert(target);
				should_schedule = true;
				continue;
			}

			// Historical events often have directory-level flags (no file-event bits);
			// live file events carry structural flags. Skip pure metadata/content noise
			// (such as plain in-place file writes where only `ItemModified` is set).
			let is_structural = (flags & STRUCTURAL_ITEM_FLAGS) != 0;
			let is_dir_history =
				flags == 0 || (flags & (STRUCTURAL_ITEM_FLAGS | kFSEventStreamEventFlagItemModified)) == 0;
			if !is_structural && !is_dir_history {
				continue;
			}

			if binding.shared.config.tracks_path(&full_path) {
				guard.dirty_paths.insert(full_path);
				should_schedule = true;
			}
		}
	}

	if should_schedule {
		binding.shared.schedule_debounced_flush();
	}
}

fn resolve_device_relative_path(mount_point: &Path, rel: &str) -> PathBuf {
	let trimmed = rel.trim_matches('/');
	if trimmed.is_empty() {
		return mount_point.to_path_buf();
	}
	let stripped = trimmed
		.strip_prefix("System/Volumes/Data/")
		.or_else(|| (trimmed == "System/Volumes/Data").then_some(""))
		.unwrap_or(trimmed);
	if stripped.is_empty() {
		mount_point.to_path_buf()
	} else {
		mount_point.join(stripped)
	}
}

fn map_canonical_to_indexed(
	canonical_path: &Path,
	canonical_root: &Path,
	indexed_root: &Path,
) -> PathBuf {
	if canonical_root != indexed_root
		&& let Ok(rel) = canonical_path.strip_prefix(canonical_root)
	{
		return if rel.as_os_str().is_empty() {
			indexed_root.to_path_buf()
		} else {
			indexed_root.join(rel)
		};
	}
	canonical_path.to_path_buf()
}

fn create_utility_serial_queue() -> DispatchQueue {
	let label = CString::new("com.balthild.ashley.file-index-watcher").expect("static label");
	// SAFETY: Standard libdispatch queue creation with utility QoS.
	unsafe {
		let attr = dispatch_queue_attr_make_with_qos_class(ptr::null_mut(), QOS_CLASS_UTILITY, 0);
		let queue = dispatch_queue_create(label.as_ptr(), attr);
		if !attr.is_null() {
			dispatch_release(attr);
		}
		queue
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn resolves_root_and_nested_mount_relative_paths() {
		assert_eq!(
			resolve_device_relative_path(Path::new("/"), "Users/dev/file.txt"),
			PathBuf::from("/Users/dev/file.txt")
		);
		assert_eq!(
			resolve_device_relative_path(Path::new("/"), "System/Volumes/Data/Users/dev/a.rs"),
			PathBuf::from("/Users/dev/a.rs")
		);
		assert_eq!(
			resolve_device_relative_path(Path::new("/Users/dev/Projects"), "Rust/ashley"),
			PathBuf::from("/Users/dev/Projects/Rust/ashley")
		);
		assert_eq!(
			resolve_device_relative_path(Path::new("/Users/dev/Projects"), ""),
			PathBuf::from("/Users/dev/Projects")
		);
	}

	#[test]
	fn live_and_offline_fsevents_catchup_updates_file_index_service() {
		use std::time::{SystemTime, UNIX_EPOCH};

		use ashley_match::FuzzyPinyin;

		use crate::file_index::FileIndexService;
		use crate::files::FileSearchRequest;

		let nanos = SystemTime::now()
			.duration_since(UNIX_EPOCH)
			.unwrap()
			.as_nanos();
		let base = std::env::temp_dir().join(format!(
			"ashley-fsevents-catchup-{}-{nanos}",
			std::process::id()
		));
		let data_dir = base.join("data");
		let corpus = base.join("corpus");
		std::fs::create_dir_all(corpus.join("notes")).unwrap();
		std::fs::write(corpus.join("notes/initial.txt"), "v1").unwrap();

		let raw_paths = vec![corpus.to_string_lossy().into_owned()];
		let raw_excl: Vec<String> = Vec::new();
		let cfg = FileIndexConfig::from_raw_with_home(&raw_paths, &raw_excl, None);

		// 1. Start service, wait for initial build + live watcher, create a live file.
		let svc1 = FileIndexService::new(data_dir.clone(), cfg.clone());
		svc1.start();
		for _ in 0..100 {
			if svc1.is_ready() {
				break;
			}
			std::thread::sleep(Duration::from_millis(20));
		}
		assert!(svc1.is_ready());

		std::fs::write(corpus.join("notes/live_added.txt"), "live").unwrap();
		let mut saw_live = false;
		for _ in 0..60 {
			let hits = svc1.search(
				&FileSearchRequest {
					query: "live_added".into(),
					paths: raw_paths.clone(),
					excluded_paths: raw_excl.clone(),
					limit: 10,
				},
				FuzzyPinyin::default(),
			);
			if hits.iter().any(|r| r.title == "live_added.txt") {
				saw_live = true;
				break;
			}
			std::thread::sleep(Duration::from_millis(50));
		}
		assert!(
			saw_live,
			"expected live FSEvents watcher to index live_added.txt"
		);

		// 2. Stop svc1 (flushes snapshot + cursors), create a file while offline,
		//    then start svc2 and verify FSEvents sinceWhen catches it up.
		svc1.stop();
		std::fs::write(corpus.join("notes/offline_added.txt"), "offline").unwrap();

		let svc2 = FileIndexService::new(data_dir.clone(), cfg);
		svc2.start();
		let mut saw_offline = false;
		for _ in 0..80 {
			let hits = svc2.search(
				&FileSearchRequest {
					query: "offline_added".into(),
					paths: raw_paths.clone(),
					excluded_paths: raw_excl.clone(),
					limit: 10,
				},
				FuzzyPinyin::default(),
			);
			if hits.iter().any(|r| r.title == "offline_added.txt") {
				saw_offline = true;
				break;
			}
			std::thread::sleep(Duration::from_millis(50));
		}
		assert!(
			saw_offline,
			"expected FSEvents sinceWhen historical catch-up to index offline_added.txt"
		);

		svc2.stop();
		let _ = std::fs::remove_dir_all(&base);
	}
}
