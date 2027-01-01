//! Declarative view snapshots produced for native shells.
//!
//! Shells are dumb renderers over this model: mode pill, query field, result
//! rows with match highlights, optional horizontal split detail pane,
//! context action menu, and status bar hints.

use ashley_dict::DictEntry;

use crate::config::SettingsSchema;
use crate::mode::ModeId;

/// Discrete launcher panel height tier.
///
/// Shells snap between fixed tiers instead of resizing the OS window
/// pixel-by-pixel on every keystroke.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WindowTier {
	/// Search bar only (no visible result list or split detail pane).
	#[default]
	Compact,
	/// Search bar plus result list (and optional horizontal split detail pane).
	Expanded,
}

/// UTF-8 byte range highlighting matched characters inside a row title.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HighlightSpan {
	/// Inclusive start UTF-8 byte offset.
	pub start: u32,
	/// Exclusive end UTF-8 byte offset.
	pub end: u32,
}

/// Visual kind tag for a [`ResultRow`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowKind {
	/// Installed application.
	App,
	/// Open window.
	Window,
	/// File or directory.
	File,
	/// Built-in command.
	Command,
	/// OS system settings pane or sub-section.
	SystemSetting,
	/// Removable disk, external drive, or mounted disk image.
	Disk,
	/// Dictionary entry headword.
	DictionaryEntry,
	/// Inline calculator evaluation result.
	Calculator,
}

/// Single row rendered in the launcher result list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResultRow {
	/// Stable item identifier.
	pub id: String,
	/// Visual category.
	pub kind: RowKind,
	/// Optional non-selectable group header rendered immediately above this row.
	pub section_header: Option<String>,
	/// Primary display text.
	pub title: String,
	/// Optional secondary line (English app name, path, owning app, or dictionary summary).
	pub subtitle: Option<String>,
	/// Optional compact trailing badge label (for example, `"Window"`, `"App"`, `"Command"`).
	pub badge: Option<String>,
	/// Optional opaque icon key resolved by the platform shell.
	pub icon_key: Option<String>,
	/// Highlighted UTF-8 byte ranges within [`Self::title`].
	pub highlights: Vec<HighlightSpan>,
	/// Secondary alias that matched when it outscored [`Self::title`] with different highlighted characters and differs from [`Self::subtitle`].
	pub matched_alias: Option<String>,
	/// Highlighted UTF-8 byte ranges within [`Self::matched_alias`].
	pub alias_highlights: Vec<HighlightSpan>,
}

/// Content rendered in the horizontal split detail pane beside the result list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DetailPane {
	/// Structured offline dictionary entry with selectable text.
	Dictionary {
		/// Entry to render.
		entry: DictEntry,
	},
	/// Metadata preview for a selected file or directory.
	FilePreview {
		/// File or directory name.
		name: String,
		/// Full path on disk.
		path: String,
		/// Whether the path is a directory.
		is_dir: bool,
		/// File size in bytes when known.
		size_bytes: Option<u64>,
		/// Last modification timestamp in Unix seconds when known.
		modified_unix_secs: Option<i64>,
	},
	/// Informational or error state shown inside the split pane.
	Message {
		/// Short heading.
		title: String,
		/// Explanatory message body.
		body: String,
	},
}

/// One node in the keyboard-driven context action menu tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionItem {
	/// Stable action identifier returned in [`crate::event::InputEvent::TriggerAction`].
	pub id: String,
	/// Human-readable action label.
	pub title: String,
	/// Optional display shortcut (for example, `"↩"`, `"⌘↩"`, `"⌘⇧C"`).
	pub shortcut: Option<String>,
	/// Whether the action is destructive and should be styled cautiously.
	pub destructive: bool,
	/// Optional nested submenu items.
	pub children: Vec<ActionItem>,
}

/// Snapshot of the context action menu overlay (`Cmd+K` / `Ctrl+K`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActionMenuView {
	/// Whether the action menu overlay is currently open.
	pub open: bool,
	/// Current filter string typed inside the action menu.
	pub filter_query: String,
	/// Filtered actions visible in the menu.
	pub items: Vec<ActionItem>,
	/// Zero-based selected action index, if [`Self::items`] is non-empty.
	pub selected_index: Option<u32>,
}

/// Semantic action triggered when activating a [`FooterHint`] button.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FooterAction {
	/// Executes a specific action by its stable [`ActionItem::id`].
	TriggerAction {
		/// Stable action identifier returned in [`crate::event::InputEvent::TriggerAction`].
		action_id: String,
	},
	/// Accepts path completion for the selected entry in file path-matching mode.
	CompletePath,
	/// Toggles the context action menu overlay.
	ToggleActionMenu,
}

/// Keycap + label pair displayed in the launcher status footer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FooterHint {
	/// Semantic action dispatched when clicked.
	pub action: FooterAction,
	/// Keycap text (for example, `"↩"`, `"⌘K"`).
	pub key: String,
	/// Short action description.
	pub label: String,
	/// Whether the button should render in its active/pressed state (for example, while its menu is open).
	pub active: bool,
}

/// Complete declarative view snapshot rendered by native platform shells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewState {
	/// Whether the floating launcher panel should be visible.
	pub visible: bool,
	/// Active launcher mode.
	pub mode: ModeId,
	/// Optional mode pill rendered inside the search bar.
	pub mode_pill: Option<String>,
	/// Current query text (with any consumed mode prefix stripped).
	pub query: String,
	/// Placeholder text shown when [`Self::query`] is empty.
	pub placeholder: String,
	/// Ranked result rows to display.
	pub results: Vec<ResultRow>,
	/// Zero-based selected row index in [`Self::results`].
	pub selected_index: Option<u32>,
	/// Optional horizontal split detail pane beside the result list.
	pub detail_pane: Option<DetailPane>,
	/// Context action menu overlay state.
	pub action_menu: ActionMenuView,
	/// Keyboard hints shown in the bottom bar.
	pub footer_hints: Vec<FooterHint>,
	/// Discrete panel size tier.
	pub window_tier: WindowTier,
	/// Whether the schema-driven settings window should be open.
	pub settings_open: bool,
	/// Declarative settings form schema (populated while [`Self::settings_open`] is `true`).
	pub settings_schema: Option<SettingsSchema>,
	/// Optional transient status/validation error message (for example, invalid setting input).
	pub status_message: Option<String>,
}
