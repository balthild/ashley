//! UniFFI data transfer types mirroring `ashley-core` and `ashley-dict`.
//!
//! Keeping UniFFI derives isolated here preserves pure, FFI-agnostic domain
//! crates while generating idiomatic Swift (and later C#) types directly from
//! `libashley_ffi.a`.

use ashley_core as core;
use ashley_core::dict;

// MARK: Dictionary entries

/// Phonetic transcription attached to a dictionary headword.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Phonetic {
	/// Optional regional or notation label (for example, `"UK"`, `"US"`, `"Pinyin"`).
	pub label: Option<String>,
	/// Transcription text.
	pub text: String,
}

impl From<dict::Phonetic> for Phonetic {
	fn from(value: dict::Phonetic) -> Self {
		Self {
			label: value.label,
			text: value.text,
		}
	}
}

impl From<Phonetic> for dict::Phonetic {
	fn from(value: Phonetic) -> Self {
		Self {
			label: value.label,
			text: value.text,
		}
	}
}

/// Example sentence illustrating a dictionary sense.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Example {
	/// Example sentence text.
	pub text: String,
	/// Optional translation.
	pub translation: Option<String>,
}

impl From<dict::Example> for Example {
	fn from(value: dict::Example) -> Self {
		Self {
			text: value.text,
			translation: value.translation,
		}
	}
}

impl From<Example> for dict::Example {
	fn from(value: Example) -> Self {
		Self {
			text: value.text,
			translation: value.translation,
		}
	}
}

/// Single definition under a grammatical part of speech.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Sense {
	/// Primary definition text.
	pub definition: String,
	/// Usage examples.
	pub examples: Vec<Example>,
	/// Synonyms or related terms.
	pub synonyms: Vec<String>,
}

impl From<dict::Sense> for Sense {
	fn from(value: dict::Sense) -> Self {
		Self {
			definition: value.definition,
			examples: value.examples.into_iter().map(Into::into).collect(),
			synonyms: value.synonyms,
		}
	}
}

impl From<Sense> for dict::Sense {
	fn from(value: Sense) -> Self {
		Self {
			definition: value.definition,
			examples: value.examples.into_iter().map(Into::into).collect(),
			synonyms: value.synonyms,
		}
	}
}

/// Group of senses sharing one grammatical part of speech.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PartOfSpeechGroup {
	/// Part of speech label, or empty when ungrouped.
	pub part_of_speech: String,
	/// Ordered senses in this group.
	pub senses: Vec<Sense>,
}

impl From<dict::PartOfSpeechGroup> for PartOfSpeechGroup {
	fn from(value: dict::PartOfSpeechGroup) -> Self {
		Self {
			part_of_speech: value.part_of_speech,
			senses: value.senses.into_iter().map(Into::into).collect(),
		}
	}
}

impl From<PartOfSpeechGroup> for dict::PartOfSpeechGroup {
	fn from(value: PartOfSpeechGroup) -> Self {
		Self {
			part_of_speech: value.part_of_speech,
			senses: value.senses.into_iter().map(Into::into).collect(),
		}
	}
}

/// Structured dictionary entry rendered by native split detail panes.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct DictEntry {
	/// Canonical headword.
	pub headword: String,
	/// Phonetic transcriptions.
	pub phonetics: Vec<Phonetic>,
	/// Definitions grouped by part of speech.
	pub groups: Vec<PartOfSpeechGroup>,
	/// Source dictionary attribution.
	pub source: Option<String>,
	/// Raw plain-text fallback when unstructured.
	pub raw_text: Option<String>,
}

impl From<dict::DictEntry> for DictEntry {
	fn from(value: dict::DictEntry) -> Self {
		Self {
			headword: value.headword,
			phonetics: value.phonetics.into_iter().map(Into::into).collect(),
			groups: value.groups.into_iter().map(Into::into).collect(),
			source: value.source,
			raw_text: value.raw_text,
		}
	}
}

impl From<DictEntry> for dict::DictEntry {
	fn from(value: DictEntry) -> Self {
		Self {
			headword: value.headword,
			phonetics: value.phonetics.into_iter().map(Into::into).collect(),
			groups: value.groups.into_iter().map(Into::into).collect(),
			source: value.source,
			raw_text: value.raw_text,
		}
	}
}

// MARK: Modes and configuration

/// Active interaction mode of the launcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum ModeId {
	/// Default unified search across apps and commands (with open windows on empty input).
	Default,
	/// Open window switcher mode.
	Windows,
	/// Scoped file search mode.
	FileSearch,
	/// Offline dictionary lookup mode.
	Dictionary,
	/// Removable disk ejection mode.
	Eject,
}

impl From<core::ModeId> for ModeId {
	fn from(value: core::ModeId) -> Self {
		match value {
			core::ModeId::Default => Self::Default,
			core::ModeId::Windows => Self::Windows,
			core::ModeId::FileSearch => Self::FileSearch,
			core::ModeId::Dictionary => Self::Dictionary,
			core::ModeId::Eject => Self::Eject,
		}
	}
}

impl From<ModeId> for core::ModeId {
	fn from(value: ModeId) -> Self {
		match value {
			ModeId::Default => Self::Default,
			ModeId::Windows => Self::Windows,
			ModeId::FileSearch => Self::FileSearch,
			ModeId::Dictionary => Self::Dictionary,
			ModeId::Eject => Self::Eject,
		}
	}
}

/// Visual row density preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum UiDensity {
	/// Tight spacing.
	Compact,
	/// Balanced default spacing.
	Comfortable,
	/// Generous spacing.
	Spacious,
}

impl From<core::UiDensity> for UiDensity {
	fn from(value: core::UiDensity) -> Self {
		match value {
			core::UiDensity::Compact => Self::Compact,
			core::UiDensity::Comfortable => Self::Comfortable,
			core::UiDensity::Spacious => Self::Spacious,
		}
	}
}

impl From<UiDensity> for core::UiDensity {
	fn from(value: UiDensity) -> Self {
		match value {
			UiDensity::Compact => Self::Compact,
			UiDensity::Comfortable => Self::Comfortable,
			UiDensity::Spacious => Self::Spacious,
		}
	}
}

/// Optional fuzzy-sound pinyin configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct FuzzyPinyinConfig {
	/// Treat `zh` and `z` initials as equivalent.
	pub zh_z: bool,
	/// Treat `ch` and `c` initials as equivalent.
	pub ch_c: bool,
	/// Treat `sh` and `s` initials as equivalent.
	pub sh_s: bool,
	/// Treat `l` and `n` initials as equivalent.
	pub l_n: bool,
	/// Treat `f` and `h` initials as equivalent.
	pub f_h: bool,
	/// Treat `an` and `ang` finals as equivalent.
	pub an_ang: bool,
	/// Treat `en` and `eng` finals as equivalent.
	pub en_eng: bool,
	/// Treat `in` and `ing` finals as equivalent.
	pub in_ing: bool,
}

impl From<core::FuzzyPinyinConfig> for FuzzyPinyinConfig {
	fn from(value: core::FuzzyPinyinConfig) -> Self {
		Self {
			zh_z: value.zh_z,
			ch_c: value.ch_c,
			sh_s: value.sh_s,
			l_n: value.l_n,
			f_h: value.f_h,
			an_ang: value.an_ang,
			en_eng: value.en_eng,
			in_ing: value.in_ing,
		}
	}
}

impl From<FuzzyPinyinConfig> for core::FuzzyPinyinConfig {
	fn from(value: FuzzyPinyinConfig) -> Self {
		Self {
			zh_z: value.zh_z,
			ch_c: value.ch_c,
			sh_s: value.sh_s,
			l_n: value.l_n,
			f_h: value.f_h,
			an_ang: value.an_ang,
			en_eng: value.en_eng,
			in_ing: value.in_ing,
		}
	}
}

/// Selectable OS keyboard layout or input method reported by the platform layer.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct InputSource {
	/// Stable OS-specific identifier (for example, macOS `kTISPropertyInputSourceID`).
	pub id: String,
	/// Human-readable localized name displayed in settings.
	pub name: String,
}

impl From<core::InputSource> for InputSource {
	fn from(value: core::InputSource) -> Self {
		Self {
			id: value.id,
			name: value.name,
		}
	}
}

impl From<InputSource> for core::InputSource {
	fn from(value: InputSource) -> Self {
		Self {
			id: value.id,
			name: value.name,
		}
	}
}

/// Complete user configuration snapshot.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Config {
	/// Global hotkey chord.
	pub hotkey: String,
	/// Whether to take over the OS window switcher shortcut (for example, `Cmd+Tab` on macOS).
	pub replace_system_window_switcher: bool,
	/// Optional OS input source ID selected when the launcher panel opens.
	pub panel_input_source: Option<String>,
	/// Whether to show Ashley's status bar / menu bar icon.
	pub show_status_bar_icon: bool,
	/// Whether open windows appear when the default search field is empty.
	pub show_windows_on_empty_query: bool,
	/// Whether recently used apps and commands appear when the default search field is empty.
	pub show_recent_on_empty_query: bool,
	/// Maximum result rows emitted per query.
	pub max_results: u32,
	/// Fixed launcher panel width in points.
	pub panel_width: u32,
	/// Row density preset.
	pub density: UiDensity,
	/// Base font size in points.
	pub font_size: u32,
	/// Vertical row padding in points.
	pub row_padding: u32,
	/// Prefix string that switches into window switcher mode.
	pub window_mode_prefix: String,
	/// Prefix string that switches into file search mode.
	pub file_mode_prefix: String,
	/// Prefix string that switches into dictionary mode.
	pub dictionary_mode_prefix: String,
	/// Prefix string that switches into disk ejection mode.
	pub eject_mode_prefix: String,
	/// Fuzzy-sound pinyin flags.
	pub fuzzy_pinyin: FuzzyPinyinConfig,
	/// Root directories searched in file mode.
	pub search_paths: Vec<String>,
	/// Excluded path patterns.
	pub excluded_paths: Vec<String>,
}

impl From<core::Config> for Config {
	fn from(value: core::Config) -> Self {
		Self {
			hotkey: value.hotkey,
			replace_system_window_switcher: value.replace_system_window_switcher,
			panel_input_source: value.panel_input_source,
			show_status_bar_icon: value.show_status_bar_icon,
			show_windows_on_empty_query: value.show_windows_on_empty_query,
			show_recent_on_empty_query: value.show_recent_on_empty_query,
			max_results: value.max_results,
			panel_width: value.panel_width,
			density: value.density.into(),
			font_size: value.font_size,
			row_padding: value.row_padding,
			window_mode_prefix: value.window_mode_prefix,
			file_mode_prefix: value.file_mode_prefix,
			dictionary_mode_prefix: value.dictionary_mode_prefix,
			eject_mode_prefix: value.eject_mode_prefix,
			fuzzy_pinyin: value.fuzzy_pinyin.into(),
			search_paths: value.search_paths,
			excluded_paths: value.excluded_paths,
		}
	}
}

impl From<Config> for core::Config {
	fn from(value: Config) -> Self {
		Self {
			hotkey: value.hotkey,
			replace_system_window_switcher: value.replace_system_window_switcher,
			panel_input_source: value.panel_input_source,
			show_status_bar_icon: value.show_status_bar_icon,
			show_windows_on_empty_query: value.show_windows_on_empty_query,
			show_recent_on_empty_query: value.show_recent_on_empty_query,
			max_results: value.max_results,
			panel_width: value.panel_width,
			density: value.density.into(),
			font_size: value.font_size,
			row_padding: value.row_padding,
			window_mode_prefix: value.window_mode_prefix,
			file_mode_prefix: value.file_mode_prefix,
			dictionary_mode_prefix: value.dictionary_mode_prefix,
			eject_mode_prefix: value.eject_mode_prefix,
			fuzzy_pinyin: value.fuzzy_pinyin.into(),
			search_paths: value.search_paths,
			excluded_paths: value.excluded_paths,
		}
	}
}

/// Choice offered in a select setting control.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct SettingOption {
	/// Machine value submitted in [`SettingValue::Text`].
	pub value: String,
	/// Human-readable display label.
	pub label: String,
}

impl From<core::SettingOption> for SettingOption {
	fn from(value: core::SettingOption) -> Self {
		Self {
			value: value.value,
			label: value.label,
		}
	}
}

/// Widget kind and constraints for a setting field.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum SettingKind {
	/// Boolean toggle switch.
	Toggle,
	/// Integer slider with inclusive bounds and step size.
	Slider {
		/// Minimum allowed value.
		min: i32,
		/// Maximum allowed value.
		max: i32,
		/// Step increment.
		step: i32,
	},
	/// Single choice from fixed options.
	Select {
		/// Available choices.
		options: Vec<SettingOption>,
	},
	/// Free-form text input.
	Text,
	/// Global keyboard shortcut recorder.
	Hotkey,
	/// Ordered list of path or source strings.
	StringList,
}

impl From<core::SettingKind> for SettingKind {
	fn from(value: core::SettingKind) -> Self {
		match value {
			core::SettingKind::Toggle => Self::Toggle,
			core::SettingKind::Slider { min, max, step } => Self::Slider { min, max, step },
			core::SettingKind::Select { options } => Self::Select {
				options: options.into_iter().map(Into::into).collect(),
			},
			core::SettingKind::Text => Self::Text,
			core::SettingKind::Hotkey => Self::Hotkey,
			core::SettingKind::StringList => Self::StringList,
		}
	}
}

/// Typed value carried in settings schemas and update events.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum SettingValue {
	/// Boolean toggle value.
	Bool {
		/// Current boolean flag.
		value: bool,
	},
	/// Integer slider value.
	Int {
		/// Current integer value.
		value: i32,
	},
	/// String value for text, hotkey, or select fields.
	Text {
		/// Current string value.
		value: String,
	},
	/// Ordered string list.
	StringList {
		/// Current string entries.
		values: Vec<String>,
	},
}

impl From<core::SettingValue> for SettingValue {
	fn from(value: core::SettingValue) -> Self {
		match value {
			core::SettingValue::Bool(value) => Self::Bool { value },
			core::SettingValue::Int(value) => Self::Int { value },
			core::SettingValue::Text(value) => Self::Text { value },
			core::SettingValue::StringList(values) => Self::StringList { values },
		}
	}
}

impl From<SettingValue> for core::SettingValue {
	fn from(value: SettingValue) -> Self {
		match value {
			SettingValue::Bool { value } => Self::Bool(value),
			SettingValue::Int { value } => Self::Int(value),
			SettingValue::Text { value } => Self::Text(value),
			SettingValue::StringList { values } => Self::StringList(values),
		}
	}
}

/// Declarative descriptor for a single configurable field.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct SettingField {
	/// Stable dot-separated key.
	pub key: String,
	/// Human-readable label.
	pub label: String,
	/// Helper description.
	pub description: String,
	/// Control kind and constraints.
	pub kind: SettingKind,
	/// Current typed value.
	pub value: SettingValue,
}

impl From<core::SettingField> for SettingField {
	fn from(value: core::SettingField) -> Self {
		Self {
			key: value.key,
			label: value.label,
			description: value.description,
			kind: value.kind.into(),
			value: value.value.into(),
		}
	}
}

/// Sub-section rendered inside a [`SettingGroup`] form.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct SettingSection {
	/// Stable section identifier within its group.
	pub id: String,
	/// Optional heading rendered above this form section (empty omits the header).
	pub title: String,
	/// Optional subtitle rendered below the section heading.
	pub description: Option<String>,
	/// Ordered fields in this section.
	pub fields: Vec<SettingField>,
}

impl From<core::SettingSection> for SettingSection {
	fn from(value: core::SettingSection) -> Self {
		Self {
			id: value.id,
			title: value.title,
			description: value.description,
			fields: value.fields.into_iter().map(Into::into).collect(),
		}
	}
}

/// Logical page grouping related [`SettingSection`] blocks in the settings sidebar.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct SettingGroup {
	/// Stable group identifier.
	pub id: String,
	/// Sidebar label.
	pub title: String,
	/// Ordered form sections in this group.
	pub sections: Vec<SettingSection>,
}

impl From<core::SettingGroup> for SettingGroup {
	fn from(value: core::SettingGroup) -> Self {
		Self {
			id: value.id,
			title: value.title,
			sections: value.sections.into_iter().map(Into::into).collect(),
		}
	}
}

/// Complete schema-driven settings form.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct SettingsSchema {
	/// Ordered setting groups.
	pub groups: Vec<SettingGroup>,
}

impl From<core::SettingsSchema> for SettingsSchema {
	fn from(value: core::SettingsSchema) -> Self {
		Self {
			groups: value.groups.into_iter().map(Into::into).collect(),
		}
	}
}

// MARK: Index records and input events

/// Category of an indexed launcher item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum ItemKind {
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
}

impl From<ItemKind> for core::ItemKind {
	fn from(value: ItemKind) -> Self {
		match value {
			ItemKind::App => Self::App,
			ItemKind::Window => Self::Window,
			ItemKind::File => Self::File,
			ItemKind::Command => Self::Command,
			ItemKind::SystemSetting => Self::SystemSetting,
			ItemKind::Disk => Self::Disk,
		}
	}
}

impl From<core::ItemKind> for ItemKind {
	fn from(value: core::ItemKind) -> Self {
		match value {
			core::ItemKind::App => Self::App,
			core::ItemKind::Window => Self::Window,
			core::ItemKind::File => Self::File,
			core::ItemKind::Command => Self::Command,
			core::ItemKind::SystemSetting => Self::SystemSetting,
			core::ItemKind::Disk => Self::Disk,
		}
	}
}

/// Desktop / virtual workspace placement metadata for an open window.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct WindowSpace {
	/// Stable OS space/desktop identifier.
	pub id: u64,
	/// Display label for this space (for example, `"Desktop 2"` or `"Safari"`).
	pub label: String,
	/// Zero-based Mission Control display order.
	pub order: u32,
	/// Whether this space is currently active on any display.
	pub is_current: bool,
}

impl From<WindowSpace> for core::WindowSpace {
	fn from(value: WindowSpace) -> Self {
		Self {
			id: value.id,
			label: value.label,
			order: value.order,
			is_current: value.is_current,
		}
	}
}

impl From<core::WindowSpace> for WindowSpace {
	fn from(value: core::WindowSpace) -> Self {
		Self {
			id: value.id,
			label: value.label,
			order: value.order,
			is_current: value.is_current,
		}
	}
}

/// Kind-specific metadata carried by an [`IndexRecord`].
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum ItemPayload {
	/// Installed application metadata.
	App {
		/// Bundle identifier or AppUserModelID, when available.
		bundle_id: Option<String>,
		/// Path to the application bundle or executable.
		path: String,
	},
	/// Open OS window metadata.
	Window {
		/// OS window identifier.
		window_id: u64,
		/// Owning application name.
		app_name: String,
		/// Owning process identifier.
		pid: u32,
		/// Optional desktop/Space placement metadata (`None` treats the window as
		/// always belonging to the current desktop).
		space: Option<WindowSpace>,
	},
	/// Filesystem entry metadata.
	File {
		/// Full path on disk.
		path: String,
		/// Whether this entry is a directory.
		is_dir: bool,
		/// File size in bytes, when known.
		size_bytes: Option<u64>,
		/// Modification timestamp in Unix seconds, when known.
		modified_unix_secs: Option<i64>,
	},
	/// Built-in command metadata.
	Command {
		/// Stable command identifier.
		command_id: String,
	},
	/// OS system settings pane or sub-section metadata.
	SystemSetting {
		/// Deep-link URL (`x-apple.systempreferences:...` or `ms-settings:...`), when available.
		url: Option<String>,
		/// Filesystem bundle path (for example, a third-party `.prefPane`), when applicable.
		path: Option<String>,
	},
	/// Removable disk, external drive, or mounted disk image metadata.
	Disk {
		/// Mounted filesystem path (for example, `"/Volumes/Backup"`).
		mount_point: String,
		/// Optional OS device identifier (for example, `"disk4s1"` on macOS).
		bsd_name: Option<String>,
		/// Optional whole-disk device identifier (for example, `"disk4"` on macOS).
		whole_disk: Option<String>,
		/// Human-readable device category label.
		kind_label: String,
		/// Volume capacity in bytes, when known.
		size_bytes: Option<u64>,
	},
}

impl From<ItemPayload> for core::ItemPayload {
	fn from(value: ItemPayload) -> Self {
		match value {
			ItemPayload::App { bundle_id, path } => Self::App { bundle_id, path },
			ItemPayload::Window {
				window_id,
				app_name,
				pid,
				space,
			} => Self::Window {
				window_id,
				app_name,
				pid,
				space: space.map(Into::into),
			},
			ItemPayload::File {
				path,
				is_dir,
				size_bytes,
				modified_unix_secs,
			} => Self::File {
				path,
				is_dir,
				size_bytes,
				modified_unix_secs,
			},
			ItemPayload::Command { command_id } => Self::Command { command_id },
			ItemPayload::SystemSetting { url, path } => Self::SystemSetting { url, path },
			ItemPayload::Disk {
				mount_point,
				bsd_name,
				whole_disk,
				kind_label,
				size_bytes,
			} => Self::Disk {
				mount_point,
				bsd_name,
				whole_disk,
				kind_label,
				size_bytes,
			},
		}
	}
}

impl From<core::ItemPayload> for ItemPayload {
	fn from(value: core::ItemPayload) -> Self {
		match value {
			core::ItemPayload::App { bundle_id, path } => Self::App { bundle_id, path },
			core::ItemPayload::Window {
				window_id,
				app_name,
				pid,
				space,
			} => Self::Window {
				window_id,
				app_name,
				pid,
				space: space.map(Into::into),
			},
			core::ItemPayload::File {
				path,
				is_dir,
				size_bytes,
				modified_unix_secs,
			} => Self::File {
				path,
				is_dir,
				size_bytes,
				modified_unix_secs,
			},
			core::ItemPayload::Command { command_id } => Self::Command { command_id },
			core::ItemPayload::SystemSetting { url, path } => Self::SystemSetting { url, path },
			core::ItemPayload::Disk {
				mount_point,
				bsd_name,
				whole_disk,
				kind_label,
				size_bytes,
			} => Self::Disk {
				mount_point,
				bsd_name,
				whole_disk,
				kind_label,
				size_bytes,
			},
		}
	}
}

/// Searchable record supplied by platform discovery adapters.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct IndexRecord {
	/// Stable unique identifier.
	pub id: String,
	/// Item category.
	pub kind: ItemKind,
	/// Primary display label.
	pub title: String,
	/// Secondary metadata line.
	pub subtitle: Option<String>,
	/// Additional searchable names (such as localized bilingual app names).
	pub aliases: Vec<String>,
	/// Opaque icon key.
	pub icon_key: String,
	/// Kind-specific payload.
	pub payload: ItemPayload,
}

impl From<IndexRecord> for core::IndexRecord {
	fn from(value: IndexRecord) -> Self {
		Self {
			id: value.id,
			kind: value.kind.into(),
			title: value.title,
			subtitle: value.subtitle,
			aliases: value.aliases,
			icon_key: value.icon_key,
			payload: value.payload.into(),
		}
	}
}

impl From<core::IndexRecord> for IndexRecord {
	fn from(value: core::IndexRecord) -> Self {
		Self {
			id: value.id,
			kind: value.kind.into(),
			title: value.title,
			subtitle: value.subtitle,
			aliases: value.aliases,
			icon_key: value.icon_key,
			payload: value.payload.into(),
		}
	}
}

/// Focus calibration carried by a fast [`InputEvent::WindowsSynced`] snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum WindowFocusUpdate {
	/// Keep the previously tracked focused window unchanged.
	Unchanged,
	/// Focus is confirmed to be outside standard user windows (for example, Finder Desktop).
	None,
	/// Focus is confirmed on the standard window with this OS identifier.
	Window {
		/// OS window identifier.
		window_id: u64,
	},
}

impl From<WindowFocusUpdate> for core::WindowFocusUpdate {
	fn from(value: WindowFocusUpdate) -> Self {
		match value {
			WindowFocusUpdate::Unchanged => Self::Unchanged,
			WindowFocusUpdate::None => Self::None,
			WindowFocusUpdate::Window { window_id } => Self::Window(window_id),
		}
	}
}

impl From<core::WindowFocusUpdate> for WindowFocusUpdate {
	fn from(value: core::WindowFocusUpdate) -> Self {
		match value {
			core::WindowFocusUpdate::Unchanged => Self::Unchanged,
			core::WindowFocusUpdate::None => Self::None,
			core::WindowFocusUpdate::Window(window_id) => Self::Window { window_id },
		}
	}
}

/// Fast OS window snapshot (~1-2 ms) used for synchronous quick-switcher
/// reconciliation before background Accessibility enumeration completes.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct QuickWindowSnapshot {
	/// All live OS window IDs across all layers (including allowlisted self windows).
	pub live_window_ids: Vec<u64>,
	/// Candidate standard desktop windows ordered front-to-back.
	pub candidate_windows: Vec<IndexRecord>,
	/// Calibrated focus update resolved by the fast snapshot.
	pub focus_update: WindowFocusUpdate,
	/// Currently active OS space/desktop identifiers across displays.
	pub active_space_ids: Vec<u64>,
}

impl From<ashley_platform::QuickWindowSnapshot> for QuickWindowSnapshot {
	fn from(value: ashley_platform::QuickWindowSnapshot) -> Self {
		Self {
			live_window_ids: value.live_window_ids,
			candidate_windows: value
				.candidate_windows
				.into_iter()
				.map(Into::into)
				.collect(),
			focus_update: value.focus_update.into(),
			active_space_ids: value.active_space_ids,
		}
	}
}

/// Standard user window owned by Ashley itself (such as the Settings window)
/// that should be included in window switching while floating launcher panels
/// remain excluded.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct SelfWindow {
	/// OS window identifier (`NSWindow.windowNumber` / `CGWindowID` on macOS).
	pub window_id: u64,
	/// Current window title.
	pub title: String,
}

impl From<SelfWindow> for ashley_platform::SelfWindow {
	fn from(value: SelfWindow) -> Self {
		Self {
			window_id: value.window_id,
			title: value.title,
		}
	}
}

/// Cached currency exchange-rate snapshot normalized to a base currency.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct ExchangeRates {
	/// Canonical uppercase ISO-4217 base currency code (for example, `"USD"`).
	pub base: String,
	/// Conversion rates expressed as `units of key per 1 unit of base`.
	pub rates: std::collections::HashMap<String, f64>,
	/// Unix timestamp in seconds when this snapshot was fetched.
	pub updated_at_secs: u64,
	/// Maximum age in seconds before triggering a background refresh.
	pub ttl_secs: u64,
}

impl From<core::calc::ExchangeRates> for ExchangeRates {
	fn from(value: core::calc::ExchangeRates) -> Self {
		Self {
			base: value.base,
			rates: value.rates.into_iter().collect(),
			updated_at_secs: value.updated_at_secs,
			ttl_secs: value.ttl_secs,
		}
	}
}

impl From<ExchangeRates> for core::calc::ExchangeRates {
	fn from(value: ExchangeRates) -> Self {
		let mut table = core::calc::ExchangeRates::new(value.base, value.rates, value.updated_at_secs);
		if value.ttl_secs > 0 {
			table.ttl_secs = value.ttl_secs;
		}
		table
	}
}

/// Outcome of resolving a filesystem path query (`~...` or `/...`) in file mode.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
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

impl From<core::FilePathMatchKind> for FilePathMatchKind {
	fn from(value: core::FilePathMatchKind) -> Self {
		match value {
			core::FilePathMatchKind::Directory => Self::Directory,
			core::FilePathMatchKind::Prefix { prefix } => Self::Prefix { prefix },
			core::FilePathMatchKind::File => Self::File,
			core::FilePathMatchKind::NotFound => Self::NotFound,
		}
	}
}

impl From<FilePathMatchKind> for core::FilePathMatchKind {
	fn from(value: FilePathMatchKind) -> Self {
		match value {
			FilePathMatchKind::Directory => Self::Directory,
			FilePathMatchKind::Prefix { prefix } => Self::Prefix { prefix },
			FilePathMatchKind::File => Self::File,
			FilePathMatchKind::NotFound => Self::NotFound,
		}
	}
}

/// Result returned by [`crate::platform_match_file_path`].
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FilePathMatchResult {
	/// Classification of how the path query resolved.
	pub kind: FilePathMatchKind,
	/// User home directory path used to preserve `~` formatting during Tab completion.
	pub home_dir: Option<String>,
	/// Matched filesystem entries in display order.
	pub items: Vec<IndexRecord>,
}

/// Input event forwarded from native shells into [`crate::LauncherSession::step`].
#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
pub enum InputEvent {
	/// Launcher panel became visible.
	PanelShown {
		/// Current Unix timestamp in seconds.
		now_secs: u64,
		/// Active OS input source identifier captured before opening, if available.
		current_input_source: Option<String>,
	},
	/// Launcher panel was dismissed.
	PanelHidden,
	/// Search input text changed.
	QueryChanged {
		/// Current text field contents.
		text: String,
		/// Current Unix timestamp in seconds.
		now_secs: u64,
	},
	/// User navigated upward (`delta < 0`) or downward (`delta > 0`) via arrow keys
	/// or `Ctrl+P` / `Ctrl+N`.
	Navigate {
		/// Signed step delta.
		delta: i32,
	},
	/// Row directly highlighted by index.
	SelectIndex {
		/// Zero-based index in the active list.
		index: u32,
	},
	/// User pressed Enter / Return.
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
	/// User pressed Backspace on an empty query input.
	BackspaceOnEmpty,
	/// User explicitly entered a mode.
	EnterMode {
		/// Target mode.
		mode: ModeId,
		/// Current Unix timestamp in seconds.
		now_secs: u64,
	},
	/// User toggled the context action menu (`Cmd+K` / `Ctrl+K`).
	ToggleActionMenu,
	/// User edited the filter inside the open action menu.
	ActionMenuQueryChanged {
		/// Action filter query text.
		text: String,
	},
	/// User triggered a specific action by ID.
	TriggerAction {
		/// Action identifier.
		action_id: String,
		/// Current Unix timestamp in seconds.
		now_secs: u64,
	},
	/// User opened the settings window.
	OpenSettings {
		/// Optional target settings group ID to focus (for example, `"about"`).
		group: Option<String>,
	},
	/// User closed the settings window.
	CloseSettings,
	/// User edited a schema-driven setting field.
	UpdateSetting {
		/// Dot-separated setting key.
		key: String,
		/// New typed value.
		value: SettingValue,
	},
	/// Platform adapter refreshed installed apps.
	AppsUpdated {
		/// Discovered applications.
		items: Vec<IndexRecord>,
		/// Current Unix timestamp in seconds.
		now_secs: u64,
	},
	/// Platform adapter refreshed OS system settings panes and sub-sections.
	SystemSettingsUpdated {
		/// Discovered system settings entries.
		items: Vec<IndexRecord>,
		/// Current Unix timestamp in seconds.
		now_secs: u64,
	},
	/// Platform adapter refreshed open windows.
	WindowsUpdated {
		/// Open windows.
		items: Vec<IndexRecord>,
		/// Current Unix timestamp in seconds.
		now_secs: u64,
	},
	/// Platform adapter delivered live OS window IDs to prune closed windows
	/// before a full enumeration finishes.
	WindowsPruned {
		/// OS window identifiers confirmed to still exist.
		live_window_ids: Vec<u64>,
		/// Current Unix timestamp in seconds.
		now_secs: u64,
	},
	/// Platform adapter delivered a fast WindowServer snapshot that prunes closed
	/// windows, backfills newly opened windows, and calibrates active focus.
	WindowsSynced {
		/// OS window identifiers confirmed to still exist across all layers.
		live_window_ids: Vec<u64>,
		/// Candidate standard desktop windows ordered front-to-back.
		candidate_windows: Vec<IndexRecord>,
		/// Calibrated focus state resolved by the fast snapshot.
		focus_update: WindowFocusUpdate,
		/// Currently active OS space/desktop identifiers across displays.
		active_space_ids: Vec<u64>,
		/// Current Unix timestamp in seconds.
		now_secs: u64,
	},
	/// Platform adapter observed a change in the OS focused user window.
	WindowFocusChanged {
		/// OS window identifier of the focused standard window, or `None` when
		/// focus moved off standard user windows (for example, Finder Desktop).
		window_id: Option<u64>,
	},
	/// User triggered or stepped the hold-and-release quick window switcher.
	WindowSwitcherStep {
		/// Signed step direction (`+1` forward, `-1` backward).
		delta: i32,
		/// Current Unix timestamp in seconds.
		now_secs: u64,
	},
	/// Platform adapter returned file search results.
	FileSearchResults {
		/// Request ID from [`Effect::SearchFiles`].
		request_id: u64,
		/// Candidate file records.
		items: Vec<IndexRecord>,
		/// Current Unix timestamp in seconds.
		now_secs: u64,
	},
	/// Platform adapter returned filesystem path-matching results.
	FilePathResults {
		/// Request ID from [`Effect::MatchFilePath`].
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
	/// Platform adapter returned dictionary entries.
	DictionaryResults {
		/// Request ID from [`Effect::QueryDictionary`].
		request_id: u64,
		/// Structured entries returned by the dictionary provider.
		entries: Vec<DictEntry>,
		/// Optional error message.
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
	/// Platform adapter delivered an updated currency exchange-rate snapshot.
	ExchangeRatesUpdated {
		/// Parsed exchange-rate snapshot when fetching succeeded.
		rates: Option<ExchangeRates>,
		/// Optional error message when fetching failed.
		error: Option<String>,
		/// Current Unix timestamp in seconds.
		now_secs: u64,
	},
}

impl From<InputEvent> for core::InputEvent {
	fn from(value: InputEvent) -> Self {
		match value {
			InputEvent::PanelShown {
				now_secs,
				current_input_source,
			} => Self::PanelShown {
				now_secs,
				current_input_source,
			},
			InputEvent::PanelHidden => Self::PanelHidden,
			InputEvent::QueryChanged { text, now_secs } => Self::QueryChanged { text, now_secs },
			InputEvent::Navigate { delta } => Self::Navigate { delta },
			InputEvent::SelectIndex { index } => Self::SelectIndex { index },
			InputEvent::Confirm { now_secs } => Self::Confirm { now_secs },
			InputEvent::CompleteSelection { now_secs } => Self::CompleteSelection { now_secs },
			InputEvent::Cancel => Self::Cancel,
			InputEvent::BackspaceOnEmpty => Self::BackspaceOnEmpty,
			InputEvent::EnterMode { mode, now_secs } => Self::EnterMode {
				mode: mode.into(),
				now_secs,
			},
			InputEvent::ToggleActionMenu => Self::ToggleActionMenu,
			InputEvent::ActionMenuQueryChanged { text } => Self::ActionMenuQueryChanged { text },
			InputEvent::TriggerAction {
				action_id,
				now_secs,
			} => Self::TriggerAction {
				action_id,
				now_secs,
			},
			InputEvent::OpenSettings { group } => Self::OpenSettings { group },
			InputEvent::CloseSettings => Self::CloseSettings,
			InputEvent::UpdateSetting { key, value } => Self::UpdateSetting {
				key,
				value: value.into(),
			},
			InputEvent::AppsUpdated { items, now_secs } => Self::AppsUpdated {
				items: items.into_iter().map(Into::into).collect(),
				now_secs,
			},
			InputEvent::SystemSettingsUpdated { items, now_secs } => Self::SystemSettingsUpdated {
				items: items.into_iter().map(Into::into).collect(),
				now_secs,
			},
			InputEvent::WindowsUpdated { items, now_secs } => Self::WindowsUpdated {
				items: items.into_iter().map(Into::into).collect(),
				now_secs,
			},
			InputEvent::WindowsPruned {
				live_window_ids,
				now_secs,
			} => Self::WindowsPruned {
				live_window_ids,
				now_secs,
			},
			InputEvent::WindowsSynced {
				live_window_ids,
				candidate_windows,
				focus_update,
				active_space_ids,
				now_secs,
			} => Self::WindowsSynced {
				live_window_ids,
				candidate_windows: candidate_windows.into_iter().map(Into::into).collect(),
				focus_update: focus_update.into(),
				active_space_ids,
				now_secs,
			},
			InputEvent::WindowFocusChanged { window_id } => Self::WindowFocusChanged { window_id },
			InputEvent::WindowSwitcherStep { delta, now_secs } => {
				Self::WindowSwitcherStep { delta, now_secs }
			}
			InputEvent::FileSearchResults {
				request_id,
				items,
				now_secs,
			} => Self::FileSearchResults {
				request_id,
				items: items.into_iter().map(Into::into).collect(),
				now_secs,
			},
			InputEvent::FilePathResults {
				request_id,
				kind,
				home_dir,
				items,
				now_secs,
			} => Self::FilePathResults {
				request_id,
				kind: kind.into(),
				home_dir,
				items: items.into_iter().map(Into::into).collect(),
				now_secs,
			},
			InputEvent::DictionaryResults {
				request_id,
				entries,
				error,
			} => Self::DictionaryResults {
				request_id,
				entries: entries.into_iter().map(Into::into).collect(),
				error,
			},
			InputEvent::DisksUpdated { items, now_secs } => Self::DisksUpdated {
				items: items.into_iter().map(Into::into).collect(),
				now_secs,
			},
			InputEvent::InputSourcesUpdated { sources } => Self::InputSourcesUpdated {
				sources: sources.into_iter().map(Into::into).collect(),
			},
			InputEvent::InputSourceChanged { source_id } => Self::InputSourceChanged { source_id },
			InputEvent::ExchangeRatesUpdated {
				rates,
				error,
				now_secs,
			} => Self::ExchangeRatesUpdated {
				rates: rates.map(Into::into),
				error,
				now_secs,
			},
		}
	}
}

// MARK: Effects and view state

/// Side-effect command returned to the native shell / platform layer.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum Effect {
	/// Launch or activate an application.
	LaunchApp {
		/// Canonical path to the bundle or executable.
		path: String,
		/// Optional bundle identifier / AppUserModelID.
		bundle_id: Option<String>,
	},
	/// Raise and focus a specific open window.
	FocusWindow {
		/// OS window identifier.
		window_id: u64,
		/// Owning process identifier.
		pid: u32,
	},
	/// Open a file with the OS default handler.
	OpenFile {
		/// Path to open.
		path: String,
	},
	/// Open a URL with the OS default handler (for example, `x-apple.systempreferences:...`).
	OpenUrl {
		/// URL to open.
		url: String,
	},
	/// Reveal a file or bundle in Finder / Explorer.
	RevealFile {
		/// Path to reveal.
		path: String,
	},
	/// Copy UTF-8 text to the system clipboard.
	CopyText {
		/// Text to copy.
		text: String,
	},
	/// Query the offline dictionary provider asynchronously.
	QueryDictionary {
		/// Monotonic request ID.
		request_id: u64,
		/// Query text without mode prefix.
		query: String,
		/// Maximum entries requested.
		limit: u32,
	},
	/// Run a scoped file search asynchronously.
	SearchFiles {
		/// Monotonic request ID.
		request_id: u64,
		/// Query text without mode prefix.
		query: String,
		/// Root search directories.
		paths: Vec<String>,
		/// Excluded path patterns.
		excluded_paths: Vec<String>,
		/// Maximum results requested.
		limit: u32,
	},
	/// Resolve a filesystem path query (`~...` or `/...`) asynchronously.
	MatchFilePath {
		/// Monotonic request ID.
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
	/// Rescan currently mounted removable/ejectable disks.
	RefreshDisks,
	/// Rescan installed applications and open windows.
	RefreshIndex,
	/// Fetch and cache the latest currency exchange rates.
	FetchExchangeRates,
	/// Hide the floating launcher panel.
	HidePanel,
	/// Create and show the schema-driven settings window.
	OpenSettingsWindow {
		/// Optional target settings group ID to select (for example, `"about"`).
		group: Option<String>,
	},
	/// Close and destroy the settings window.
	CloseSettingsWindow,
	/// Persist validated user configuration to disk.
	PersistConfig {
		/// Updated configuration snapshot.
		config: Config,
	},
	/// Persist updated local frecency usage history to disk.
	PersistFrecency,
	/// Persist updated query history and prefix-mode recent items to disk.
	PersistHistory,
	/// Switch the active OS keyboard input source (layout or IME) to `source_id`.
	SelectInputSource {
		/// OS-specific input source identifier.
		source_id: String,
	},
	/// Restore `previous_source_id` if the active input source is still `expected_current_source_id`.
	RestoreInputSource {
		/// Input source active before the launcher panel opened.
		previous_source_id: String,
		/// Input source that Ashley switched to when opening.
		expected_current_source_id: String,
	},
}

impl From<core::Effect> for Effect {
	fn from(value: core::Effect) -> Self {
		match value {
			core::Effect::LaunchApp { path, bundle_id } => Self::LaunchApp { path, bundle_id },
			core::Effect::FocusWindow { window_id, pid } => Self::FocusWindow { window_id, pid },
			core::Effect::OpenFile { path } => Self::OpenFile { path },
			core::Effect::OpenUrl { url } => Self::OpenUrl { url },
			core::Effect::RevealFile { path } => Self::RevealFile { path },
			core::Effect::CopyText { text } => Self::CopyText { text },
			core::Effect::QueryDictionary {
				request_id,
				query,
				limit,
			} => Self::QueryDictionary {
				request_id,
				query,
				limit,
			},
			core::Effect::SearchFiles {
				request_id,
				query,
				paths,
				excluded_paths,
				limit,
			} => Self::SearchFiles {
				request_id,
				query,
				paths,
				excluded_paths,
				limit,
			},
			core::Effect::MatchFilePath {
				request_id,
				query,
				limit,
			} => Self::MatchFilePath {
				request_id,
				query,
				limit,
			},
			core::Effect::EjectDisk {
				mount_point,
				bsd_name,
			} => Self::EjectDisk {
				mount_point,
				bsd_name,
			},
			core::Effect::EjectAllDisks => Self::EjectAllDisks,
			core::Effect::RefreshDisks => Self::RefreshDisks,
			core::Effect::RefreshIndex => Self::RefreshIndex,
			core::Effect::FetchExchangeRates => Self::FetchExchangeRates,
			core::Effect::HidePanel => Self::HidePanel,
			core::Effect::OpenSettingsWindow { group } => Self::OpenSettingsWindow { group },
			core::Effect::CloseSettingsWindow => Self::CloseSettingsWindow,
			core::Effect::PersistConfig { config } => Self::PersistConfig {
				config: config.into(),
			},
			core::Effect::PersistFrecency => Self::PersistFrecency,
			core::Effect::PersistHistory => Self::PersistHistory,
			core::Effect::SelectInputSource { source_id } => Self::SelectInputSource { source_id },
			core::Effect::RestoreInputSource {
				previous_source_id,
				expected_current_source_id,
			} => Self::RestoreInputSource {
				previous_source_id,
				expected_current_source_id,
			},
		}
	}
}

impl From<Effect> for core::Effect {
	fn from(value: Effect) -> Self {
		match value {
			Effect::LaunchApp { path, bundle_id } => Self::LaunchApp { path, bundle_id },
			Effect::FocusWindow { window_id, pid } => Self::FocusWindow { window_id, pid },
			Effect::OpenFile { path } => Self::OpenFile { path },
			Effect::OpenUrl { url } => Self::OpenUrl { url },
			Effect::RevealFile { path } => Self::RevealFile { path },
			Effect::CopyText { text } => Self::CopyText { text },
			Effect::QueryDictionary {
				request_id,
				query,
				limit,
			} => Self::QueryDictionary {
				request_id,
				query,
				limit,
			},
			Effect::SearchFiles {
				request_id,
				query,
				paths,
				excluded_paths,
				limit,
			} => Self::SearchFiles {
				request_id,
				query,
				paths,
				excluded_paths,
				limit,
			},
			Effect::MatchFilePath {
				request_id,
				query,
				limit,
			} => Self::MatchFilePath {
				request_id,
				query,
				limit,
			},
			Effect::EjectDisk {
				mount_point,
				bsd_name,
			} => Self::EjectDisk {
				mount_point,
				bsd_name,
			},
			Effect::EjectAllDisks => Self::EjectAllDisks,
			Effect::RefreshDisks => Self::RefreshDisks,
			Effect::RefreshIndex => Self::RefreshIndex,
			Effect::FetchExchangeRates => Self::FetchExchangeRates,
			Effect::HidePanel => Self::HidePanel,
			Effect::OpenSettingsWindow { group } => Self::OpenSettingsWindow { group },
			Effect::CloseSettingsWindow => Self::CloseSettingsWindow,
			Effect::PersistConfig { config } => Self::PersistConfig {
				config: config.into(),
			},
			Effect::PersistFrecency => Self::PersistFrecency,
			Effect::PersistHistory => Self::PersistHistory,
			Effect::SelectInputSource { source_id } => Self::SelectInputSource { source_id },
			Effect::RestoreInputSource {
				previous_source_id,
				expected_current_source_id,
			} => Self::RestoreInputSource {
				previous_source_id,
				expected_current_source_id,
			},
		}
	}
}

/// Discrete launcher panel height tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum WindowTier {
	/// Search bar only.
	Compact,
	/// Search bar plus result list and/or horizontal split detail pane.
	Expanded,
}

impl From<core::WindowTier> for WindowTier {
	fn from(value: core::WindowTier) -> Self {
		match value {
			core::WindowTier::Compact => Self::Compact,
			core::WindowTier::Expanded => Self::Expanded,
		}
	}
}

/// UTF-8 byte range highlighting matched characters in a row title.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct HighlightSpan {
	/// Inclusive start UTF-8 byte offset.
	pub start: u32,
	/// Exclusive end UTF-8 byte offset.
	pub end: u32,
}

impl From<core::HighlightSpan> for HighlightSpan {
	fn from(value: core::HighlightSpan) -> Self {
		Self {
			start: value.start,
			end: value.end,
		}
	}
}

/// Visual kind tag for a [`ResultRow`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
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
	/// Dictionary entry.
	DictionaryEntry,
	/// Inline calculator evaluation result.
	Calculator,
}

impl From<core::RowKind> for RowKind {
	fn from(value: core::RowKind) -> Self {
		match value {
			core::RowKind::App => Self::App,
			core::RowKind::Window => Self::Window,
			core::RowKind::File => Self::File,
			core::RowKind::Command => Self::Command,
			core::RowKind::SystemSetting => Self::SystemSetting,
			core::RowKind::Disk => Self::Disk,
			core::RowKind::DictionaryEntry => Self::DictionaryEntry,
			core::RowKind::Calculator => Self::Calculator,
		}
	}
}

/// Single row rendered in the launcher result list.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ResultRow {
	/// Stable item identifier.
	pub id: String,
	/// Visual category.
	pub kind: RowKind,
	/// Optional non-selectable group header rendered immediately above this row.
	pub section_header: Option<String>,
	/// Primary display text.
	pub title: String,
	/// Optional secondary metadata line.
	pub subtitle: Option<String>,
	/// Optional compact trailing badge label.
	pub badge: Option<String>,
	/// Optional opaque icon key.
	pub icon_key: Option<String>,
	/// Highlighted UTF-8 byte ranges in [`Self::title`].
	pub highlights: Vec<HighlightSpan>,
	/// Matched secondary alias when it outscored [`Self::title`] with different highlighted characters.
	pub matched_alias: Option<String>,
	/// Highlighted UTF-8 byte ranges in [`Self::matched_alias`].
	pub alias_highlights: Vec<HighlightSpan>,
}

impl From<core::ResultRow> for ResultRow {
	fn from(value: core::ResultRow) -> Self {
		Self {
			id: value.id,
			kind: value.kind.into(),
			section_header: value.section_header,
			title: value.title,
			subtitle: value.subtitle,
			badge: value.badge,
			icon_key: value.icon_key,
			highlights: value.highlights.into_iter().map(Into::into).collect(),
			matched_alias: value.matched_alias,
			alias_highlights: value.alias_highlights.into_iter().map(Into::into).collect(),
		}
	}
}

/// Content rendered in the horizontal split detail pane.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum DetailPane {
	/// Structured offline dictionary entry.
	Dictionary {
		/// Entry to display.
		entry: DictEntry,
	},
	/// Metadata preview for a selected file or directory.
	FilePreview {
		/// Display name.
		name: String,
		/// Full path on disk.
		path: String,
		/// Whether this entry is a directory.
		is_dir: bool,
		/// File size in bytes, when known.
		size_bytes: Option<u64>,
		/// Modification timestamp in Unix seconds, when known.
		modified_unix_secs: Option<i64>,
	},
	/// Informational or error state inside the split pane.
	Message {
		/// Heading text.
		title: String,
		/// Explanatory body text.
		body: String,
	},
}

impl From<core::DetailPane> for DetailPane {
	fn from(value: core::DetailPane) -> Self {
		match value {
			core::DetailPane::Dictionary { entry } => Self::Dictionary {
				entry: entry.into(),
			},
			core::DetailPane::FilePreview {
				name,
				path,
				is_dir,
				size_bytes,
				modified_unix_secs,
			} => Self::FilePreview {
				name,
				path,
				is_dir,
				size_bytes,
				modified_unix_secs,
			},
			core::DetailPane::Message { title, body } => Self::Message { title, body },
		}
	}
}

/// Node in the keyboard-driven context action menu.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ActionItem {
	/// Stable action identifier.
	pub id: String,
	/// Human-readable label.
	pub title: String,
	/// Optional display shortcut.
	pub shortcut: Option<String>,
	/// Whether the action is destructive.
	pub destructive: bool,
	/// Optional nested submenu items.
	pub children: Vec<ActionItem>,
}

impl From<core::ActionItem> for ActionItem {
	fn from(value: core::ActionItem) -> Self {
		Self {
			id: value.id,
			title: value.title,
			shortcut: value.shortcut,
			destructive: value.destructive,
			children: value.children.into_iter().map(Into::into).collect(),
		}
	}
}

/// Snapshot of the context action menu overlay.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ActionMenuView {
	/// Whether the menu is currently open.
	pub open: bool,
	/// Current filter query typed inside the menu.
	pub filter_query: String,
	/// Filtered actions visible in the menu.
	pub items: Vec<ActionItem>,
	/// Zero-based selected action index, if any.
	pub selected_index: Option<u32>,
}

impl From<core::ActionMenuView> for ActionMenuView {
	fn from(value: core::ActionMenuView) -> Self {
		Self {
			open: value.open,
			filter_query: value.filter_query,
			items: value.items.into_iter().map(Into::into).collect(),
			selected_index: value.selected_index,
		}
	}
}

/// Semantic action triggered when activating a [`FooterHint`] button.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FooterAction {
	/// Executes a specific action by its stable [`ActionItem::id`].
	TriggerAction {
		/// Stable action identifier.
		action_id: String,
	},
	/// Accepts path completion for the selected entry in file path-matching mode.
	CompletePath,
	/// Toggles the context action menu overlay.
	ToggleActionMenu,
}

impl From<core::FooterAction> for FooterAction {
	fn from(value: core::FooterAction) -> Self {
		match value {
			core::FooterAction::TriggerAction { action_id } => Self::TriggerAction { action_id },
			core::FooterAction::CompletePath => Self::CompletePath,
			core::FooterAction::ToggleActionMenu => Self::ToggleActionMenu,
		}
	}
}

/// Keycap + label pair shown in the status footer.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FooterHint {
	/// Semantic action dispatched when clicked.
	pub action: FooterAction,
	/// Keycap string.
	pub key: String,
	/// Short action description.
	pub label: String,
	/// Whether the button should render in its active/pressed state.
	pub active: bool,
}

impl From<core::FooterHint> for FooterHint {
	fn from(value: core::FooterHint) -> Self {
		Self {
			action: value.action.into(),
			key: value.key,
			label: value.label,
			active: value.active,
		}
	}
}

/// Complete declarative view snapshot consumed by native shells.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ViewState {
	/// Whether the floating launcher panel should be visible.
	pub visible: bool,
	/// Active launcher mode.
	pub mode: ModeId,
	/// Optional mode pill rendered beside the input.
	pub mode_pill: Option<String>,
	/// Current query text (with consumed prefix stripped).
	pub query: String,
	/// Input placeholder text.
	pub placeholder: String,
	/// Ranked result rows.
	pub results: Vec<ResultRow>,
	/// Zero-based selected row index, if any.
	pub selected_index: Option<u32>,
	/// Optional horizontal split detail pane.
	pub detail_pane: Option<DetailPane>,
	/// Context action menu overlay snapshot.
	pub action_menu: ActionMenuView,
	/// Footer keyboard hints.
	pub footer_hints: Vec<FooterHint>,
	/// Discrete window height tier.
	pub window_tier: WindowTier,
	/// Whether the schema-driven settings window should be open.
	pub settings_open: bool,
	/// Declarative settings form schema (present while `settings_open` is `true`).
	pub settings_schema: Option<SettingsSchema>,
	/// Optional transient status or validation error message.
	pub status_message: Option<String>,
}

impl From<core::ViewState> for ViewState {
	fn from(value: core::ViewState) -> Self {
		Self {
			visible: value.visible,
			mode: value.mode.into(),
			mode_pill: value.mode_pill,
			query: value.query,
			placeholder: value.placeholder,
			results: value.results.into_iter().map(Into::into).collect(),
			selected_index: value.selected_index,
			detail_pane: value.detail_pane.map(Into::into),
			action_menu: value.action_menu.into(),
			footer_hints: value.footer_hints.into_iter().map(Into::into).collect(),
			window_tier: value.window_tier.into(),
			settings_open: value.settings_open,
			settings_schema: value.settings_schema.map(Into::into),
			status_message: value.status_message,
		}
	}
}

/// Return value of [`crate::LauncherSession::step`].
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct StepOutput {
	/// Updated declarative view snapshot.
	pub view: ViewState,
	/// Side-effect commands for the native platform layer to execute.
	pub effects: Vec<Effect>,
}

/// Errors reported by platform operations exposed over UniFFI.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Error)]
pub enum PlatformError {
	/// OS Accessibility permission is required (for example, macOS window switching).
	AccessibilityRequired,
	/// Platform backend or OS call failed.
	Message {
		/// Human-readable diagnostic message.
		detail: String,
	},
}

impl std::fmt::Display for PlatformError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self {
			Self::AccessibilityRequired => {
				f.write_str("Accessibility permission is required to switch windows")
			}
			Self::Message { detail } => f.write_str(detail),
		}
	}
}

impl std::error::Error for PlatformError {}
