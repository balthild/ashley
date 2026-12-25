//! Side-effect commands emitted by the state machine.
//!
//! Effects describe actions the platform layer must perform: launch an app,
//! focus a specific window, reveal a file, copy text, query a system
//! dictionary, or show and hide the floating panel.

use crate::config::Config;

/// Side-effect command returned by [`crate::state::LauncherState::step`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
	/// Launch or activate an application.
	LaunchApp {
		/// Canonical path to the application bundle or executable.
		path: String,
		/// Optional bundle identifier / AppUserModelID.
		bundle_id: Option<String>,
	},
	/// Raise and focus a specific open OS window.
	FocusWindow {
		/// OS window identifier.
		window_id: u64,
		/// Owning process identifier.
		pid: u32,
	},
	/// Open a file or directory with the OS default handler.
	OpenFile {
		/// Path to open.
		path: String,
	},
	/// Open a URL with the OS default handler (for example, `x-apple.systempreferences:...`).
	OpenUrl {
		/// URL to open.
		url: String,
	},
	/// Reveal a file or bundle in the OS file manager (Finder / Explorer).
	RevealFile {
		/// Path to reveal.
		path: String,
	},
	/// Copy plain UTF-8 text to the system clipboard.
	CopyText {
		/// Text to place on the clipboard.
		text: String,
	},
	/// Query the configured offline dictionary provider asynchronously.
	QueryDictionary {
		/// Monotonic request ID echoed back in [`crate::event::InputEvent::DictionaryResults`].
		request_id: u64,
		/// Query text without mode prefix.
		query: String,
		/// Maximum entries requested.
		limit: u32,
	},
	/// Run a scoped file search asynchronously.
	SearchFiles {
		/// Monotonic request ID echoed back in [`crate::event::InputEvent::FileSearchResults`].
		request_id: u64,
		/// Query text without mode prefix.
		query: String,
		/// Root search directories from configuration.
		paths: Vec<String>,
		/// Excluded path patterns from configuration.
		excluded_paths: Vec<String>,
		/// Maximum results requested.
		limit: u32,
	},
	/// Resolve a filesystem path query (`~...` or `/...`) in file mode asynchronously.
	MatchFilePath {
		/// Monotonic request ID echoed back in [`crate::event::InputEvent::FilePathResults`].
		request_id: u64,
		/// Raw path query without mode prefix.
		query: String,
		/// Maximum entries requested.
		limit: u32,
	},
	/// Eject a specific removable disk, external drive, or virtual disk image.
	EjectDisk {
		/// Mounted filesystem path (for example, `"/Volumes/Backup"`).
		mount_point: String,
		/// Optional OS device identifier (for example, `"disk4s1"` on macOS).
		bsd_name: Option<String>,
	},
	/// Eject all currently mounted removable drives, external disks, and disk images.
	EjectAllDisks,
	/// Ask the platform layer to rescan mounted removable/ejectable disks.
	RefreshDisks,
	/// Ask the platform layer to rescan installed applications and open windows.
	RefreshIndex,
	/// Ask the platform layer to fetch and cache the latest currency exchange rates.
	FetchExchangeRates,
	/// Hide the floating launcher panel.
	HidePanel,
	/// Create and display the schema-driven settings window.
	OpenSettingsWindow {
		/// Optional target settings group ID to select (for example, `"about"`).
		group: Option<String>,
	},
	/// Close and destroy the settings window.
	CloseSettingsWindow,
	/// Persist updated user configuration to disk.
	PersistConfig {
		/// Snapshot of the validated configuration.
		config: Config,
	},
	/// Persist updated local frecency usage history to disk.
	PersistFrecency,
	/// Persist updated query history and prefix-mode recent items to disk.
	PersistHistory,
	/// Switch the active OS keyboard input source (layout or IME) to `source_id`.
	SelectInputSource {
		/// OS-specific input source identifier (for example, `com.apple.keylayout.ABC`).
		source_id: String,
	},
	/// Restore `previous_source_id` when the active OS input source is still
	/// `expected_current_source_id`, preserving manual switches made while the panel was open.
	RestoreInputSource {
		/// Input source active immediately before the launcher panel opened.
		previous_source_id: String,
		/// Input source that Ashley switched to when opening.
		expected_current_source_id: String,
	},
}
