//! Input events consumed by the state machine.
//!
//! Native shells forward query edits, navigation keys, confirmation, cancel,
//! action-menu toggles, panel visibility changes, and asynchronous platform
//! results as plain data events.

use ashley_calc::ExchangeRates;
use ashley_dict::DictEntry;

use crate::config::{InputSource, SettingValue};
use crate::index::IndexRecord;
use crate::mode::ModeId;

/// Outcome of resolving a filesystem path query (`~...` or `/...`) in file mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilePathMatchKind {
	/// Path exists and is a directory (or symlink to a directory); items are its contents.
	Directory,
	/// Path does not exist; items matched `prefix` inside the parent directory.
	Prefix {
		/// Filename prefix used to highlight matched result titles.
		prefix: String,
	},
	/// Path exists and is a file; items contains only that file itself.
	File,
	/// Neither the path nor its parent directory exists.
	NotFound,
}

/// Focus calibration carried by a fast [`InputEvent::WindowsSynced`] snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowFocusUpdate {
	/// Keep the previously tracked focused window unchanged.
	Unchanged,
	/// Focus is confirmed to be outside standard user windows (for example, Finder Desktop).
	None,
	/// Focus is confirmed on the standard window with this OS identifier.
	Window(u64),
}

/// Events delivered from native shells or platform adapters into [`crate::state::LauncherState`].
#[derive(Debug, Clone, PartialEq)]
pub enum InputEvent {
	/// Launcher panel became visible.
	PanelShown {
		/// Current Unix timestamp in seconds for deterministic frecency ranking.
		now_secs: u64,
		/// Active OS input source identifier captured before opening, if available.
		current_input_source: Option<String>,
	},
	/// Launcher panel was dismissed or lost focus.
	PanelHidden,
	/// User edited the search input text (after IME commit/update).
	QueryChanged {
		/// Full current contents of the search input field.
		text: String,
		/// Current Unix timestamp in seconds.
		now_secs: u64,
	},
	/// User navigated upward (`delta < 0`) or downward (`delta > 0`) via arrow keys
	/// or `Ctrl+P` / `Ctrl+N` (moves list selection or recalls default-mode query history).
	Navigate {
		/// Signed step delta.
		delta: i32,
	},
	/// User directly highlighted or clicked a row by zero-based index.
	SelectIndex {
		/// Zero-based index within the active list (action menu when open, else results).
		index: u32,
	},
	/// User pressed Return / Enter to confirm the selected item or action.
	Confirm {
		/// Current Unix timestamp in seconds.
		now_secs: u64,
	},
	/// User pressed Tab to complete the selected path in file path-matching mode.
	CompleteSelection {
		/// Current Unix timestamp in seconds.
		now_secs: u64,
	},
	/// User pressed Escape.
	Cancel,
	/// User pressed Backspace while the query field was already empty.
	BackspaceOnEmpty,
	/// User explicitly entered a specific mode.
	EnterMode {
		/// Target launcher mode.
		mode: ModeId,
		/// Current Unix timestamp in seconds.
		now_secs: u64,
	},
	/// User toggled the keyboard-driven context action menu (`Cmd+K` / `Ctrl+K`).
	ToggleActionMenu,
	/// User typed into the filter box inside the open action menu.
	ActionMenuQueryChanged {
		/// Filter query applied to available actions.
		text: String,
	},
	/// User invoked a specific action directly (via shortcut or mouse click).
	TriggerAction {
		/// Stable action identifier from [`crate::view::ActionItem::id`].
		action_id: String,
		/// Current Unix timestamp in seconds.
		now_secs: u64,
	},
	/// User opened the settings window (for example, via `Cmd+,` or the footer menu).
	OpenSettings {
		/// Optional target settings group ID to focus (for example, `"about"`).
		group: Option<String>,
	},
	/// User closed the settings window.
	CloseSettings,
	/// User changed a setting field rendered from [`crate::config::SettingsSchema`].
	UpdateSetting {
		/// Dot-separated setting key.
		key: String,
		/// New typed value.
		value: SettingValue,
	},
	/// Platform adapter refreshed the installed application catalog.
	AppsUpdated {
		/// Discovered applications with localized aliases.
		items: Vec<IndexRecord>,
		/// Current Unix timestamp in seconds.
		now_secs: u64,
	},
	/// Platform adapter refreshed the OS system settings catalog.
	SystemSettingsUpdated {
		/// Discovered system settings panes and sub-sections with localized aliases.
		items: Vec<IndexRecord>,
		/// Current Unix timestamp in seconds.
		now_secs: u64,
	},
	/// Platform adapter refreshed the live open window list.
	WindowsUpdated {
		/// Currently open windows.
		items: Vec<IndexRecord>,
		/// Current Unix timestamp in seconds.
		now_secs: u64,
	},
	/// Platform adapter delivered a fast snapshot of currently live OS window IDs,
	/// used to prune closed windows before a full enumeration finishes.
	WindowsPruned {
		/// OS window identifiers confirmed to still exist.
		live_window_ids: Vec<u64>,
		/// Current Unix timestamp in seconds.
		now_secs: u64,
	},
	/// Platform adapter delivered a fast WindowServer snapshot that prunes closed
	/// windows, backfills newly opened windows absent from the cache, and
	/// optionally calibrates the active focused window before full AX enumeration
	/// finishes.
	WindowsSynced {
		/// OS window identifiers confirmed to still exist across all layers.
		live_window_ids: Vec<u64>,
		/// Candidate standard desktop windows ordered front-to-back; records not yet
		/// present in the cache are inserted immediately without overwriting existing entries.
		candidate_windows: Vec<IndexRecord>,
		/// Calibrated focus state resolved by the fast snapshot.
		focus_update: WindowFocusUpdate,
		/// Currently active OS space/desktop identifiers (used to refresh cached
		/// window `is_current` flags immediately across Space transitions).
		active_space_ids: Vec<u64>,
		/// Current Unix timestamp in seconds.
		now_secs: u64,
	},
	/// Platform adapter observed a change in the OS focused user window.
	///
	/// Passing `None` indicates focus moved away from any standard user window
	/// (for example, to the macOS Finder Desktop or a windowless app), clearing
	/// the active current-window marker without displacing prior MRU entries.
	WindowFocusChanged {
		/// OS window identifier of the newly focused standard window, or `None`
		/// when no standard user window holds focus.
		window_id: Option<u64>,
	},
	/// User triggered or stepped the hold-and-release quick window switcher
	/// (for example, `Cmd+Tab` / `Cmd+Shift+Tab`).
	///
	/// Enters [`ModeId::Windows`] directly with wrap-around navigation and no
	/// history recording; subsequent calls step selection by `delta`.
	WindowSwitcherStep {
		/// Signed step direction (`+1` forward, `-1` backward).
		delta: i32,
		/// Current Unix timestamp in seconds.
		now_secs: u64,
	},
	/// Platform adapter delivered file search results for a prior [`crate::effect::Effect::SearchFiles`].
	FileSearchResults {
		/// Monotonic request ID used to drop stale out-of-order responses.
		request_id: u64,
		/// Candidate files returned by the platform backend.
		items: Vec<IndexRecord>,
		/// Current Unix timestamp in seconds.
		now_secs: u64,
	},
	/// Platform adapter delivered path-matching results for a prior [`crate::effect::Effect::MatchFilePath`].
	FilePathResults {
		/// Monotonic request ID used to drop stale out-of-order responses.
		request_id: u64,
		/// Classification of how the path query resolved.
		kind: FilePathMatchKind,
		/// User home directory path used to preserve `~` formatting during Tab completion.
		home_dir: Option<String>,
		/// Matched filesystem entries in display order.
		items: Vec<IndexRecord>,
		/// Current Unix timestamp in seconds.
		now_secs: u64,
	},
	/// Platform adapter delivered dictionary results for a prior [`crate::effect::Effect::QueryDictionary`].
	DictionaryResults {
		/// Monotonic request ID used to drop stale out-of-order responses.
		request_id: u64,
		/// Structured entries returned by the dictionary provider.
		entries: Vec<DictEntry>,
		/// Optional error message when lookup failed.
		error: Option<String>,
	},
	/// Platform adapter refreshed the list of mounted removable/ejectable disks.
	DisksUpdated {
		/// Currently mounted removable drives, external disks, and virtual disk images.
		items: Vec<IndexRecord>,
		/// Current Unix timestamp in seconds.
		now_secs: u64,
	},
	/// Platform adapter refreshed the list of enabled OS keyboard input sources.
	InputSourcesUpdated {
		/// Selectable keyboard layouts and input methods reported by the OS.
		sources: Vec<InputSource>,
	},
	/// Platform adapter observed a change in the active OS keyboard input source.
	InputSourceChanged {
		/// Identifier of the currently active OS keyboard input source.
		source_id: String,
	},
	/// Platform adapter delivered an updated currency exchange-rate snapshot
	/// for a prior [`crate::effect::Effect::FetchExchangeRates`].
	ExchangeRatesUpdated {
		/// Parsed exchange-rate snapshot when fetching succeeded.
		rates: Option<ExchangeRates>,
		/// Optional error message when fetching failed.
		error: Option<String>,
		/// Current Unix timestamp in seconds.
		now_secs: u64,
	},
}
