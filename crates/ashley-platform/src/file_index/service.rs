//! Multi-process peer-writable persistent file index coordinator.
//!
//! Both desktop shells and the CLI/TUI instantiate [`FileIndexService`].
//! Coordination uses two lightweight OS primitives:
//! 1. Non-blocking maintainer lease (`file_index.maint.lock`): whichever process
//!    acquires the lease builds/catches up the index, runs the live OS watcher,
//!    and persists snapshots periodically and on graceful shutdown. Other
//!    concurrent processes operate as lock-free peer readers over `file_index.bin`
//!    and transparently promote to maintainer if the lease becomes free.
//! 2. Short snapshot write lock (`file_index.write.lock`) + atomic `rename`:
//!    ensures readers never observe partial snapshots and older writers never
//!    clobber newer generations.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
#[cfg(any(not(target_os = "macos"), test))]
use std::time::{SystemTime, UNIX_EPOCH};

use ashley_core::IndexRecord;
use ashley_match::FuzzyPinyin;

use crate::file_index::model::FileIndex;
use crate::file_index::query::{NarrowCache, search_index};
use crate::file_index::scan::{full_scan, reconcile_path};
use crate::file_index::snapshot::{SNAPSHOT_FILE_NAME, load_snapshot, peek_header, save_snapshot};
use crate::file_index::{FileIndexConfig, VolumeCursor};
use crate::files::{FileSearchRequest, search_files_walk};

/// Lock file held for the lifetime of the active index maintainer process.
pub const MAINT_LOCK_FILE_NAME: &str = "file_index.maint.lock";

/// Minimum interval between periodic dirty-snapshot flushes while running.
const PERIODIC_FLUSH_INTERVAL: Duration = Duration::from_secs(30);
/// Interval at which peer readers check for newer snapshots or released maintainer leases.
const PEER_POLL_INTERVAL: Duration = Duration::from_secs(5);
/// Non-macOS snapshot refresh threshold when no persistent kernel event journal exists.
#[cfg(not(target_os = "macos"))]
const FALLBACK_REFRESH_TTL_SECS: u64 = 5 * 60;

fn watcher_is_active(#[allow(unused_variables)] watcher: &ActiveWatcher) -> bool {
	#[cfg(target_os = "macos")]
	{
		watcher.is_some()
	}
	#[cfg(not(target_os = "macos"))]
	{
		false
	}
}

/// Coalesced filesystem change batch emitted by a platform watcher.
#[derive(Debug, Default)]
pub struct WatchBatch {
	/// Paths whose enclosing directories should be reconciled against live disk entries.
	pub dirty_paths: Vec<PathBuf>,
	/// Mounted volume roots whose subtrees require rescanning (for example after dropped events).
	pub rescan_subtrees: Vec<PathBuf>,
	/// Whether the watched root topology changed and requires a full rescan.
	pub full_rescan: bool,
	/// Updated per-volume cursors observed by the watcher.
	pub volume_cursors: Vec<VolumeCursor>,
	/// `true` once historical catch-up (`HistoryDone` on macOS) has completed.
	pub history_done: bool,
}

#[derive(Debug, Default)]
struct IndexRuntime {
	config_fingerprint: String,
	index: Option<FileIndex>,
	dirty: bool,
	last_persisted_gen: u64,
}

#[derive(Debug)]
struct WakeState {
	stopped: bool,
	reconfigure_requested: bool,
	refresh_requested: bool,
	pending_batches: Vec<WatchBatch>,
}

/// Thread-safe handle managing the persistent in-memory file index lifecycle.
pub struct FileIndexService {
	data_dir: PathBuf,
	config: Arc<RwLock<FileIndexConfig>>,
	runtime: Arc<RwLock<IndexRuntime>>,
	narrow_cache: Mutex<Option<NarrowCache>>,
	scan_cancel: Arc<AtomicBool>,
	wake: Arc<(Mutex<WakeState>, Condvar)>,
	worker: Mutex<Option<JoinHandle<()>>>,
}

impl FileIndexService {
	/// Creates a new [`FileIndexService`] storing its snapshot and lock files inside `data_dir`.
	///
	/// Call [`Self::start`] to load any persisted snapshot and spawn background maintenance.
	pub fn new(data_dir: PathBuf, config: FileIndexConfig) -> Self {
		let fp = config.fingerprint();
		Self {
			data_dir,
			config: Arc::new(RwLock::new(config)),
			runtime: Arc::new(RwLock::new(IndexRuntime {
				config_fingerprint: fp,
				index: None,
				dirty: false,
				last_persisted_gen: 0,
			})),
			narrow_cache: Mutex::new(None),
			scan_cancel: Arc::new(AtomicBool::new(false)),
			wake: Arc::new((
				Mutex::new(WakeState {
					stopped: false,
					reconfigure_requested: false,
					refresh_requested: false,
					pending_batches: Vec::new(),
				}),
				Condvar::new(),
			)),
			worker: Mutex::new(None),
		}
	}

	/// Starts background snapshot loading, maintainer lease negotiation, initial/catch-up
	/// indexing, and live watching immediately. Safe to call once; repeated calls are no-ops.
	pub fn start(&self) {
		let mut slot = self
			.worker
			.lock()
			.expect("file index worker mutex poisoned");
		if slot.is_some() {
			return;
		}
		{
			let mut wake = self.wake.0.lock().expect("file index wake mutex poisoned");
			wake.stopped = false;
		}
		self.scan_cancel.store(false, Ordering::Release);

		let data_dir = self.data_dir.clone();
		let config = Arc::clone(&self.config);
		let runtime = Arc::clone(&self.runtime);
		let scan_cancel = Arc::clone(&self.scan_cancel);
		let wake = Arc::clone(&self.wake);

		let handle = thread::Builder::new()
			.name("ashley-file-index".into())
			.spawn(move || {
				run_service_loop(data_dir, config, runtime, scan_cancel, wake);
			})
			.expect("spawn ashley-file-index thread");
		*slot = Some(handle);
	}

	/// Updates indexed roots and exclusions when user configuration changes.
	///
	/// No-op when the normalized configuration fingerprint is unchanged.
	pub fn reconfigure(&self, search_paths: &[String], excluded_paths: &[String]) {
		let new_cfg = FileIndexConfig::from_raw(search_paths, excluded_paths);
		let new_fp = new_cfg.fingerprint();

		let changed = {
			let mut cfg = self
				.config
				.write()
				.expect("file index config lock poisoned");
			if cfg.fingerprint() == new_fp {
				false
			} else {
				*cfg = new_cfg;
				true
			}
		};
		if !changed {
			return;
		}

		if let Ok(mut cache) = self.narrow_cache.lock() {
			*cache = None;
		}
		self.scan_cancel.store(true, Ordering::Release);
		let mut wake = self.wake.0.lock().expect("file index wake mutex poisoned");
		wake.reconfigure_requested = true;
		self.wake.1.notify_all();
	}

	/// Requests an explicit background rescan and snapshot refresh (e.g., `RefreshIndex`).
	pub fn refresh(&self) {
		if let Ok(mut cache) = self.narrow_cache.lock() {
			*cache = None;
		}
		self.scan_cancel.store(true, Ordering::Release);
		let mut wake = self.wake.0.lock().expect("file index wake mutex poisoned");
		wake.refresh_requested = true;
		self.wake.1.notify_all();
	}

	/// Stops watching, cancels any in-flight scan, flushes dirty changes to disk if this
	/// process holds the maintainer lease, and joins the background worker thread.
	pub fn stop(&self) {
		self.scan_cancel.store(true, Ordering::Release);
		{
			let mut wake = self.wake.0.lock().expect("file index wake mutex poisoned");
			wake.stopped = true;
			self.wake.1.notify_all();
		}
		if let Some(handle) = self
			.worker
			.lock()
			.expect("file index worker mutex poisoned")
			.take()
		{
			let _ = handle.join();
		}
	}

	/// Returns `true` if a ready in-memory index is loaded for the current configuration.
	pub fn is_ready(&self) -> bool {
		let current_fp = self
			.config
			.read()
			.expect("file index config lock poisoned")
			.fingerprint();
		let rt = self
			.runtime
			.read()
			.expect("file index runtime lock poisoned");
		rt.index.is_some() && rt.config_fingerprint == current_fp
	}

	/// Searches the persistent in-memory index, falling back to a bounded live walk
	/// only while the initial cold scan is still in flight or when explicit request
	/// paths diverge from the indexed configuration.
	pub fn search(&self, request: &FileSearchRequest, fuzzy: FuzzyPinyin) -> Vec<IndexRecord> {
		let req_cfg = FileIndexConfig::from_raw(&request.paths, &request.excluded_paths);
		let req_fp = req_cfg.fingerprint();

		{
			let rt = self
				.runtime
				.read()
				.expect("file index runtime lock poisoned");
			if rt.config_fingerprint == req_fp
				&& let Some(index) = rt.index.as_ref()
			{
				let mut cache_guard = self.narrow_cache.lock().ok();
				return search_index(
					index,
					&request.query,
					fuzzy,
					req_cfg.home_dir.as_deref(),
					request.limit,
					cache_guard.as_deref_mut(),
				);
			}
		}

		// Cold-start or custom-scope fallback before the persistent index is ready.
		search_files_walk(request)
	}
}

impl Drop for FileIndexService {
	fn drop(&mut self) {
		self.stop();
	}
}

/// Non-blocking RAII guard for `file_index.maint.lock`.
struct MaintainerLease {
	file: File,
}

impl MaintainerLease {
	fn try_acquire(data_dir: &Path) -> io::Result<Option<Self>> {
		fs::create_dir_all(data_dir)?;
		let lock_path = data_dir.join(MAINT_LOCK_FILE_NAME);
		let file = OpenOptions::new()
			.read(true)
			.write(true)
			.create(true)
			.truncate(false)
			.open(lock_path)?;
		match file.try_lock() {
			Ok(()) => Ok(Some(Self { file })),
			Err(fs::TryLockError::WouldBlock) => Ok(None),
			Err(fs::TryLockError::Error(err)) => Err(err),
		}
	}
}

impl Drop for MaintainerLease {
	fn drop(&mut self) {
		let _ = self.file.unlock();
	}
}

#[cfg(target_os = "macos")]
type ActiveWatcher = Option<crate::file_index::watcher_macos::MacFileIndexWatcher>;
#[cfg(not(target_os = "macos"))]
type ActiveWatcher = ();

fn stop_watcher(#[allow(unused_variables)] watcher: &mut ActiveWatcher) {
	#[cfg(target_os = "macos")]
	if let Some(mut w) = watcher.take() {
		w.stop();
	}
}

fn start_platform_watcher(
	#[allow(unused_variables)] config: &FileIndexConfig,
	#[allow(unused_variables)] cursors: &[VolumeCursor],
	#[allow(unused_variables)] wake: &Arc<(Mutex<WakeState>, Condvar)>,
) -> ActiveWatcher {
	#[cfg(target_os = "macos")]
	{
		let wake_cb = Arc::clone(wake);
		crate::file_index::watcher_macos::MacFileIndexWatcher::start(config, cursors, move |batch| {
			let mut state = wake_cb.0.lock().expect("file index wake mutex poisoned");
			if !state.stopped {
				state.pending_batches.push(batch);
				wake_cb.1.notify_all();
			}
		})
		.ok()
	}
	#[cfg(not(target_os = "macos"))]
	{}
}

fn capture_pre_scan_cursors(
	#[allow(unused_variables)] config: &FileIndexConfig,
) -> Vec<VolumeCursor> {
	#[cfg(target_os = "macos")]
	{
		crate::file_index::watcher_macos::discover_current_volume_cursors(&config.roots)
	}
	#[cfg(not(target_os = "macos"))]
	{
		Vec::new()
	}
}

fn run_service_loop(
	data_dir: PathBuf,
	config_lock: Arc<RwLock<FileIndexConfig>>,
	runtime: Arc<RwLock<IndexRuntime>>,
	scan_cancel: Arc<AtomicBool>,
	wake: Arc<(Mutex<WakeState>, Condvar)>,
) {
	let snapshot_path = data_dir.join(SNAPSHOT_FILE_NAME);
	let mut current_cfg = config_lock
		.read()
		.expect("file index config lock poisoned")
		.clone();
	let mut current_fp = current_cfg.fingerprint();

	// 1. Immediately attempt lock-free snapshot load so queries are fast from the start.
	let mut loaded_saved_at: Option<u64> = None;
	if let Ok(Some(loaded)) = load_snapshot(&snapshot_path, &current_fp) {
		loaded_saved_at = Some(loaded.header.saved_at_unix_secs);
		let generation = loaded.header.generation;
		let mut rt = runtime.write().expect("file index runtime lock poisoned");
		rt.config_fingerprint = current_fp.clone();
		rt.index = Some(loaded.index);
		rt.dirty = false;
		rt.last_persisted_gen = generation;
	}

	let mut lease = MaintainerLease::try_acquire(&data_dir).ok().flatten();
	let mut watcher: ActiveWatcher = Default::default();
	let mut last_flush = Instant::now();
	let mut last_peer_poll = Instant::now();
	#[cfg(not(target_os = "macos"))]
	let mut last_ttl_refresh = Instant::now();

	// 2. Initial bootstrap depending on whether we acquired the maintainer lease.
	if lease.is_some() {
		bootstrap_maintainer(
			&data_dir,
			&current_cfg,
			&current_fp,
			loaded_saved_at,
			&runtime,
			&scan_cancel,
			&wake,
			&mut watcher,
		);
		last_flush = Instant::now();
		#[cfg(not(target_os = "macos"))]
		{
			last_ttl_refresh = Instant::now();
		}
	} else {
		// On macOS, peer readers also attach a lightweight in-memory FSEvents watcher
		// (without writing snapshots) so search stays real-time even if the maintainer
		// process has not flushed yet or is suspended (e.g., Ctrl+Z in a terminal).
		start_peer_watcher_if_ready(&current_cfg, &current_fp, &runtime, &wake, &mut watcher);
	}

	// 3. Steady-state event & coordination loop.
	loop {
		let (stopped, reconfigure, refresh, batches) = {
			let mut state = wake.0.lock().expect("file index wake mutex poisoned");
			if !state.stopped
				&& !state.reconfigure_requested
				&& !state.refresh_requested
				&& state.pending_batches.is_empty()
			{
				let wait_dur = if lease.is_some() {
					PERIODIC_FLUSH_INTERVAL
				} else {
					PEER_POLL_INTERVAL
				};
				let (guard, _) = wake
					.1
					.wait_timeout(state, wait_dur)
					.expect("file index condvar poisoned");
				state = guard;
			}
			let stopped = state.stopped;
			let reconfigure = std::mem::take(&mut state.reconfigure_requested);
			let refresh = std::mem::take(&mut state.refresh_requested);
			let batches = std::mem::take(&mut state.pending_batches);
			(stopped, reconfigure, refresh, batches)
		};

		if stopped {
			stop_watcher(&mut watcher);
			if lease.is_some() {
				flush_if_dirty(&data_dir, &current_fp, &runtime);
			}
			break;
		}

		if reconfigure {
			stop_watcher(&mut watcher);
			scan_cancel.store(false, Ordering::Release);
			current_cfg = config_lock
				.read()
				.expect("file index config lock poisoned")
				.clone();
			current_fp = current_cfg.fingerprint();
			if let Ok(Some(loaded)) = load_snapshot(&snapshot_path, &current_fp) {
				let generation = loaded.header.generation;
				let mut rt = runtime.write().expect("file index runtime lock poisoned");
				rt.config_fingerprint = current_fp.clone();
				rt.index = Some(loaded.index);
				rt.dirty = false;
				rt.last_persisted_gen = generation;
			} else {
				let mut rt = runtime.write().expect("file index runtime lock poisoned");
				rt.config_fingerprint = current_fp.clone();
				rt.index = None;
				rt.dirty = false;
				rt.last_persisted_gen = 0;
			}

			if lease.is_none() {
				lease = MaintainerLease::try_acquire(&data_dir).ok().flatten();
			}
			if lease.is_some() {
				perform_full_rebuild(
					&data_dir,
					&current_cfg,
					&current_fp,
					&runtime,
					&scan_cancel,
					&wake,
					&mut watcher,
				);
				last_flush = Instant::now();
				#[cfg(not(target_os = "macos"))]
				{
					last_ttl_refresh = Instant::now();
				}
			} else {
				start_peer_watcher_if_ready(&current_cfg, &current_fp, &runtime, &wake, &mut watcher);
			}
			continue;
		}

		if refresh {
			scan_cancel.store(false, Ordering::Release);
			if lease.is_none() {
				lease = MaintainerLease::try_acquire(&data_dir).ok().flatten();
			}
			if lease.is_some() {
				stop_watcher(&mut watcher);
				perform_full_rebuild(
					&data_dir,
					&current_cfg,
					&current_fp,
					&runtime,
					&scan_cancel,
					&wake,
					&mut watcher,
				);
				last_flush = Instant::now();
				#[cfg(not(target_os = "macos"))]
				{
					last_ttl_refresh = Instant::now();
				}
			} else {
				// Peer reader reloads any newer snapshot from disk and refreshes its
				// in-memory watcher if needed.
				if reload_peer_snapshot_if_newer(&snapshot_path, &current_fp, &runtime) {
					stop_watcher(&mut watcher);
					start_peer_watcher_if_ready(&current_cfg, &current_fp, &runtime, &wake, &mut watcher);
				}
			}
			continue;
		}

		// Apply live/historical watch batches for both active maintainers and
		// macOS in-memory peer readers.
		let mut force_flush = false;
		let mut needs_full_rebuild = false;
		for batch in batches {
			if batch.full_rescan {
				needs_full_rebuild = true;
				break;
			}
			let should_persist = apply_watch_batch(&batch, &current_cfg, &runtime, &scan_cancel);
			if lease.is_some() && batch.history_done && should_persist {
				force_flush = true;
			}
		}

		if needs_full_rebuild {
			stop_watcher(&mut watcher);
			if lease.is_some() {
				perform_full_rebuild(
					&data_dir,
					&current_cfg,
					&current_fp,
					&runtime,
					&scan_cancel,
					&wake,
					&mut watcher,
				);
				last_flush = Instant::now();
			} else {
				perform_peer_memory_rebuild(
					&current_cfg,
					&current_fp,
					&runtime,
					&scan_cancel,
					&wake,
					&mut watcher,
				);
			}
			continue;
		}

		if lease.is_none() {
			if last_peer_poll.elapsed() >= PEER_POLL_INTERVAL {
				last_peer_poll = Instant::now();
				// Only poll disk snapshots when no live in-memory watcher is running
				// (non-macOS peers, or macOS peers still waiting for the initial snapshot).
				if !watcher_is_active(&watcher)
					&& reload_peer_snapshot_if_newer(&snapshot_path, &current_fp, &runtime)
				{
					start_peer_watcher_if_ready(&current_cfg, &current_fp, &runtime, &wake, &mut watcher);
				}

				if let Ok(Some(acquired)) = MaintainerLease::try_acquire(&data_dir) {
					lease = Some(acquired);
					if watcher_is_active(&watcher) {
						// Already up-to-date in memory via live watcher; flush any pending
						// changes accumulated while running as a peer.
						flush_if_dirty(&data_dir, &current_fp, &runtime);
					} else {
						let saved_at = peek_header(&snapshot_path)
							.ok()
							.flatten()
							.filter(|h| h.config_fingerprint == current_fp)
							.map(|h| h.saved_at_unix_secs);
						bootstrap_maintainer(
							&data_dir,
							&current_cfg,
							&current_fp,
							saved_at,
							&runtime,
							&scan_cancel,
							&wake,
							&mut watcher,
						);
					}
					last_flush = Instant::now();
					#[cfg(not(target_os = "macos"))]
					{
						last_ttl_refresh = Instant::now();
					}
				}
			}
			continue;
		}

		#[cfg(not(target_os = "macos"))]
		if last_ttl_refresh.elapsed() >= Duration::from_secs(FALLBACK_REFRESH_TTL_SECS) {
			perform_full_rebuild(
				&data_dir,
				&current_cfg,
				&current_fp,
				&runtime,
				&scan_cancel,
				&wake,
				&mut watcher,
			);
			last_flush = Instant::now();
			last_ttl_refresh = Instant::now();
			continue;
		}

		if force_flush || last_flush.elapsed() >= PERIODIC_FLUSH_INTERVAL {
			flush_if_dirty(&data_dir, &current_fp, &runtime);
			last_flush = Instant::now();
		}
	}
}

fn start_peer_watcher_if_ready(
	#[allow(unused_variables)] config: &FileIndexConfig,
	#[allow(unused_variables)] config_fp: &str,
	#[allow(unused_variables)] runtime: &Arc<RwLock<IndexRuntime>>,
	#[allow(unused_variables)] wake: &Arc<(Mutex<WakeState>, Condvar)>,
	#[allow(unused_variables)] watcher: &mut ActiveWatcher,
) {
	#[cfg(target_os = "macos")]
	{
		if watcher_is_active(watcher) {
			return;
		}
		let saved_cursors = {
			let rt = runtime.read().expect("file index runtime lock poisoned");
			if rt.config_fingerprint != config_fp {
				return;
			}
			let Some(idx) = rt.index.as_ref() else {
				return;
			};
			idx.volume_cursors().to_vec()
		};
		*watcher = start_platform_watcher(config, &saved_cursors, wake);
	}
}

fn perform_peer_memory_rebuild(
	config: &FileIndexConfig,
	config_fp: &str,
	runtime: &Arc<RwLock<IndexRuntime>>,
	scan_cancel: &Arc<AtomicBool>,
	wake: &Arc<(Mutex<WakeState>, Condvar)>,
	watcher: &mut ActiveWatcher,
) {
	let pre_cursors = capture_pre_scan_cursors(config);
	let Some(mut built) = full_scan(config, scan_cancel) else {
		return;
	};
	built.set_volume_cursors(pre_cursors.clone());
	{
		let mut rt = runtime.write().expect("file index runtime lock poisoned");
		rt.config_fingerprint = config_fp.to_owned();
		rt.index = Some(built);
		rt.dirty = true;
	}
	*watcher = start_platform_watcher(config, &pre_cursors, wake);
}

#[allow(clippy::too_many_arguments)]
fn bootstrap_maintainer(
	data_dir: &Path,
	config: &FileIndexConfig,
	config_fp: &str,
	#[allow(unused_variables)] loaded_saved_at: Option<u64>,
	runtime: &Arc<RwLock<IndexRuntime>>,
	scan_cancel: &Arc<AtomicBool>,
	wake: &Arc<(Mutex<WakeState>, Condvar)>,
	watcher: &mut ActiveWatcher,
) {
	let has_index = {
		let rt = runtime.read().expect("file index runtime lock poisoned");
		rt.index.is_some() && rt.config_fingerprint == config_fp
	};

	if !has_index {
		perform_full_rebuild(
			data_dir,
			config,
			config_fp,
			runtime,
			scan_cancel,
			wake,
			watcher,
		);
		return;
	}

	#[cfg(target_os = "macos")]
	{
		let saved_cursors = {
			let rt = runtime.read().expect("file index runtime lock poisoned");
			rt.index
				.as_ref()
				.map(|idx| idx.volume_cursors().to_vec())
				.unwrap_or_default()
		};
		*watcher = start_platform_watcher(config, &saved_cursors, wake);
	}

	#[cfg(not(target_os = "macos"))]
	{
		let now = SystemTime::now()
			.duration_since(UNIX_EPOCH)
			.map(|d| d.as_secs())
			.unwrap_or(0);
		let stale = loaded_saved_at
			.map(|ts| now.saturating_sub(ts) >= FALLBACK_REFRESH_TTL_SECS)
			.unwrap_or(true);
		if stale {
			perform_full_rebuild(
				data_dir,
				config,
				config_fp,
				runtime,
				scan_cancel,
				wake,
				watcher,
			);
		}
	}
}

fn perform_full_rebuild(
	data_dir: &Path,
	config: &FileIndexConfig,
	config_fp: &str,
	runtime: &Arc<RwLock<IndexRuntime>>,
	scan_cancel: &Arc<AtomicBool>,
	wake: &Arc<(Mutex<WakeState>, Condvar)>,
	watcher: &mut ActiveWatcher,
) {
	let pre_cursors = capture_pre_scan_cursors(config);
	let Some(mut built) = full_scan(config, scan_cancel) else {
		return;
	};
	built.set_volume_cursors(pre_cursors.clone());

	let saved_gen = save_snapshot(data_dir, config_fp, &mut built)
		.ok()
		.flatten();
	let generation = saved_gen.unwrap_or_else(|| built.generation());

	{
		let mut rt = runtime.write().expect("file index runtime lock poisoned");
		rt.config_fingerprint = config_fp.to_owned();
		rt.index = Some(built);
		rt.dirty = false;
		rt.last_persisted_gen = generation;
	}

	*watcher = start_platform_watcher(config, &pre_cursors, wake);
}

fn apply_watch_batch(
	batch: &WatchBatch,
	config: &FileIndexConfig,
	runtime: &Arc<RwLock<IndexRuntime>>,
	cancel: &AtomicBool,
) -> bool {
	let mut rt = runtime.write().expect("file index runtime lock poisoned");
	let Some(index) = rt.index.as_mut() else {
		return false;
	};

	let mut changed = false;
	for path in &batch.dirty_paths {
		if cancel.load(Ordering::Relaxed) {
			break;
		}
		if reconcile_path(index, path, config, cancel) {
			changed = true;
		}
	}
	for subtree_root in &batch.rescan_subtrees {
		if cancel.load(Ordering::Relaxed) {
			break;
		}
		if reconcile_subtree(index, subtree_root, config, cancel) {
			changed = true;
		}
	}

	let mut topology_changed = false;
	if !batch.volume_cursors.is_empty() && index.volume_cursors() != batch.volume_cursors.as_slice() {
		topology_changed = volume_topology_changed(index.volume_cursors(), &batch.volume_cursors);
		index.set_volume_cursors(batch.volume_cursors.clone());
	}
	if changed && index.needs_compaction() {
		index.compact();
	}
	// Avoid rewriting the full multi-megabyte snapshot just to advance `last_event_id`
	// when no indexed entries changed and mounted volume identities stayed the same.
	let should_persist = changed || topology_changed;
	if should_persist {
		rt.dirty = true;
	}
	should_persist
}

fn volume_topology_changed(old: &[VolumeCursor], new: &[VolumeCursor]) -> bool {
	if old.len() != new.len() {
		return true;
	}
	let mut old_ids: Vec<(&str, &str)> = old
		.iter()
		.map(|c| (c.mount_point.as_str(), c.volume_uuid.as_str()))
		.collect();
	let mut new_ids: Vec<(&str, &str)> = new
		.iter()
		.map(|c| (c.mount_point.as_str(), c.volume_uuid.as_str()))
		.collect();
	old_ids.sort_unstable();
	new_ids.sort_unstable();
	old_ids != new_ids
}

fn reconcile_subtree(
	index: &mut FileIndex,
	subtree_root: &Path,
	config: &FileIndexConfig,
	cancel: &AtomicBool,
) -> bool {
	if !config.tracks_path(subtree_root) {
		return false;
	}
	if let Some(existing_id) = index.resolve_path(subtree_root)
		&& !index.nodes[existing_id as usize].is_root()
	{
		index.remove_subtree(existing_id);
	}
	reconcile_path(index, subtree_root, config, cancel)
}

fn flush_if_dirty(data_dir: &Path, config_fp: &str, runtime: &Arc<RwLock<IndexRuntime>>) {
	let mut rt = runtime.write().expect("file index runtime lock poisoned");
	if !rt.dirty || rt.config_fingerprint != config_fp {
		return;
	}
	let Some(index) = rt.index.as_mut() else {
		return;
	};
	if let Ok(Some(generation)) = save_snapshot(data_dir, config_fp, index) {
		rt.last_persisted_gen = generation;
	}
	rt.dirty = false;
}

fn reload_peer_snapshot_if_newer(
	snapshot_path: &Path,
	config_fp: &str,
	runtime: &Arc<RwLock<IndexRuntime>>,
) -> bool {
	let current_gen = {
		let rt = runtime.read().expect("file index runtime lock poisoned");
		if rt.config_fingerprint == config_fp {
			rt.last_persisted_gen
		} else {
			0
		}
	};

	let Ok(Some(header)) = peek_header(snapshot_path) else {
		return false;
	};
	if header.config_fingerprint != config_fp || header.generation <= current_gen {
		return false;
	}
	if let Ok(Some(loaded)) = load_snapshot(snapshot_path, config_fp) {
		let generation = loaded.header.generation;
		let mut rt = runtime.write().expect("file index runtime lock poisoned");
		rt.config_fingerprint = config_fp.to_owned();
		rt.index = Some(loaded.index);
		rt.dirty = false;
		rt.last_persisted_gen = generation;
		return true;
	}
	false
}

#[cfg(test)]
mod tests {
	use super::*;

	fn unique_temp_dir(label: &str) -> PathBuf {
		let nanos = SystemTime::now()
			.duration_since(UNIX_EPOCH)
			.unwrap()
			.as_nanos();
		let dir = std::env::temp_dir().join(format!(
			"ashley-file-index-svc-{label}-{}-{nanos}",
			std::process::id()
		));
		fs::create_dir_all(&dir).unwrap();
		dir
	}

	#[test]
	fn peer_writable_service_builds_persists_and_shares_snapshot() {
		let data_dir = unique_temp_dir("data");
		let corpus = unique_temp_dir("corpus");
		fs::create_dir_all(corpus.join("docs")).unwrap();
		fs::write(corpus.join("docs/report.md"), "hello").unwrap();
		fs::write(corpus.join("docs/本地文件.txt"), "hello").unwrap();

		let raw_paths = vec![corpus.to_string_lossy().into_owned()];
		let raw_excl = vec!["node_modules".into()];
		let cfg = FileIndexConfig::from_raw_with_home(&raw_paths, &raw_excl, None);

		// First service acquires maintainer lease, scans corpus, and persists snapshot.
		let svc1 = FileIndexService::new(data_dir.clone(), cfg.clone());
		svc1.start();
		for _ in 0..100 {
			if svc1.is_ready() {
				break;
			}
			thread::sleep(Duration::from_millis(20));
		}
		assert!(svc1.is_ready());
		assert!(data_dir.join(SNAPSHOT_FILE_NAME).exists());

		let hits = svc1.search(
			&FileSearchRequest {
				query: "wenjian".into(),
				paths: raw_paths.clone(),
				excluded_paths: raw_excl.clone(),
				limit: 10,
			},
			FuzzyPinyin::default(),
		);
		assert!(hits.iter().any(|r| r.title == "本地文件.txt"));

		// Second concurrent service sees busy maintainer lease and reads the snapshot lock-free.
		let svc2 = FileIndexService::new(data_dir.clone(), cfg);
		svc2.start();
		for _ in 0..100 {
			if svc2.is_ready() {
				break;
			}
			thread::sleep(Duration::from_millis(20));
		}
		assert!(svc2.is_ready());

		let peer_hits = svc2.search(
			&FileSearchRequest {
				query: "report".into(),
				paths: raw_paths,
				excluded_paths: raw_excl,
				limit: 10,
			},
			FuzzyPinyin::default(),
		);
		assert!(peer_hits.iter().any(|r| r.title == "report.md"));

		svc1.stop();
		svc2.stop();
		let _ = fs::remove_dir_all(&data_dir);
		let _ = fs::remove_dir_all(&corpus);
	}

	#[test]
	fn cursor_only_event_id_advance_does_not_dirty_snapshot() {
		let mut idx = FileIndex::new();
		let _ = idx.push_root(Path::new("/tmp/root")).unwrap();
		idx.set_volume_cursors(vec![VolumeCursor {
			mount_point: "/".into(),
			volume_uuid: "UUID-A".into(),
			last_event_id: 100,
		}]);

		let cfg = FileIndexConfig::from_raw_with_home(&["/tmp/root".into()], &[], None);
		let runtime = Arc::new(RwLock::new(IndexRuntime {
			config_fingerprint: cfg.fingerprint(),
			index: Some(idx),
			dirty: false,
			last_persisted_gen: 2,
		}));
		let cancel = AtomicBool::new(false);

		// Advancing `last_event_id` without tree or topology changes must not mark dirty.
		let noop_batch = WatchBatch {
			dirty_paths: Vec::new(),
			rescan_subtrees: Vec::new(),
			full_rescan: false,
			volume_cursors: vec![VolumeCursor {
				mount_point: "/".into(),
				volume_uuid: "UUID-A".into(),
				last_event_id: 250,
			}],
			history_done: true,
		};
		assert!(!apply_watch_batch(&noop_batch, &cfg, &runtime, &cancel));
		assert!(!runtime.read().unwrap().dirty);
		assert_eq!(
			runtime
				.read()
				.unwrap()
				.index
				.as_ref()
				.unwrap()
				.volume_cursors()[0]
				.last_event_id,
			250
		);

		// Rotating a volume UUID or adding a mounted volume does mark dirty.
		let topo_batch = WatchBatch {
			dirty_paths: Vec::new(),
			rescan_subtrees: Vec::new(),
			full_rescan: false,
			volume_cursors: vec![VolumeCursor {
				mount_point: "/".into(),
				volume_uuid: "UUID-B".into(),
				last_event_id: 1,
			}],
			history_done: true,
		};
		assert!(apply_watch_batch(&topo_batch, &cfg, &runtime, &cancel));
		assert!(runtime.read().unwrap().dirty);
	}

	#[cfg(target_os = "macos")]
	#[test]
	fn macos_peer_reader_tracks_live_fsevents_in_memory_without_writing_snapshot() {
		let data_dir = unique_temp_dir("peer-live-data");
		let corpus = unique_temp_dir("peer-live-corpus");
		fs::create_dir_all(corpus.join("docs")).unwrap();
		fs::write(corpus.join("docs/seed.txt"), "seed").unwrap();

		let raw_paths = vec![corpus.to_string_lossy().into_owned()];
		let raw_excl: Vec<String> = Vec::new();
		let cfg = FileIndexConfig::from_raw_with_home(&raw_paths, &raw_excl, None);

		// Build initial snapshot and then hold `file_index.maint.lock` directly to
		// simulate a suspended (e.g., Ctrl+Z) maintainer that never flushes again.
		let svc1 = FileIndexService::new(data_dir.clone(), cfg.clone());
		svc1.start();
		for _ in 0..100 {
			if svc1.is_ready() {
				break;
			}
			thread::sleep(Duration::from_millis(20));
		}
		assert!(svc1.is_ready());
		svc1.stop();

		let snap_path = data_dir.join(SNAPSHOT_FILE_NAME);
		let initial_gen = peek_header(&snap_path).unwrap().unwrap().generation;
		let frozen_lease = MaintainerLease::try_acquire(&data_dir)
			.unwrap()
			.expect("acquire frozen maintainer lease");

		// Peer reader starts while lease is held, loads snapshot, and attaches in-memory FSEvents.
		let peer = FileIndexService::new(data_dir.clone(), cfg);
		peer.start();
		for _ in 0..100 {
			if peer.is_ready() {
				break;
			}
			thread::sleep(Duration::from_millis(20));
		}
		assert!(peer.is_ready());

		// Create a file while the maintainer is frozen; peer must see it in real time.
		fs::write(corpus.join("docs/peer_realtime.txt"), "hi").unwrap();
		let mut saw_realtime = false;
		for _ in 0..80 {
			let hits = peer.search(
				&FileSearchRequest {
					query: "peer_realtime".into(),
					paths: raw_paths.clone(),
					excluded_paths: raw_excl.clone(),
					limit: 10,
				},
				FuzzyPinyin::default(),
			);
			if hits.iter().any(|r| r.title == "peer_realtime.txt") {
				saw_realtime = true;
				break;
			}
			thread::sleep(Duration::from_millis(50));
		}
		assert!(
			saw_realtime,
			"expected macOS peer reader to observe live FSEvents in memory"
		);

		// Peer must not have written to `file_index.bin` while lease was held.
		let current_gen = peek_header(&snap_path).unwrap().unwrap().generation;
		assert_eq!(current_gen, initial_gen);

		peer.stop();
		drop(frozen_lease);
		let _ = fs::remove_dir_all(&data_dir);
		let _ = fs::remove_dir_all(&corpus);
	}
}
