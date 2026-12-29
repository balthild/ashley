//! Live macOS `FSEvents` watcher for installed application directories.
//!
//! Monitors [`watched_app_roots`] using `CoreServices` `FSEvents` scheduled on
//! a serial `QOS_CLASS_UTILITY` GCD queue (zero idle threads, safe on File
//! Provider paths where `open()` + `DispatchSource` can hang). Relevant events
//! (`.app` additions, removals, renames, `Info.plist` / localization updates,
//! nested companion apps, vendor subfolders, symlinks, and Finder Aliases) are
//! filtered and trailing-debounced before notifying callers to refresh the app
//! index.

use std::collections::HashSet;
use std::ffi::{CStr, CString, OsStr, c_char, c_int, c_void};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::ptr::{self, NonNull};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::{fmt, fs};

use objc2_core_foundation::{CFArray, CFString};
use objc2_core_services::{
	ConstFSEventStreamRef, FSEventStreamContext, FSEventStreamCreate, FSEventStreamCreateFlags,
	FSEventStreamEventFlags, FSEventStreamEventId, FSEventStreamInvalidate, FSEventStreamRef,
	FSEventStreamRelease, FSEventStreamStart, FSEventStreamStop, kFSEventStreamCreateFlagFileEvents,
	kFSEventStreamCreateFlagWatchRoot, kFSEventStreamEventFlagEventIdsWrapped,
	kFSEventStreamEventFlagHistoryDone, kFSEventStreamEventFlagItemCloned,
	kFSEventStreamEventFlagItemCreated, kFSEventStreamEventFlagItemFinderInfoMod,
	kFSEventStreamEventFlagItemIsFile, kFSEventStreamEventFlagItemIsSymlink,
	kFSEventStreamEventFlagItemModified, kFSEventStreamEventFlagItemRemoved,
	kFSEventStreamEventFlagItemRenamed, kFSEventStreamEventFlagKernelDropped,
	kFSEventStreamEventFlagMount, kFSEventStreamEventFlagMustScanSubDirs,
	kFSEventStreamEventFlagRootChanged, kFSEventStreamEventFlagUnmount,
	kFSEventStreamEventFlagUserDropped,
};

use crate::macos::apps::{
	DEFAULT_APP_SCAN_MAX_DEPTH, NESTED_APP_SUBDIRS, is_app_bundle_path, resolve_dir_target,
	watched_app_roots,
};
use crate::macos::windows::invalidate_bundle_alias_cache;

/// `kFSEventStreamEventIdSinceNow` from `<CoreServices/FSEvents.h>`.
const FSEVENT_STREAM_EVENT_ID_SINCE_NOW: FSEventStreamEventId = u64::MAX;

/// `QOS_CLASS_UTILITY` from `<sys/qos.h>`.
const QOS_CLASS_UTILITY: u32 = 0x11;

/// `DISPATCH_TIME_NOW` from `<dispatch/time.h>`.
const DISPATCH_TIME_NOW: u64 = 0;

/// Default kernel coalescing latency passed to `FSEventStreamCreate`.
const DEFAULT_FSEVENTS_LATENCY_SECS: f64 = 0.2;

/// Default trailing quiet period after the last relevant event before emitting
/// an [`AppChangeEvent`].
pub const DEFAULT_APP_WATCH_DEBOUNCE: Duration = Duration::from_millis(400);

/// Stream-level flags that always warrant a full application index refresh.
const FULL_RESCAN_FLAGS: FSEventStreamEventFlags = kFSEventStreamEventFlagMustScanSubDirs
	| kFSEventStreamEventFlagUserDropped
	| kFSEventStreamEventFlagKernelDropped
	| kFSEventStreamEventFlagEventIdsWrapped
	| kFSEventStreamEventFlagRootChanged
	| kFSEventStreamEventFlagMount
	| kFSEventStreamEventFlagUnmount;

/// Structural item flags indicating creation, deletion, or move/rename.
const STRUCTURAL_ITEM_FLAGS: FSEventStreamEventFlags = kFSEventStreamEventFlagItemCreated
	| kFSEventStreamEventFlagItemRemoved
	| kFSEventStreamEventFlagItemRenamed;

/// Item flags indicating a `.app` bundle directory or metadata file changed in a
/// way that can affect indexed names, availability, or custom icons.
const BUNDLE_ITEM_FLAGS: FSEventStreamEventFlags = STRUCTURAL_ITEM_FLAGS
	| kFSEventStreamEventFlagItemModified
	| kFSEventStreamEventFlagItemFinderInfoMod
	| kFSEventStreamEventFlagItemCloned;

/// APFS Data volume prefix used on macOS firmlinked `/Applications`.
const APFS_DATA_VOLUME_PREFIX: &str = "/System/Volumes/Data";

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
	// Declared directly so `ashley-platform` does not pull in the `dispatch2` crate.
	fn FSEventStreamSetDispatchQueue(stream_ref: FSEventStreamRef, queue: DispatchQueue);
}

/// Coalesced filesystem change notification emitted by [`AppWatcher`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppChangeEvent {
	/// Specific `.app` bundle paths affected by this debounced batch, when known.
	pub changed_app_paths: Vec<PathBuf>,
	/// Whether a root directory, subfolder, symlink, Finder Alias, or stream-level
	/// rescan flag changed so callers should invalidate all cached app icons.
	pub full_rescan: bool,
}

/// Errors returned when starting an [`AppWatcher`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppWatcherError {
	/// No application directories were provided to watch.
	EmptyRoots,
	/// `FSEventStreamCreate` failed to allocate a stream.
	CreateStreamFailed,
	/// `FSEventStreamStart` failed to activate the stream.
	StartStreamFailed,
}

impl fmt::Display for AppWatcherError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::EmptyRoots => f.write_str("no application directories to watch"),
			Self::CreateStreamFailed => f.write_str("failed to create FSEvents stream"),
			Self::StartStreamFailed => f.write_str("failed to start FSEvents stream"),
		}
	}
}

impl std::error::Error for AppWatcherError {}

/// Live macOS `FSEvents` watcher handle.
///
/// Stopping or dropping the handle stops the underlying `FSEventStream`,
/// invalidates it, and guarantees that no further callbacks execute after
/// [`AppWatcher::stop`] returns.
pub struct AppWatcher {
	stream: Option<FSEventStreamRef>,
	context: Arc<WatcherContext>,
}

// SAFETY: `FSEventStreamRef` is only accessed on `&mut self` / `Drop` to stop,
// invalidate, and release the stream, and `WatcherContext` synchronizes all
// shared state internally.
unsafe impl Send for AppWatcher {}

impl AppWatcher {
	/// Starts watching [`watched_app_roots`] with [`DEFAULT_APP_WATCH_DEBOUNCE`].
	pub fn start_default<F>(on_change: F) -> Result<Self, AppWatcherError>
	where
		F: Fn(AppChangeEvent) + Send + Sync + 'static,
	{
		let roots = watched_app_roots();
		Self::start_in(&roots, DEFAULT_APP_WATCH_DEBOUNCE, on_change)
	}

	/// Starts watching `roots` with a trailing `debounce` window before invoking
	/// `on_change` on a background utility queue.
	pub fn start_in<F>(
		roots: &[PathBuf],
		debounce: Duration,
		on_change: F,
	) -> Result<Self, AppWatcherError>
	where
		F: Fn(AppChangeEvent) + Send + Sync + 'static,
	{
		if roots.is_empty() {
			return Err(AppWatcherError::EmptyRoots);
		}

		let watched_roots = WatchedRoots::from_roots(roots);
		let cf_paths: Vec<objc2_core_foundation::CFRetained<CFString>> = roots
			.iter()
			.map(|p| CFString::from_str(&p.to_string_lossy()))
			.collect();
		let cf_refs: Vec<&CFString> = cf_paths.iter().map(|s| &**s).collect();
		let paths_array = CFArray::from_objects(&cf_refs);

		let queue = create_utility_serial_queue();
		if queue.is_null() {
			return Err(AppWatcherError::CreateStreamFailed);
		}

		let context = Arc::new(WatcherContext {
			roots: watched_roots,
			queue,
			debounce,
			state: Mutex::new(DebounceState::default()),
			callback: Mutex::new(Some(Box::new(on_change))),
		});

		let mut stream_ctx = FSEventStreamContext {
			version: 0,
			info: Arc::as_ptr(&context).cast_mut().cast::<c_void>(),
			retain: Some(retain_watcher_context),
			release: Some(release_watcher_context),
			copyDescription: None,
		};

		let flags: FSEventStreamCreateFlags =
			kFSEventStreamCreateFlagFileEvents | kFSEventStreamCreateFlagWatchRoot;
		let latency = debounce.as_secs_f64().min(DEFAULT_FSEVENTS_LATENCY_SECS);

		// SAFETY: `paths_array` is a valid `CFArray<CFString>`, `stream_ctx` provides
		// matched `retain`/`release` callbacks for `Arc<WatcherContext>`, and
		// `fsevent_stream_callback` matches `FSEventStreamCallback`'s ABI.
		let stream = unsafe {
			FSEventStreamCreate(
				None,
				Some(fsevent_stream_callback),
				&raw mut stream_ctx,
				paths_array.as_opaque(),
				FSEVENT_STREAM_EVENT_ID_SINCE_NOW,
				latency,
				flags,
			)
		};
		if stream.is_null() {
			return Err(AppWatcherError::CreateStreamFailed);
		}

		// SAFETY: `stream` and `queue` are both valid and non-null.
		unsafe {
			FSEventStreamSetDispatchQueue(stream, queue);
		}

		// SAFETY: `stream` is scheduled on `queue` and ready to start.
		let started = unsafe { FSEventStreamStart(stream) };
		if !started {
			// SAFETY: Unstarted streams must still be invalidated and released.
			unsafe {
				FSEventStreamInvalidate(stream);
				FSEventStreamRelease(stream);
			}
			return Err(AppWatcherError::StartStreamFailed);
		}

		Ok(Self {
			stream: Some(stream),
			context,
		})
	}

	/// Stops watching application directories and releases OS resources.
	///
	/// Must not be invoked synchronously from inside the `on_change` callback.
	pub fn stop(&mut self) {
		if let Some(stream) = self.stream.take() {
			// SAFETY: `stream` is a live started `FSEventStreamRef`. Stopping and
			// invalidating before releasing guarantees no new callbacks are enqueued.
			unsafe {
				FSEventStreamStop(stream);
				FSEventStreamInvalidate(stream);
				FSEventStreamRelease(stream);
			}
		}
		self.context.stop();
	}
}

impl Drop for AppWatcher {
	fn drop(&mut self) {
		self.stop();
	}
}

// MARK: Context and debounced dispatch

type ChangeCallback = Box<dyn Fn(AppChangeEvent) + Send + Sync>;

#[derive(Default)]
struct DebounceState {
	stopped: bool,
	generation: u64,
	changed_app_paths: HashSet<PathBuf>,
	full_rescan: bool,
}

struct WatcherContext {
	roots: WatchedRoots,
	queue: DispatchQueue,
	debounce: Duration,
	state: Mutex<DebounceState>,
	callback: Mutex<Option<ChangeCallback>>,
}

// SAFETY: `queue` is an immutable GCD serial queue pointer that is safe to submit
// work to from any thread and released once in `Drop`.
unsafe impl Send for WatcherContext {}
unsafe impl Sync for WatcherContext {}

impl WatcherContext {
	fn stop(&self) {
		if let Ok(mut guard) = self.state.lock() {
			guard.stopped = true;
			guard.generation = guard.generation.wrapping_add(1);
			guard.changed_app_paths.clear();
			guard.full_rescan = false;
		}
		if let Ok(mut guard) = self.callback.lock() {
			let _ = guard.take();
		}
	}

	fn handle_batch(self: &Arc<Self>, batch: &[(&Path, FSEventStreamEventFlags)]) {
		let mut any_relevant = false;
		let mut batch_full_rescan = false;
		let mut batch_app_paths = Vec::new();

		for &(path, flags) in batch {
			match classify_event(path, flags, &self.roots) {
				EventRelevance::Ignore => {}
				EventRelevance::AppBundle(bundle_path) => {
					any_relevant = true;
					batch_app_paths.push(bundle_path);
				}
				EventRelevance::FullRescan => {
					any_relevant = true;
					batch_full_rescan = true;
				}
			}
		}

		if !any_relevant {
			return;
		}

		let expected_generation = {
			let Ok(mut guard) = self.state.lock() else {
				return;
			};
			if guard.stopped {
				return;
			}
			guard.generation = guard.generation.wrapping_add(1);
			if batch_full_rescan {
				guard.full_rescan = true;
			}
			for path in batch_app_paths {
				guard.changed_app_paths.insert(path);
			}
			guard.generation
		};

		let timer_payload = Box::new(DebounceTimerPayload {
			context: Arc::clone(self),
			expected_generation,
		});
		let delta_ns = i64::try_from(self.debounce.as_nanos()).unwrap_or(i64::MAX);
		// SAFETY: `self.queue` is a valid GCD serial queue owned by `self` (which is
		// kept alive by the `Arc` inside `timer_payload`), and `debounce_timer_callback`
		// reclaims `timer_payload`.
		unsafe {
			let deadline = dispatch_time(DISPATCH_TIME_NOW, delta_ns);
			dispatch_after_f(
				deadline,
				self.queue,
				Box::into_raw(timer_payload).cast::<c_void>(),
				debounce_timer_callback,
			);
		}
	}

	fn flush_if_current(&self, expected_generation: u64) {
		let event = {
			let Ok(mut guard) = self.state.lock() else {
				return;
			};
			if guard.stopped || guard.generation != expected_generation {
				return;
			}
			let mut changed_app_paths: Vec<PathBuf> = guard.changed_app_paths.drain().collect();
			changed_app_paths.sort();
			let full_rescan = std::mem::take(&mut guard.full_rescan);
			AppChangeEvent {
				changed_app_paths,
				full_rescan,
			}
		};

		invalidate_bundle_alias_cache(&event.changed_app_paths, event.full_rescan);

		if let Ok(guard) = self.callback.lock()
			&& let Some(callback) = guard.as_ref()
		{
			callback(event);
		}
	}
}

impl Drop for WatcherContext {
	fn drop(&mut self) {
		if !self.queue.is_null() {
			// SAFETY: `self.queue` was created by `dispatch_queue_create` and owned by
			// this `WatcherContext`.
			unsafe {
				dispatch_release(self.queue);
			}
		}
	}
}

struct DebounceTimerPayload {
	context: Arc<WatcherContext>,
	expected_generation: u64,
}

fn create_utility_serial_queue() -> DispatchQueue {
	let label = CString::new("com.balthild.ashley.app-watcher")
		.expect("static queue label has no interior NUL");
	// SAFETY: Passing `NULL` (`DISPATCH_QUEUE_SERIAL`) to
	// `dispatch_queue_attr_make_with_qos_class` returns a static serial attribute
	// object that does not need to be released.
	unsafe {
		let attr = dispatch_queue_attr_make_with_qos_class(ptr::null_mut(), QOS_CLASS_UTILITY, 0);
		dispatch_queue_create(label.as_ptr(), attr)
	}
}

unsafe extern "C-unwind" fn retain_watcher_context(info: *const c_void) -> *const c_void {
	if !info.is_null() {
		// SAFETY: `info` is the `Arc::as_ptr` of a live `Arc<WatcherContext>`.
		unsafe {
			Arc::increment_strong_count(info.cast::<WatcherContext>());
		}
	}
	info
}

unsafe extern "C-unwind" fn release_watcher_context(info: *const c_void) {
	if !info.is_null() {
		// SAFETY: Balances the `Arc::increment_strong_count` in `retain_watcher_context`.
		unsafe {
			Arc::decrement_strong_count(info.cast::<WatcherContext>());
		}
	}
}

unsafe extern "C" fn debounce_timer_callback(raw_payload: *mut c_void) {
	if raw_payload.is_null() {
		return;
	}
	// SAFETY: `raw_payload` was produced by `Box::into_raw` in `handle_batch` and is
	// invoked exactly once by `dispatch_after_f`.
	let payload = unsafe { Box::from_raw(raw_payload.cast::<DebounceTimerPayload>()) };
	payload
		.context
		.flush_if_current(payload.expected_generation);
}

unsafe extern "C-unwind" fn fsevent_stream_callback(
	_stream_ref: ConstFSEventStreamRef,
	client_callback_info: *mut c_void,
	num_events: usize,
	event_paths: NonNull<c_void>,
	event_flags: NonNull<FSEventStreamEventFlags>,
	_event_ids: NonNull<FSEventStreamEventId>,
) {
	if client_callback_info.is_null() || num_events == 0 {
		return;
	}
	// SAFETY: `client_callback_info` is retained by the `FSEventStream` for the
	// duration of this callback; borrow a temporary `Arc` clone without consuming
	// the stream's strong count.
	let context = unsafe {
		let ptr = client_callback_info.cast::<WatcherContext>();
		Arc::increment_strong_count(ptr);
		Arc::from_raw(ptr)
	};

	// SAFETY: Without `kFSEventStreamCreateFlagUseCFTypes`, CoreServices passes
	// `event_paths` as a `char**` array of `num_events` NUL-terminated POSIX paths,
	// and `event_flags` as a contiguous slice of `num_events` flags.
	let (paths_slice, flags_slice) = unsafe {
		(
			std::slice::from_raw_parts(event_paths.as_ptr().cast::<*const c_char>(), num_events),
			std::slice::from_raw_parts(event_flags.as_ptr(), num_events),
		)
	};

	let mut batch = Vec::with_capacity(num_events);
	for (&raw_path, &flags) in paths_slice.iter().zip(flags_slice.iter()) {
		if raw_path.is_null() {
			continue;
		}
		// SAFETY: Each non-null `eventPaths[i]` entry is a valid NUL-terminated C string.
		let bytes = unsafe { CStr::from_ptr(raw_path) }.to_bytes();
		let path = Path::new(OsStr::from_bytes(bytes));
		batch.push((path, flags));
	}

	context.handle_batch(&batch);
}

// MARK: Event filtering

#[derive(Debug, Clone, PartialEq, Eq)]
enum EventRelevance {
	Ignore,
	AppBundle(PathBuf),
	FullRescan,
}

#[derive(Debug, Clone)]
struct RootAlias {
	match_prefix: PathBuf,
	display_root: PathBuf,
}

#[derive(Debug, Clone)]
struct WatchedRoots {
	/// Ordered from longest `match_prefix` to shortest so nested roots match first.
	aliases: Vec<RootAlias>,
}

impl WatchedRoots {
	fn from_roots(roots: &[PathBuf]) -> Self {
		let mut aliases = Vec::new();
		let mut seen_prefixes = HashSet::new();

		let mut push_alias = |prefix: PathBuf, display: PathBuf| {
			let normalized = strip_trailing_slashes(&prefix);
			if seen_prefixes.insert(normalized.clone()) {
				aliases.push(RootAlias {
					match_prefix: normalized,
					display_root: strip_trailing_slashes(&display),
				});
			}
		};

		for root in roots {
			let display = strip_trailing_slashes(root);
			push_alias(display.clone(), display.clone());

			if let Some(canon) = canonicalize_existing_ancestor(&display) {
				push_alias(canon, display.clone());
			}
			if let Some(resolved) = resolve_dir_target(&display) {
				let resolved_display = strip_trailing_slashes(&resolved);
				push_alias(resolved_display.clone(), resolved_display.clone());
				if let Some(canon) = canonicalize_existing_ancestor(&resolved_display) {
					push_alias(canon, resolved_display);
				}
			}

			// Handle APFS firmlinked `/Applications` if FSEvents reports the Data volume path.
			if let Ok(rel) = display.strip_prefix("/")
				&& !display.starts_with(APFS_DATA_VOLUME_PREFIX)
			{
				let data_vol_path = Path::new(APFS_DATA_VOLUME_PREFIX).join(rel);
				push_alias(data_vol_path, display.clone());
			}
		}

		aliases.sort_by(|a, b| {
			b.match_prefix
				.as_os_str()
				.len()
				.cmp(&a.match_prefix.as_os_str().len())
		});
		Self { aliases }
	}

	fn strip_root<'a>(&self, path: &'a Path) -> Option<(&Path, &'a Path)> {
		for alias in &self.aliases {
			if let Ok(rel) = path.strip_prefix(&alias.match_prefix) {
				return Some((&alias.display_root, rel));
			}
		}
		None
	}
}

fn strip_trailing_slashes(path: &Path) -> PathBuf {
	let raw = path.as_os_str().as_bytes();
	let trimmed = raw
		.iter()
		.rposition(|&b| b != b'/')
		.map_or(raw, |idx| &raw[..=idx]);
	if trimmed.is_empty() {
		PathBuf::from("/")
	} else {
		PathBuf::from(OsStr::from_bytes(trimmed))
	}
}

/// Canonicalizes the deepest existing ancestor of `path` and re-appends any
/// missing tail components so nonexistent roots under symlinked prefixes (such
/// as `/var/folders/...` -> `/private/var/folders/...`) still match FSEvents paths.
fn canonicalize_existing_ancestor(path: &Path) -> Option<PathBuf> {
	let mut tail = Vec::new();
	let mut cur = path;
	loop {
		if let Ok(canon) = fs::canonicalize(cur) {
			let mut rebuilt = canon;
			for comp in tail.into_iter().rev() {
				rebuilt.push(comp);
			}
			return Some(rebuilt);
		}
		let name = cur.file_name()?.to_os_string();
		tail.push(name);
		cur = cur.parent()?;
	}
}

fn classify_event(
	path: &Path,
	flags: FSEventStreamEventFlags,
	roots: &WatchedRoots,
) -> EventRelevance {
	if flags & kFSEventStreamEventFlagHistoryDone != 0 {
		return EventRelevance::Ignore;
	}
	if flags & FULL_RESCAN_FLAGS != 0 {
		return EventRelevance::FullRescan;
	}

	let Some((display_root, rel_path)) = roots.strip_root(path) else {
		// Defensive fallback if macOS reports an unexpected mount alias for a watched root.
		if path.components().any(|c| {
			matches!(c, Component::Normal(s) if !s.as_bytes().starts_with(b".") && is_app_bundle_path(Path::new(s)))
		}) {
			return EventRelevance::FullRescan;
		}
		return EventRelevance::Ignore;
	};

	let components: Vec<&OsStr> = rel_path
		.components()
		.filter_map(|c| match c {
			Component::Normal(name) => Some(name),
			_ => None,
		})
		.collect();

	if components.is_empty() {
		return if flags & STRUCTURAL_ITEM_FLAGS != 0 {
			EventRelevance::FullRescan
		} else {
			EventRelevance::Ignore
		};
	}

	// Find the first `.app` component along the relative path.
	let app_index = components
		.iter()
		.position(|comp| is_app_bundle_path(Path::new(comp)));

	if let Some(idx) = app_index {
		// Reject bundles deeper than `discover_apps`'s scan depth or hidden by dot-prefixes.
		if idx > DEFAULT_APP_SCAN_MAX_DEPTH {
			return EventRelevance::Ignore;
		}
		if components[..=idx]
			.iter()
			.any(|comp| comp.as_bytes().starts_with(b"."))
		{
			return EventRelevance::Ignore;
		}

		let mut bundle_path = display_root.to_path_buf();
		for comp in &components[..=idx] {
			bundle_path.push(comp);
		}
		let inside = &components[idx + 1..];

		if inside.is_empty() {
			if flags != 0 && flags & BUNDLE_ITEM_FLAGS == 0 {
				return EventRelevance::Ignore;
			}
			// Symlinks or Finder Aliases resolve to a target path different from `bundle_path`,
			// so trigger a full icon invalidation rather than only invalidating the link path.
			if flags & (kFSEventStreamEventFlagItemIsSymlink | kFSEventStreamEventFlagItemIsFile) != 0 {
				return EventRelevance::FullRescan;
			}
			return EventRelevance::AppBundle(bundle_path);
		}

		if let Some(nested_relevance) = classify_nested_app_event(&bundle_path, inside, flags) {
			return nested_relevance;
		}

		if is_bundle_metadata_path(inside) {
			if flags != 0 && flags & BUNDLE_ITEM_FLAGS == 0 {
				return EventRelevance::Ignore;
			}
			return EventRelevance::AppBundle(bundle_path);
		}

		return EventRelevance::Ignore;
	}

	// Non-`.app` paths outside any bundle: skip dot-prefixed entries (`.DS_Store`,
	// `.localized`, hidden staging directories) and anything deeper than `max_depth`.
	if components.len() > DEFAULT_APP_SCAN_MAX_DEPTH + 1 {
		return EventRelevance::Ignore;
	}
	if components
		.iter()
		.any(|comp| comp.as_bytes().starts_with(b"."))
	{
		return EventRelevance::Ignore;
	}

	let is_relevant_non_app = flags == 0
		|| (flags & STRUCTURAL_ITEM_FLAGS != 0)
		|| (flags & kFSEventStreamEventFlagItemIsSymlink != 0
			&& flags & kFSEventStreamEventFlagItemModified != 0);

	if is_relevant_non_app {
		EventRelevance::FullRescan
	} else {
		EventRelevance::Ignore
	}
}

/// Checks whether a path inside an `.app` bundle hits one of [`NESTED_APP_SUBDIRS`]
/// (`Contents/Applications` or `Contents/Developer/Applications`).
fn classify_nested_app_event(
	parent_bundle: &Path,
	inside: &[&OsStr],
	flags: FSEventStreamEventFlags,
) -> Option<EventRelevance> {
	for &subdir in NESTED_APP_SUBDIRS {
		let subdir_parts: Vec<&str> = subdir.split('/').collect();
		if inside.len() < subdir_parts.len() {
			continue;
		}
		let matches_prefix = subdir_parts
			.iter()
			.zip(inside.iter())
			.all(|(expected, actual)| actual.as_bytes() == expected.as_bytes());
		if !matches_prefix {
			continue;
		}

		let rest = &inside[subdir_parts.len()..];
		if rest.is_empty() {
			return Some(if flags & STRUCTURAL_ITEM_FLAGS != 0 {
				EventRelevance::FullRescan
			} else {
				EventRelevance::Ignore
			});
		}

		let nested_entry = rest[0];
		if nested_entry.as_bytes().starts_with(b".") {
			return Some(EventRelevance::Ignore);
		}

		if is_app_bundle_path(Path::new(nested_entry)) {
			let nested_inside = &rest[1..];
			let nested_bundle = parent_bundle.join(subdir).join(nested_entry);
			if nested_inside.is_empty() {
				if flags != 0 && flags & BUNDLE_ITEM_FLAGS == 0 {
					return Some(EventRelevance::Ignore);
				}
				if flags & (kFSEventStreamEventFlagItemIsSymlink | kFSEventStreamEventFlagItemIsFile) != 0 {
					return Some(EventRelevance::FullRescan);
				}
				return Some(EventRelevance::AppBundle(nested_bundle));
			}
			if is_bundle_metadata_path(nested_inside) {
				if flags != 0 && flags & BUNDLE_ITEM_FLAGS == 0 {
					return Some(EventRelevance::Ignore);
				}
				return Some(EventRelevance::AppBundle(nested_bundle));
			}
			return Some(EventRelevance::Ignore);
		}

		// Direct symlink or Finder Alias inside `Contents/Applications` (depth 0).
		if rest.len() == 1 && (flags == 0 || flags & STRUCTURAL_ITEM_FLAGS != 0) {
			return Some(EventRelevance::FullRescan);
		}
		return Some(EventRelevance::Ignore);
	}

	None
}

/// Returns whether `inside` (path components beneath a `.app` bundle) points to
/// bundle metadata read by [`crate::macos::apps::inspect_app_bundle`] or a
/// custom Finder icon marker (`Icon\r`).
fn is_bundle_metadata_path(inside: &[&OsStr]) -> bool {
	let parts: Vec<&[u8]> = inside.iter().map(|s| s.as_bytes()).collect();
	match parts.as_slice() {
		// Standard deep macOS bundle (`Contents/Info.plist` + `Contents/Resources/...`)
		[b"Contents", b"Info.plist"]
		| [b"Contents", b"Resources", b"InfoPlist.loctable"]
		// Apple Silicon wrapped iOS/iPadOS bundle (`WrappedBundle/...`)
		| [b"WrappedBundle", b"Info.plist"]
		| [b"WrappedBundle", b"InfoPlist.loctable"]
		// Shallow iOS-style bundle (`Info.plist` at bundle root)
		| [b"Info.plist"]
		| [b"InfoPlist.loctable"]
		// Custom Finder icon file (`Icon\r`)
		| [b"Icon\r"] => true,
		[b"Contents", b"Resources", locale_dir, b"InfoPlist.strings"]
		| [b"WrappedBundle", locale_dir, b"InfoPlist.strings"]
		| [locale_dir, b"InfoPlist.strings"] => is_lproj_dir(locale_dir),
		_ => false,
	}
}

fn is_lproj_dir(name: &[u8]) -> bool {
	if name.starts_with(b".") || name.len() <= b".lproj".len() {
		return false;
	}
	name[name.len() - b".lproj".len()..].eq_ignore_ascii_case(b".lproj")
}

#[cfg(test)]
mod tests {
	use std::sync::mpsc;
	use std::time::{Instant, SystemTime, UNIX_EPOCH};

	use objc2_core_services::{
		kFSEventStreamEventFlagItemInodeMetaMod, kFSEventStreamEventFlagItemIsDir,
		kFSEventStreamEventFlagItemXattrMod,
	};

	use super::*;

	fn unique_temp_dir(prefix: &str) -> PathBuf {
		let nonce = SystemTime::now()
			.duration_since(UNIX_EPOCH)
			.expect("system clock after epoch")
			.as_nanos();
		std::env::temp_dir().join(format!("{prefix}_{}_{}", std::process::id(), nonce))
	}

	#[test]
	fn classifies_relevant_and_noisy_events_accurately() {
		let roots = WatchedRoots::from_roots(&[
			PathBuf::from("/Applications"),
			PathBuf::from("/Users/alice/Applications"),
		]);

		// Noise: `.DS_Store`, `.localized`, hidden dot-apps, deep internals, pure xattr changes.
		assert_eq!(
			classify_event(
				Path::new("/Applications/.DS_Store"),
				kFSEventStreamEventFlagItemModified | kFSEventStreamEventFlagItemIsFile,
				&roots
			),
			EventRelevance::Ignore
		);
		assert_eq!(
			classify_event(
				Path::new("/Applications/.Karabiner-VirtualHIDDevice-Manager.app"),
				kFSEventStreamEventFlagItemCreated | kFSEventStreamEventFlagItemIsDir,
				&roots
			),
			EventRelevance::Ignore
		);
		assert_eq!(
			classify_event(
				Path::new("/Applications/Foo.app/Contents/MacOS/Foo"),
				kFSEventStreamEventFlagItemModified | kFSEventStreamEventFlagItemIsFile,
				&roots
			),
			EventRelevance::Ignore
		);
		assert_eq!(
			classify_event(
				Path::new("/Applications/Foo.app"),
				kFSEventStreamEventFlagItemXattrMod | kFSEventStreamEventFlagItemIsDir,
				&roots
			),
			EventRelevance::Ignore
		);
		assert_eq!(
			classify_event(
				Path::new("/Applications/Vendor/ExistingDir"),
				kFSEventStreamEventFlagItemInodeMetaMod | kFSEventStreamEventFlagItemIsDir,
				&roots
			),
			EventRelevance::Ignore
		);
		// Too deep (depth 3 > max_depth 2).
		assert_eq!(
			classify_event(
				Path::new("/Applications/A/B/C/Deep.app"),
				kFSEventStreamEventFlagItemCreated | kFSEventStreamEventFlagItemIsDir,
				&roots
			),
			EventRelevance::Ignore
		);

		// Direct `.app` changes (create, rename/Trash, metadata, wrapped, shallow, APFS Data prefix).
		assert_eq!(
			classify_event(
				Path::new("/Applications/NewApp.app"),
				kFSEventStreamEventFlagItemCreated | kFSEventStreamEventFlagItemIsDir,
				&roots
			),
			EventRelevance::AppBundle(PathBuf::from("/Applications/NewApp.app"))
		);
		assert_eq!(
			classify_event(
				Path::new("/System/Volumes/Data/Applications/NewApp.app/Contents/Info.plist"),
				kFSEventStreamEventFlagItemModified | kFSEventStreamEventFlagItemIsFile,
				&roots
			),
			EventRelevance::AppBundle(PathBuf::from("/Applications/NewApp.app"))
		);
		assert_eq!(
			classify_event(
				Path::new(
					"/Applications/Vendor/App.app/Contents/Resources/zh-Hans.lproj/InfoPlist.strings"
				),
				kFSEventStreamEventFlagItemModified | kFSEventStreamEventFlagItemIsFile,
				&roots
			),
			EventRelevance::AppBundle(PathBuf::from("/Applications/Vendor/App.app"))
		);
		assert_eq!(
			classify_event(
				Path::new("/Users/alice/Applications/Game.app/WrappedBundle/InfoPlist.loctable"),
				kFSEventStreamEventFlagItemModified | kFSEventStreamEventFlagItemIsFile,
				&roots
			),
			EventRelevance::AppBundle(PathBuf::from("/Users/alice/Applications/Game.app"))
		);
		assert_eq!(
			classify_event(
				Path::new("/Users/alice/Applications/PlayCover/App.app/Info.plist"),
				kFSEventStreamEventFlagItemCreated | kFSEventStreamEventFlagItemIsFile,
				&roots
			),
			EventRelevance::AppBundle(PathBuf::from("/Users/alice/Applications/PlayCover/App.app"))
		);

		// Nested companion apps inside `Contents/Developer/Applications` and `Contents/Applications`.
		assert_eq!(
			classify_event(
				Path::new("/Applications/Xcode.app/Contents/Developer/Applications/Simulator.app"),
				kFSEventStreamEventFlagItemRenamed | kFSEventStreamEventFlagItemIsDir,
				&roots
			),
			EventRelevance::AppBundle(PathBuf::from(
				"/Applications/Xcode.app/Contents/Developer/Applications/Simulator.app"
			))
		);
		assert_eq!(
			classify_event(
				Path::new(
					"/Applications/Xcode.app/Contents/Developer/Applications/Simulator.app/Contents/MacOS/Simulator"
				),
				kFSEventStreamEventFlagItemModified | kFSEventStreamEventFlagItemIsFile,
				&roots
			),
			EventRelevance::Ignore
		);

		// Symlinks, vendor folders, Finder Aliases, and stream-level rescan flags -> FullRescan.
		assert_eq!(
			classify_event(
				Path::new("/Users/alice/Applications/Home Manager Apps"),
				kFSEventStreamEventFlagItemRenamed | kFSEventStreamEventFlagItemIsSymlink,
				&roots
			),
			EventRelevance::FullRescan
		);
		assert_eq!(
			classify_event(
				Path::new("/Applications/Chrome Apps.localized"),
				kFSEventStreamEventFlagItemCreated | kFSEventStreamEventFlagItemIsDir,
				&roots
			),
			EventRelevance::FullRescan
		);
		assert_eq!(
			classify_event(
				Path::new("/Applications/.DS_Store"),
				kFSEventStreamEventFlagMustScanSubDirs,
				&roots
			),
			EventRelevance::FullRescan
		);
		assert_eq!(
			classify_event(
				Path::new("/Users/alice/Applications"),
				kFSEventStreamEventFlagRootChanged,
				&roots
			),
			EventRelevance::FullRescan
		);
	}

	#[test]
	fn live_fsevents_watcher_reports_app_changes_and_ignores_ds_store() {
		let sandbox = unique_temp_dir("ashley_app_watcher_test");
		fs::create_dir_all(&sandbox).expect("create sandbox");

		let (tx, rx) = mpsc::channel::<AppChangeEvent>();
		let mut watcher = AppWatcher::start_in(
			std::slice::from_ref(&sandbox),
			Duration::from_millis(80),
			move |event| {
				let _ = tx.send(event);
			},
		)
		.expect("start FSEvents watcher");

		// Wait briefly for FSEvents stream registration, then create a sentinel
		// `.app` bundle and wait for its notification before testing noise
		// suppression. Because `fseventsd` consumes kernel events asynchronously,
		// `create_dir_all(&sandbox)` can arrive as a delayed root `ItemCreated`
		// (`FullRescan`) after `FSEventStreamStart`; waiting for the sentinel
		// drains any such startup event and proves the stream is live.
		std::thread::sleep(Duration::from_millis(120));
		let warmup_app = sandbox.join("Warmup.app");
		fs::create_dir(&warmup_app).expect("create Warmup.app");
		let warmup_deadline = Instant::now() + Duration::from_secs(3);
		loop {
			let remaining = warmup_deadline.saturating_duration_since(Instant::now());
			assert!(
				!remaining.is_zero(),
				"timed out waiting for FSEvents warmup sentinel"
			);
			let event = rx
				.recv_timeout(remaining)
				.expect("expected FSEvents notification for Warmup.app");
			if event
				.changed_app_paths
				.iter()
				.any(|p| p.ends_with("Warmup.app"))
			{
				break;
			}
		}

		// Writing `.DS_Store` must not trigger a refresh callback.
		fs::write(sandbox.join(".DS_Store"), b"noise").expect("write .DS_Store");
		if let Ok(unexpected) = rx.recv_timeout(Duration::from_millis(450)) {
			panic!(".DS_Store write should be ignored, got {unexpected:?}");
		}

		// Creating a new `.app` bundle + `Info.plist` should coalesce into a notification.
		let app_dir = sandbox.join("Sample.app");
		fs::create_dir_all(app_dir.join("Contents")).expect("create Sample.app");
		fs::write(
			app_dir.join("Contents/Info.plist"),
			r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict><key>CFBundleIdentifier</key><string>com.example.sample</string></dict></plist>"#,
		)
		.expect("write Info.plist");

		let event = rx
			.recv_timeout(Duration::from_secs(3))
			.expect("expected FSEvents notification for Sample.app");
		assert!(
			event.full_rescan
				|| event
					.changed_app_paths
					.iter()
					.any(|p| p.ends_with("Sample.app")),
			"expected Sample.app in event, got {event:?}"
		);

		// Removing/renaming the `.app` bundle should also trigger a notification.
		let renamed_dir = sandbox.join("SampleRenamed.app");
		fs::rename(&app_dir, &renamed_dir).expect("rename Sample.app");
		let rename_event = rx
			.recv_timeout(Duration::from_secs(3))
			.expect("expected FSEvents notification for rename");
		assert!(
			rename_event.full_rescan
				|| rename_event
					.changed_app_paths
					.iter()
					.any(|p| p.ends_with("SampleRenamed.app") || p.ends_with("Sample.app")),
			"expected rename paths in event, got {rename_event:?}"
		);

		// Writing an irrelevant binary file deep inside `.app/Contents/MacOS` should be ignored.
		let macos_dir = renamed_dir.join("Contents/MacOS");
		fs::create_dir_all(&macos_dir).expect("create Contents/MacOS");
		fs::write(macos_dir.join("Sample"), b"binary").expect("write binary");
		if let Ok(unexpected) = rx.recv_timeout(Duration::from_millis(450)) {
			panic!("internal Contents/MacOS writes should be ignored, got {unexpected:?}");
		}

		// Rapid burst of multiple `.app` additions should coalesce into one debounced event.
		let burst_a = sandbox.join("BurstA.app");
		let burst_b = sandbox.join("BurstB.app");
		fs::create_dir_all(burst_a.join("Contents")).expect("create BurstA.app");
		fs::create_dir_all(burst_b.join("Contents")).expect("create BurstB.app");
		let burst_event = rx
			.recv_timeout(Duration::from_secs(3))
			.expect("expected coalesced burst event");
		assert!(
			burst_event.full_rescan
				|| (burst_event
					.changed_app_paths
					.iter()
					.any(|p| p.ends_with("BurstA.app"))
					&& burst_event
						.changed_app_paths
						.iter()
						.any(|p| p.ends_with("BurstB.app"))),
			"expected both BurstA.app and BurstB.app in coalesced event, got {burst_event:?}"
		);

		watcher.stop();
		let _ = fs::remove_dir_all(&sandbox);
	}

	#[test]
	fn live_fsevents_watcher_handles_root_created_after_start() {
		let parent = unique_temp_dir("ashley_app_watcher_late_root");
		fs::create_dir_all(&parent).expect("create parent");
		let late_root = parent.join("Applications");

		let (tx, rx) = mpsc::channel::<AppChangeEvent>();
		let mut watcher = AppWatcher::start_in(
			std::slice::from_ref(&late_root),
			Duration::from_millis(80),
			move |event| {
				let _ = tx.send(event);
			},
		)
		.expect("start watcher on nonexistent root");

		std::thread::sleep(Duration::from_millis(120));

		fs::create_dir_all(late_root.join("Late.app/Contents")).expect("create late root and app");
		let event = rx
			.recv_timeout(Duration::from_secs(3))
			.expect("expected FSEvents notification when nonexistent root is created");
		assert!(
			event.full_rescan
				|| event
					.changed_app_paths
					.iter()
					.any(|p| p.ends_with("Late.app")),
			"unexpected event: {event:?}"
		);

		watcher.stop();
		let _ = fs::remove_dir_all(&parent);
	}
}
