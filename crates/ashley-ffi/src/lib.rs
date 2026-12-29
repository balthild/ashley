//! UniFFI bindings surface consumed by native platform shells.
//!
//! Exposes the unified `ashley-core` state machine through [`LauncherSession`],
//! plain value records/enums, and `ashley-platform` adapters so native shells
//! (Swift on macOS, C# on Windows) render declarative [`abi::ViewState`]
//! snapshots and execute emitted [`abi::Effect`] commands with compile-time
//! type safety.

pub mod abi;

use std::sync::{Arc, Mutex};

use ashley_core::LauncherState;
use ashley_core::dict::{DictionaryProvider, LookupRequest};
use ashley_platform::exchange_rates::{FRANKFURTER_V2_RATES_URL, parse_frankfurter_v2_rates};
use ashley_platform::file_index::{FileIndexConfig, FileIndexService};
use ashley_platform::files::{FileSearchRequest, match_file_path, search_files};
use ashley_platform::storage::{self, FrecencyJournal, HistoryJournal};

use crate::abi::{
	Config, DictEntry, Effect, ExchangeRates, FilePathMatchResult, IndexRecord, InputEvent,
	InputSource, PlatformError, QuickWindowSnapshot, SelfWindow, StepOutput, ViewState,
};

uniffi::setup_scaffolding!();

/// Returns the core crate version string.
#[uniffi::export]
pub fn ashley_core_version() -> String {
	env!("CARGO_PKG_VERSION").to_owned()
}

/// Thread-safe handle around [`LauncherState`] exported over UniFFI.
#[derive(uniffi::Object)]
pub struct LauncherSession {
	state: Mutex<LauncherState>,
	frecency_journal: Mutex<Option<FrecencyJournal>>,
	history_journal: Mutex<Option<HistoryJournal>>,
	file_index: Option<Arc<FileIndexService>>,
}

#[uniffi::export]
impl LauncherSession {
	/// Creates a session initialized with the default configuration.
	#[uniffi::constructor]
	pub fn new() -> Arc<Self> {
		Arc::new(Self {
			state: Mutex::new(LauncherState::default()),
			frecency_journal: Mutex::new(None),
			history_journal: Mutex::new(None),
			file_index: None,
		})
	}

	/// Creates a session initialized with an explicit configuration snapshot.
	#[uniffi::constructor]
	pub fn with_config(config: Config) -> Arc<Self> {
		Arc::new(Self {
			state: Mutex::new(LauncherState::new(config.into())),
			frecency_journal: Mutex::new(None),
			history_journal: Mutex::new(None),
			file_index: None,
		})
	}

	/// Creates a session seeded from the local persisted `config.toml`,
	/// multi-process `frecency/` and `history/` journals (automatically migrating
	/// legacy `frecency.json` / `history.json`), and cached `exchange_rates.json`,
	/// falling back to defaults if files are absent or unreadable.
	#[uniffi::constructor]
	pub fn open_persisted() -> Arc<Self> {
		let config = storage::load_config().unwrap_or_default();
		let frecency_journal = storage::open_frecency_journal().ok();
		let history_journal = storage::open_history_journal().ok();

		let frecency = frecency_journal
			.as_ref()
			.map(|journal| journal.state().clone())
			.unwrap_or_default();
		let mut history = history_journal
			.as_ref()
			.map(|journal| journal.state().clone())
			.unwrap_or_default();
		storage::prune_missing_files(&mut history);

		let file_index = storage::default_data_dir().ok().map(|dir| {
			let idx_cfg = FileIndexConfig::from_raw(&config.search_paths, &config.excluded_paths);
			Arc::new(FileIndexService::new(dir, idx_cfg))
		});

		let mut state = LauncherState::with_persisted(config, frecency, history);
		state.set_preferred_languages(&ashley_platform::system_preferred_languages());
		if let Ok(Some(rates)) = storage::load_exchange_rates() {
			state.set_exchange_rates(rates);
		}
		Arc::new(Self {
			state: Mutex::new(state),
			frecency_journal: Mutex::new(frecency_journal),
			history_journal: Mutex::new(history_journal),
			file_index,
		})
	}

	/// Starts background persistent file indexing, snapshot loading, and live watching.
	pub fn start_file_index(&self) {
		if let Some(svc) = self.file_index.as_ref() {
			svc.start();
		}
	}

	/// Reconfigures the persistent file index if `search_paths` or `excluded_paths` changed.
	pub fn reconfigure_file_index(&self) {
		let Some(svc) = self.file_index.as_ref() else {
			return;
		};
		let (paths, excluded) = {
			let state = self.state.lock().expect("launcher state mutex poisoned");
			let cfg = state.config();
			(cfg.search_paths.clone(), cfg.excluded_paths.clone())
		};
		svc.reconfigure(&paths, &excluded);
	}

	/// Triggers a background rescan/refresh of the persistent file index.
	pub fn refresh_file_index(&self) {
		if let Some(svc) = self.file_index.as_ref() {
			svc.refresh();
		}
	}

	/// Stops live file-index watching and flushes any dirty snapshot changes to disk.
	pub fn stop_file_index(&self) {
		if let Some(svc) = self.file_index.as_ref() {
			svc.stop();
		}
	}

	/// Searches the persistent in-memory file index (falling back to a bounded live walk
	/// while the initial cold scan is still running).
	pub fn search_files(
		&self,
		query: String,
		paths: Vec<String>,
		excluded_paths: Vec<String>,
		limit: u32,
	) -> Vec<IndexRecord> {
		let request = FileSearchRequest {
			query,
			paths,
			excluded_paths,
			limit: limit as usize,
		};
		let fuzzy = {
			let state = self.state.lock().expect("launcher state mutex poisoned");
			state.config().fuzzy_pinyin.into()
		};
		let records = match self.file_index.as_ref() {
			Some(svc) => svc.search(&request, fuzzy),
			None => search_files(&request),
		};
		records.into_iter().map(Into::into).collect()
	}

	/// Appends pending frecency events to the multi-process journal and merges any
	/// concurrent updates back into the in-memory state.
	pub fn save_frecency(&self) -> Result<(), PlatformError> {
		let pending = {
			let mut state = self.state.lock().expect("launcher state mutex poisoned");
			state.take_pending_frecency_events()
		};
		if pending.is_empty() {
			return Ok(());
		}

		let updated = {
			let mut guard = self
				.frecency_journal
				.lock()
				.expect("frecency journal mutex poisoned");
			if guard.is_none() {
				match storage::open_frecency_journal() {
					Ok(journal) => *guard = Some(journal),
					Err(err) => {
						drop(guard);
						let mut state = self.state.lock().expect("launcher state mutex poisoned");
						state.restore_pending_frecency_events(pending);
						return Err(PlatformError::Message {
							detail: err.to_string(),
						});
					}
				}
			}
			let journal = guard.as_mut().expect("frecency journal initialized");
			if let Err(err) = journal.append_batch(pending.clone()) {
				drop(guard);
				let mut state = self.state.lock().expect("launcher state mutex poisoned");
				state.restore_pending_frecency_events(pending);
				return Err(PlatformError::Message {
					detail: err.to_string(),
				});
			}
			journal.state().clone()
		};

		let mut state = self.state.lock().expect("launcher state mutex poisoned");
		state.replace_frecency(updated);
		Ok(())
	}

	/// Appends pending history events to the multi-process journal and merges any
	/// concurrent updates back into the in-memory state.
	pub fn save_history(&self) -> Result<(), PlatformError> {
		let pending = {
			let mut state = self.state.lock().expect("launcher state mutex poisoned");
			state.take_pending_history_events()
		};
		if pending.is_empty() {
			return Ok(());
		}

		let mut updated = {
			let mut guard = self
				.history_journal
				.lock()
				.expect("history journal mutex poisoned");
			if guard.is_none() {
				match storage::open_history_journal() {
					Ok(journal) => *guard = Some(journal),
					Err(err) => {
						drop(guard);
						let mut state = self.state.lock().expect("launcher state mutex poisoned");
						state.restore_pending_history_events(pending);
						return Err(PlatformError::Message {
							detail: err.to_string(),
						});
					}
				}
			}
			let journal = guard.as_mut().expect("history journal initialized");
			if let Err(err) = journal.append_batch(pending.clone()) {
				drop(guard);
				let mut state = self.state.lock().expect("launcher state mutex poisoned");
				state.restore_pending_history_events(pending);
				return Err(PlatformError::Message {
					detail: err.to_string(),
				});
			}
			journal.state().clone()
		};

		storage::prune_missing_files(&mut updated);
		let mut state = self.state.lock().expect("launcher state mutex poisoned");
		state.replace_history(updated);
		Ok(())
	}

	/// Returns the current declarative [`ViewState`] snapshot.
	pub fn view_state(&self) -> ViewState {
		let state = self.state.lock().expect("launcher state mutex poisoned");
		state.view_state().into()
	}

	/// Returns the current validated [`Config`] snapshot.
	pub fn config(&self) -> Config {
		let state = self.state.lock().expect("launcher state mutex poisoned");
		state.config().clone().into()
	}

	/// Returns the currently tracked focused OS window identifier, if any.
	pub fn focused_window_id(&self) -> Option<u64> {
		let state = self.state.lock().expect("launcher state mutex poisoned");
		state.focused_window_id()
	}

	/// Returns observed MRU window identifiers not yet present in the cached window list.
	pub fn uncached_mru_window_ids(&self) -> Vec<u64> {
		let state = self.state.lock().expect("launcher state mutex poisoned");
		state.uncached_mru_window_ids()
	}

	/// Records the currently focused OS window without constructing or
	/// serializing a [`ViewState`] snapshot.
	pub fn record_window_focus(&self, window_id: Option<u64>) {
		let mut state = self.state.lock().expect("launcher state mutex poisoned");
		state.record_window_focus(window_id);
	}

	/// Records an observed OS keyboard input source change without constructing
	/// or serializing a [`ViewState`] snapshot.
	///
	/// Returns `true` when the change cleared a pending automatic restore.
	pub fn record_input_source_change(&self, source_id: String) -> bool {
		let mut state = self.state.lock().expect("launcher state mutex poisoned");
		state.record_input_source_change(&source_id)
	}

	/// Feeds one [`InputEvent`] into the state machine and returns the updated
	/// [`ViewState`] plus any [`Effect`] commands to execute.
	pub fn step(&self, event: InputEvent) -> StepOutput {
		if matches!(event, InputEvent::PanelShown { .. }) {
			self.sync_journals_if_open();
		}
		let mut state = self.state.lock().expect("launcher state mutex poisoned");
		let (view, effects) = state.step(event.into());
		StepOutput {
			view: view.into(),
			effects: effects.into_iter().map(Into::into).collect(),
		}
	}
}

impl LauncherSession {
	/// Incrementally catches up with any journal writes from other processes (such as CLI/TUI)
	/// before rendering a newly summoned panel.
	fn sync_journals_if_open(&self) {
		let synced_frecency = {
			let mut guard = self
				.frecency_journal
				.lock()
				.expect("frecency journal mutex poisoned");
			guard.as_mut().and_then(|journal| {
				journal
					.sync()
					.ok()
					.filter(|&changed| changed)
					.map(|_| journal.state().clone())
			})
		};
		let synced_history = {
			let mut guard = self
				.history_journal
				.lock()
				.expect("history journal mutex poisoned");
			guard.as_mut().and_then(|journal| {
				journal.sync().ok().filter(|&changed| changed).map(|_| {
					let mut history = journal.state().clone();
					storage::prune_missing_files(&mut history);
					history
				})
			})
		};

		if synced_frecency.is_some() || synced_history.is_some() {
			let mut state = self.state.lock().expect("launcher state mutex poisoned");
			if let Some(frecency) = synced_frecency {
				state.replace_frecency(frecency);
			}
			if let Some(history) = synced_history {
				state.replace_history(history);
			}
		}
	}
}

// MARK: Application directory watcher

/// Foreign callback notified when watched OS application directories change.
#[uniffi::export(with_foreign)]
pub trait AppChangeObserver: Send + Sync {
	/// Invoked on a background thread after relevant filesystem changes settle.
	///
	/// `changed_app_paths` lists specific affected `.app` bundle paths when known;
	/// `full_rescan` is `true` when a directory, symlink, Finder Alias, or
	/// stream-level rescan flag changed so callers should invalidate all cached
	/// app icons.
	fn on_apps_changed(&self, changed_app_paths: Vec<String>, full_rescan: bool);
}

/// Live OS filesystem watcher for installed application directories.
#[derive(uniffi::Object)]
pub struct AppDirectoryWatcher {
	#[cfg(target_os = "macos")]
	inner: Mutex<Option<ashley_platform::macos::app_watcher::AppWatcher>>,
}

#[uniffi::export]
impl AppDirectoryWatcher {
	/// Starts watching standard OS application directories and notifies
	/// `observer` whenever relevant changes settle.
	#[uniffi::constructor]
	pub fn start(observer: Arc<dyn AppChangeObserver>) -> Result<Arc<Self>, PlatformError> {
		#[cfg(target_os = "macos")]
		{
			let watcher = ashley_platform::macos::app_watcher::AppWatcher::start_default(move |event| {
				let paths = event
					.changed_app_paths
					.into_iter()
					.map(|path| path.to_string_lossy().into_owned())
					.collect();
				observer.on_apps_changed(paths, event.full_rescan);
			})
			.map_err(|err| PlatformError::Message {
				detail: err.to_string(),
			})?;
			Ok(Arc::new(Self {
				inner: Mutex::new(Some(watcher)),
			}))
		}
		#[cfg(not(target_os = "macos"))]
		{
			let _ = observer;
			Ok(Arc::new(Self {}))
		}
	}

	/// Stops watching application directories and releases OS resources.
	pub fn stop(&self) {
		#[cfg(target_os = "macos")]
		{
			if let Ok(mut guard) = self.inner.lock()
				&& let Some(mut watcher) = guard.take()
			{
				watcher.stop();
			}
		}
	}
}

// MARK: Platform adapters

/// Discovers installed applications with localised bilingual aliases on the current OS.
#[uniffi::export]
pub fn platform_discover_apps() -> Vec<IndexRecord> {
	#[cfg(target_os = "macos")]
	{
		ashley_platform::macos::apps::discover_apps()
			.into_iter()
			.map(Into::into)
			.collect()
	}
	#[cfg(not(target_os = "macos"))]
	{
		Vec::new()
	}
}

/// Discovers OS system settings panes and deep sub-sections with localised bilingual aliases.
#[uniffi::export]
pub fn platform_discover_system_settings() -> Vec<IndexRecord> {
	#[cfg(target_os = "macos")]
	{
		ashley_platform::macos::system_settings::discover_system_settings()
			.into_iter()
			.map(Into::into)
			.collect()
	}
	#[cfg(not(target_os = "macos"))]
	{
		Vec::new()
	}
}

/// Enumerates currently open user windows on the current OS, optionally merging
/// explicitly allowlisted Ashley-owned standard windows (such as Settings).
#[uniffi::export]
pub fn platform_enumerate_windows(self_windows: Vec<SelfWindow>) -> Vec<IndexRecord> {
	#[cfg(target_os = "macos")]
	{
		let mapped: Vec<ashley_platform::SelfWindow> =
			self_windows.into_iter().map(Into::into).collect();
		ashley_platform::macos::windows::enumerate_windows(&mapped)
			.into_iter()
			.map(Into::into)
			.collect()
	}
	#[cfg(not(target_os = "macos"))]
	{
		let _ = self_windows;
		Vec::new()
	}
}

/// Enumerates currently mounted removable disks, external drives, and virtual disk images.
#[uniffi::export]
pub fn platform_enumerate_ejectable_disks() -> Vec<IndexRecord> {
	#[cfg(target_os = "macos")]
	{
		ashley_platform::macos::disks::enumerate_ejectable_disks()
			.into_iter()
			.map(Into::into)
			.collect()
	}
	#[cfg(not(target_os = "macos"))]
	{
		Vec::new()
	}
}

/// Returns live OS window identifiers via a fast, non-blocking snapshot.
///
/// Returns `None` when the platform cannot produce a fast window-ID snapshot,
/// signaling callers to skip pruning rather than dropping cached windows.
#[uniffi::export]
pub fn platform_live_window_ids() -> Option<Vec<u64>> {
	#[cfg(target_os = "macos")]
	{
		ashley_platform::macos::windows::live_window_ids()
	}
	#[cfg(not(target_os = "macos"))]
	{
		None
	}
}

/// Returns a fast OS window snapshot (~1–2 ms) for synchronous quick-switcher
/// reconciliation (`Cmd+Tab`) before background AX enumeration finishes.
#[uniffi::export]
pub fn platform_quick_window_snapshot(
	frontmost_pid: Option<u32>,
	frontmost_is_finder: bool,
	tracked_focused_window_id: Option<u64>,
	uncached_mru_window_ids: Vec<u64>,
	self_windows: Vec<SelfWindow>,
	focused_self_window_id: Option<u64>,
) -> Option<QuickWindowSnapshot> {
	#[cfg(target_os = "macos")]
	{
		let mapped_self: Vec<ashley_platform::SelfWindow> =
			self_windows.into_iter().map(Into::into).collect();
		ashley_platform::macos::windows::quick_window_snapshot(
			frontmost_pid,
			frontmost_is_finder,
			tracked_focused_window_id,
			&uncached_mru_window_ids,
			&mapped_self,
			focused_self_window_id,
		)
		.map(Into::into)
	}
	#[cfg(not(target_os = "macos"))]
	{
		let _ = (
			frontmost_pid,
			frontmost_is_finder,
			tracked_focused_window_id,
			uncached_mru_window_ids,
			self_windows,
			focused_self_window_id,
		);
		None
	}
}

/// Returns the OS window identifier of the currently focused standard window
/// owned by `pid`, or `None` when `pid` is Ashley itself or has no focused
/// standard user window (such as the macOS Finder Desktop).
#[uniffi::export]
pub fn platform_focused_window_id(pid: u32) -> Option<u64> {
	#[cfg(target_os = "macos")]
	{
		ashley_platform::macos::windows::focused_window_id_for_pid(pid)
	}
	#[cfg(not(target_os = "macos"))]
	{
		let _ = pid;
		None
	}
}

/// Searches configured filesystem roots for candidate file records.
#[uniffi::export]
pub fn platform_search_files(
	query: String,
	paths: Vec<String>,
	excluded_paths: Vec<String>,
	limit: u32,
) -> Vec<IndexRecord> {
	search_files(&FileSearchRequest {
		query,
		paths,
		excluded_paths,
		limit: limit as usize,
	})
	.into_iter()
	.map(Into::into)
	.collect()
}

/// Resolves a filesystem path query (`~...` or `/...`) for file mode.
#[uniffi::export]
pub fn platform_match_file_path(query: String, limit: u32) -> FilePathMatchResult {
	let result = match_file_path(&query, limit as usize);
	FilePathMatchResult {
		kind: result.kind.into(),
		home_dir: result.home_dir,
		items: result.items.into_iter().map(Into::into).collect(),
	}
}

/// Pre-warms OS offline dictionary indices and spell-checker connections so the
/// first interactive lookup avoids cold-start latency.
#[uniffi::export]
pub fn platform_warm_up_dictionary() {
	#[cfg(target_os = "macos")]
	{
		ashley_platform::macos::dictionary::MacSystemDictionary::warm_up();
	}
}

/// Looks up `query` in the OS offline system dictionary.
#[uniffi::export]
pub fn platform_lookup_dictionary(
	query: String,
	limit: u32,
) -> Result<Vec<DictEntry>, PlatformError> {
	#[cfg(target_os = "macos")]
	{
		let provider = ashley_platform::macos::dictionary::MacSystemDictionary;
		let request = LookupRequest::with_limit(query, limit as usize);
		provider
			.lookup(&request)
			.map(|entries| entries.into_iter().map(Into::into).collect())
			.map_err(|err| PlatformError::Message {
				detail: err.to_string(),
			})
	}
	#[cfg(not(target_os = "macos"))]
	{
		let _ = (query, limit);
		Ok(Vec::new())
	}
}

/// Returns whether OS Accessibility permission is currently granted.
#[uniffi::export]
pub fn platform_is_accessibility_trusted() -> bool {
	#[cfg(target_os = "macos")]
	{
		ashley_platform::macos::windows::is_accessibility_trusted()
	}
	#[cfg(not(target_os = "macos"))]
	{
		true
	}
}

/// Prompts the user for OS Accessibility permission when not yet granted.
#[uniffi::export]
pub fn platform_request_accessibility_permission() -> bool {
	#[cfg(target_os = "macos")]
	{
		ashley_platform::macos::windows::request_accessibility_permission()
	}
	#[cfg(not(target_os = "macos"))]
	{
		true
	}
}

/// Returns whether OS Screen Recording permission is currently granted.
#[uniffi::export]
pub fn platform_is_screen_recording_granted() -> bool {
	#[cfg(target_os = "macos")]
	{
		ashley_platform::macos::windows::is_screen_recording_granted()
	}
	#[cfg(not(target_os = "macos"))]
	{
		true
	}
}

/// Prompts the user for OS Screen Recording permission when not yet granted.
#[uniffi::export]
pub fn platform_request_screen_recording_permission() -> bool {
	#[cfg(target_os = "macos")]
	{
		ashley_platform::macos::windows::request_screen_recording_permission()
	}
	#[cfg(not(target_os = "macos"))]
	{
		true
	}
}

/// Returns whether OS Full Disk Access permission is currently granted.
#[uniffi::export]
pub fn platform_is_full_disk_access_granted() -> bool {
	#[cfg(target_os = "macos")]
	{
		ashley_platform::macos::permissions::is_full_disk_access_granted()
	}
	#[cfg(not(target_os = "macos"))]
	{
		true
	}
}

/// Lists all currently enabled, selectable OS keyboard input sources (layouts and IMEs).
///
/// Must be called on the main thread on macOS.
#[uniffi::export]
pub fn platform_list_input_sources() -> Vec<InputSource> {
	#[cfg(target_os = "macos")]
	{
		ashley_platform::macos::input_source::list_input_sources()
			.into_iter()
			.map(Into::into)
			.collect()
	}
	#[cfg(not(target_os = "macos"))]
	{
		Vec::new()
	}
}

/// Returns the identifier of the currently active OS keyboard input source, if available.
///
/// Must be called on the main thread on macOS.
#[uniffi::export]
pub fn platform_current_input_source() -> Option<String> {
	#[cfg(target_os = "macos")]
	{
		ashley_platform::macos::input_source::current_input_source()
	}
	#[cfg(not(target_os = "macos"))]
	{
		None
	}
}

/// Returns the Frankfurter v2 HTTPS endpoint URL used to fetch latest exchange rates.
#[uniffi::export]
pub fn platform_exchange_rates_url() -> String {
	FRANKFURTER_V2_RATES_URL.to_owned()
}

/// Parses a Frankfurter v2 JSON payload and atomically caches the resulting snapshot on disk.
#[uniffi::export]
pub fn platform_parse_and_cache_exchange_rates(
	json: String,
	fetched_at_secs: u64,
) -> Result<ExchangeRates, PlatformError> {
	let rates =
		parse_frankfurter_v2_rates(&json, fetched_at_secs).map_err(|err| PlatformError::Message {
			detail: err.to_string(),
		})?;
	let _ = storage::save_exchange_rates(&rates);
	Ok(rates.into())
}

/// Atomically writes `config` to `config.toml` in the platform data directory.
#[uniffi::export]
pub fn platform_save_config(config: Config) -> Result<(), PlatformError> {
	let core_config: ashley_core::Config = config.into();
	storage::save_config(&core_config).map_err(|err| PlatformError::Message {
		detail: err.to_string(),
	})
}

/// Executes OS-level side effects (`LaunchApp`, `FocusWindow`, `OpenFile`, `OpenUrl`,
/// `RevealFile`, `CopyText`, `EjectDisk`, `EjectAllDisks`, `SelectInputSource`,
/// `RestoreInputSource`) via `ashley-platform`.
#[uniffi::export]
pub fn platform_execute_effect(effect: Effect) -> Result<(), PlatformError> {
	#[cfg(target_os = "macos")]
	{
		let core_effect: ashley_core::Effect = effect.into();
		ashley_platform::macos::effects::execute_effect(&core_effect).map_err(|err| match err {
			ashley_platform::macos::effects::EffectError::AccessibilityRequired => {
				PlatformError::AccessibilityRequired
			}
			ashley_platform::macos::effects::EffectError::Failed(detail) => {
				PlatformError::Message { detail }
			}
		})
	}
	#[cfg(not(target_os = "macos"))]
	{
		let _ = effect;
		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::abi::{Effect, ModeId, WindowTier};

	#[test]
	fn session_exposes_version_and_steps_cleanly() {
		assert_eq!(ashley_core_version(), env!("CARGO_PKG_VERSION"));

		let session = LauncherSession::new();
		let shown = session.step(InputEvent::PanelShown {
			now_secs: 100,
			current_input_source: None,
		});
		assert!(shown.view.visible);
		assert_eq!(shown.view.window_tier, WindowTier::Compact);

		let dict = session.step(InputEvent::QueryChanged {
			text: "d rust".into(),
			now_secs: 101,
		});
		assert_eq!(dict.view.mode, ModeId::Dictionary);
		assert_eq!(
			dict.effects,
			vec![Effect::QueryDictionary {
				request_id: 1,
				query: "rust".into(),
				limit: 20,
			}]
		);

		session.record_window_focus(Some(42));
		assert_eq!(session.focused_window_id(), Some(42));
		session.record_window_focus(None);
		assert_eq!(session.focused_window_id(), None);

		let mut config = session.config();
		config.panel_input_source = Some("com.apple.keylayout.ABC".into());
		let input_session = LauncherSession::with_config(config);
		let _ = input_session.step(InputEvent::PanelShown {
			now_secs: 200,
			current_input_source: Some("com.apple.inputmethod.SCIM.ITABC".into()),
		});
		assert!(!input_session.record_input_source_change("com.apple.keylayout.ABC".into()));
		assert!(input_session.record_input_source_change("com.apple.inputmethod.SCIM.ITABC".into()));
		assert!(!input_session.record_input_source_change("com.apple.keylayout.ABC".into()));
		let hidden = input_session.step(InputEvent::PanelHidden);
		assert!(hidden.effects.is_empty());
	}
}
