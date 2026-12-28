//! Configuration model and schema-driven settings definitions.
//!
//! User preferences (hotkeys, density, spacing, typography, search paths,
//! and exclusions) live here alongside declarative form descriptors that
//! native shells render without duplicating settings logic.

use std::collections::HashSet;
use std::fmt;

use ashley_match::FuzzyPinyin;
use serde::{Deserialize, Serialize};

/// Default fixed launcher panel width in points.
pub const DEFAULT_PANEL_WIDTH: u32 = 720;
/// Minimum allowed launcher panel width in points.
pub const MIN_PANEL_WIDTH: u32 = 500;
/// Maximum allowed launcher panel width in points.
pub const MAX_PANEL_WIDTH: u32 = 1200;

/// Visual density preset for launcher result rows and spacing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UiDensity {
	/// Tight vertical spacing fitting more rows on screen.
	Compact,
	/// Balanced default spacing.
	#[default]
	Comfortable,
	/// Generous padding for larger displays.
	Spacious,
}

impl UiDensity {
	fn as_key(self) -> &'static str {
		match self {
			Self::Compact => "compact",
			Self::Comfortable => "comfortable",
			Self::Spacious => "spacious",
		}
	}

	fn from_key(key: &str) -> Option<Self> {
		match key {
			"compact" => Some(Self::Compact),
			"comfortable" => Some(Self::Comfortable),
			"spacious" => Some(Self::Spacious),
			_ => None,
		}
	}
}

/// Serializable-friendly mirror of [`FuzzyPinyin`] stored inside [`Config`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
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

impl From<FuzzyPinyinConfig> for FuzzyPinyin {
	fn from(cfg: FuzzyPinyinConfig) -> Self {
		Self {
			zh_z: cfg.zh_z,
			ch_c: cfg.ch_c,
			sh_s: cfg.sh_s,
			l_n: cfg.l_n,
			f_h: cfg.f_h,
			an_ang: cfg.an_ang,
			en_eng: cfg.en_eng,
			in_ing: cfg.in_ing,
		}
	}
}

/// Selectable OS keyboard layout or input method reported by the platform layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputSource {
	/// Stable OS-specific identifier (for example, macOS `kTISPropertyInputSourceID`).
	pub id: String,
	/// Human-readable localized name displayed in settings.
	pub name: String,
}

/// Complete user configuration owned by `ashley-core`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
	/// Global hotkey chord used to toggle the launcher panel.
	pub hotkey: String,
	/// Whether to take over the OS window switcher shortcut (for example, `Cmd+Tab` on macOS).
	pub replace_system_window_switcher: bool,
	/// Optional OS input source ID selected automatically when the launcher panel opens.
	pub panel_input_source: Option<String>,
	/// Whether to show Ashley's status bar / menu bar icon.
	pub show_status_bar_icon: bool,
	/// Whether open windows appear when the default search field is empty.
	pub show_windows_on_empty_query: bool,
	/// Whether recently used apps and commands appear when the default search field is empty.
	pub show_recent_on_empty_query: bool,
	/// Maximum number of result rows emitted per query.
	pub max_results: u32,
	/// Fixed launcher panel width in points.
	pub panel_width: u32,
	/// Row density preset.
	pub density: UiDensity,
	/// Base font size in points.
	pub font_size: u32,
	/// Vertical row padding in points.
	pub row_padding: u32,
	/// Prefix keyword (without whitespace) followed by Space to enter window switcher mode.
	pub window_mode_prefix: String,
	/// Prefix keyword (without whitespace) followed by Space to enter file search mode.
	pub file_mode_prefix: String,
	/// Prefix keyword (without whitespace) followed by Space to enter dictionary mode.
	pub dictionary_mode_prefix: String,
	/// Prefix keyword (without whitespace) followed by Space to enter disk ejection mode.
	pub eject_mode_prefix: String,
	/// Optional fuzzy-sound pinyin rules.
	pub fuzzy_pinyin: FuzzyPinyinConfig,
	/// Root directories scanned for files in file-search mode.
	pub search_paths: Vec<String>,
	/// Directory or path patterns excluded from file indexing/search.
	pub excluded_paths: Vec<String>,
}

impl Default for Config {
	fn default() -> Self {
		Self {
			hotkey: "Alt+Space".into(),
			replace_system_window_switcher: false,
			panel_input_source: None,
			show_status_bar_icon: true,
			show_windows_on_empty_query: true,
			show_recent_on_empty_query: true,
			max_results: 20,
			panel_width: DEFAULT_PANEL_WIDTH,
			density: UiDensity::Comfortable,
			font_size: 15,
			row_padding: 8,
			window_mode_prefix: "w".into(),
			file_mode_prefix: "f".into(),
			dictionary_mode_prefix: "d".into(),
			eject_mode_prefix: "e".into(),
			fuzzy_pinyin: FuzzyPinyinConfig::default(),
			search_paths: vec!["~".into()],
			excluded_paths: vec![
				".git".into(),
				"node_modules".into(),
				"target".into(),
				"Library".into(),
			],
		}
	}
}

/// Option shown in a [`SettingKind::Select`] dropdown or segmented control.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingOption {
	/// Machine value submitted in [`SettingValue::Text`].
	pub value: String,
	/// Human-readable display label.
	pub label: String,
}

/// Widget kind and constraints for a declarative setting field.
#[derive(Debug, Clone, PartialEq, Eq)]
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
	/// Single choice from a fixed set of options.
	Select {
		/// Available choices.
		options: Vec<SettingOption>,
	},
	/// Free-form text input.
	Text,
	/// Global keyboard shortcut recorder.
	Hotkey,
	/// Ordered list of path strings.
	StringList,
}

/// Typed value carried in schema snapshots and setting update events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingValue {
	/// Boolean value for [`SettingKind::Toggle`].
	Bool(bool),
	/// Integer value for [`SettingKind::Slider`].
	Int(i32),
	/// String value for [`SettingKind::Text`], [`SettingKind::Hotkey`], or [`SettingKind::Select`].
	Text(String),
	/// String list value for [`SettingKind::StringList`].
	StringList(Vec<String>),
}

/// Declarative descriptor for a single configurable field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingField {
	/// Stable dot-separated identifier (for example, `"appearance.font_size"`).
	pub key: String,
	/// Human-readable field label.
	pub label: String,
	/// Short helper copy shown below or beside the control.
	pub description: String,
	/// Control widget kind and validation constraints.
	pub kind: SettingKind,
	/// Current value of this setting.
	pub value: SettingValue,
}

/// Sub-section rendered inside a [`SettingGroup`] form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingSection {
	/// Stable section identifier within its group.
	pub id: String,
	/// Optional heading rendered above this form section (empty omits the header).
	pub title: String,
	/// Optional subtitle rendered below the section heading.
	pub description: Option<String>,
	/// Ordered fields belonging to this section.
	pub fields: Vec<SettingField>,
}

/// Logical page grouping related [`SettingSection`] blocks in the settings sidebar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingGroup {
	/// Stable group identifier.
	pub id: String,
	/// Sidebar label rendered by the native settings window.
	pub title: String,
	/// Ordered form sections belonging to this group.
	pub sections: Vec<SettingSection>,
}

/// Complete declarative settings form emitted by `ashley-core`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsSchema {
	/// Ordered settings groups.
	pub groups: Vec<SettingGroup>,
}

/// Validation failure returned by [`Config::apply_setting`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
	/// The requested setting key does not exist.
	UnknownKey(String),
	/// The provided [`SettingValue`] variant does not match the field's [`SettingKind`].
	TypeMismatch {
		/// Setting key that was targeted.
		key: String,
	},
	/// The provided value violated field constraints.
	InvalidValue {
		/// Setting key that was targeted.
		key: String,
		/// Human-readable reason the value was rejected.
		reason: String,
	},
}

impl fmt::Display for ConfigError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::UnknownKey(key) => write!(f, "unknown setting key: {key}"),
			Self::TypeMismatch { key } => write!(f, "type mismatch for setting: {key}"),
			Self::InvalidValue { key, reason } => write!(f, "invalid value for {key}: {reason}"),
		}
	}
}

impl std::error::Error for ConfigError {}

impl Config {
	/// Builds the declarative [`SettingsSchema`] populated with current values.
	pub fn schema(&self) -> SettingsSchema {
		self.schema_with_input_sources(&[])
	}

	/// Builds the declarative [`SettingsSchema`] populated with current values
	/// and the currently available OS keyboard input sources.
	pub fn schema_with_input_sources(&self, input_sources: &[InputSource]) -> SettingsSchema {
		let mut input_source_options = vec![SettingOption {
			value: String::new(),
			label: "Keep Current".into(),
		}];
		let mut seen_ids = HashSet::new();
		for source in input_sources {
			if source.id.is_empty() || !seen_ids.insert(source.id.as_str()) {
				continue;
			}
			input_source_options.push(SettingOption {
				value: source.id.clone(),
				label: if source.name.is_empty() {
					source.id.clone()
				} else {
					source.name.clone()
				},
			});
		}
		if let Some(configured) = &self.panel_input_source
			&& !configured.is_empty()
			&& !seen_ids.contains(configured.as_str())
		{
			input_source_options.push(SettingOption {
				value: configured.clone(),
				label: format!("{configured} (Unavailable)"),
			});
		}

		SettingsSchema {
			groups: vec![
				SettingGroup {
					id: "general".into(),
					title: "General".into(),
					sections: vec![
						SettingSection {
							id: "general".into(),
							title: String::new(),
							description: None,
							fields: vec![
								SettingField {
									key: "general.hotkey".into(),
									label: "Global Hotkey".into(),
									description: "Shortcut to summon or dismiss Ashley.".into(),
									kind: SettingKind::Hotkey,
									value: SettingValue::Text(self.hotkey.clone()),
								},
								toggle_field(
									"general.show_status_bar_icon",
									"Show Menu Bar Icon",
									"Display Ashley's icon in the menu bar.",
									self.show_status_bar_icon,
								),
								toggle_field(
									"general.replace_system_window_switcher",
									"Replace ⌘Tab Switcher",
									"Use Ashley's window switcher instead of the system app switcher (requires Accessibility).",
									self.replace_system_window_switcher,
								),
								SettingField {
									key: "general.panel_input_source".into(),
									label: "Input Source on Open".into(),
									description:
										"Switch to this input method when the panel opens, and restore on close.".into(),
									kind: SettingKind::Select {
										options: input_source_options,
									},
									value: SettingValue::Text(self.panel_input_source.clone().unwrap_or_default()),
								},
								SettingField {
									key: "general.max_results".into(),
									label: "Maximum Results".into(),
									description: "Maximum rows shown in the launcher list.".into(),
									kind: SettingKind::Slider {
										min: 5,
										max: 50,
										step: 1,
									},
									value: SettingValue::Int(self.max_results as i32),
								},
							],
						},
						SettingSection {
							id: "mode_prefixes".into(),
							title: "Mode Prefixes".into(),
							description: Some("Type the prefix followed by a space to enter the mode.".into()),
							fields: vec![
								SettingField {
									key: "general.window_mode_prefix".into(),
									label: "Window Switcher".into(),
									description: String::new(),
									kind: SettingKind::Text,
									value: SettingValue::Text(self.window_mode_prefix.clone()),
								},
								SettingField {
									key: "general.file_mode_prefix".into(),
									label: "File Search".into(),
									description: String::new(),
									kind: SettingKind::Text,
									value: SettingValue::Text(self.file_mode_prefix.clone()),
								},
								SettingField {
									key: "general.dictionary_mode_prefix".into(),
									label: "Dictionary".into(),
									description: String::new(),
									kind: SettingKind::Text,
									value: SettingValue::Text(self.dictionary_mode_prefix.clone()),
								},
								SettingField {
									key: "general.eject_mode_prefix".into(),
									label: "Eject Disks".into(),
									description: String::new(),
									kind: SettingKind::Text,
									value: SettingValue::Text(self.eject_mode_prefix.clone()),
								},
							],
						},
						SettingSection {
							id: "empty_query".into(),
							title: "Empty Query".into(),
							description: None,
							fields: vec![
								toggle_field(
									"general.show_windows_on_empty_query",
									"Show Open Windows",
									"",
									self.show_windows_on_empty_query,
								),
								toggle_field(
									"general.show_recent_on_empty_query",
									"Show Recent Items",
									"Recently used apps and commands.",
									self.show_recent_on_empty_query,
								),
							],
						},
					],
				},
				SettingGroup {
					id: "appearance".into(),
					title: "Appearance".into(),
					sections: vec![SettingSection {
						id: "appearance".into(),
						title: String::new(),
						description: None,
						fields: vec![
							SettingField {
								key: "appearance.panel_width".into(),
								label: "Panel Width".into(),
								description: "Fixed launcher panel width in points.".into(),
								kind: SettingKind::Slider {
									min: MIN_PANEL_WIDTH as i32,
									max: MAX_PANEL_WIDTH as i32,
									step: 20,
								},
								value: SettingValue::Int(self.panel_width as i32),
							},
							SettingField {
								key: "appearance.density".into(),
								label: "Density".into(),
								description: "Overall row density preset.".into(),
								kind: SettingKind::Select {
									options: vec![
										SettingOption {
											value: "compact".into(),
											label: "Compact".into(),
										},
										SettingOption {
											value: "comfortable".into(),
											label: "Comfortable".into(),
										},
										SettingOption {
											value: "spacious".into(),
											label: "Spacious".into(),
										},
									],
								},
								value: SettingValue::Text(self.density.as_key().into()),
							},
							SettingField {
								key: "appearance.font_size".into(),
								label: "Font Size".into(),
								description: "Base typography size in points.".into(),
								kind: SettingKind::Slider {
									min: 11,
									max: 22,
									step: 1,
								},
								value: SettingValue::Int(self.font_size as i32),
							},
							SettingField {
								key: "appearance.row_padding".into(),
								label: "Row Padding".into(),
								description: "Vertical padding inside each result row.".into(),
								kind: SettingKind::Slider {
									min: 4,
									max: 16,
									step: 1,
								},
								value: SettingValue::Int(self.row_padding as i32),
							},
						],
					}],
				},
				SettingGroup {
					id: "matching".into(),
					title: "Matching".into(),
					sections: vec![SettingSection {
						id: "fuzzy_pinyin".into(),
						title: "Fuzzy Pinyin".into(),
						description: None,
						fields: vec![
							toggle_field("matching.fuzzy.zh_z", "zh / z", "", self.fuzzy_pinyin.zh_z),
							toggle_field("matching.fuzzy.ch_c", "ch / c", "", self.fuzzy_pinyin.ch_c),
							toggle_field("matching.fuzzy.sh_s", "sh / s", "", self.fuzzy_pinyin.sh_s),
							toggle_field("matching.fuzzy.l_n", "l / n", "", self.fuzzy_pinyin.l_n),
							toggle_field("matching.fuzzy.f_h", "f / h", "", self.fuzzy_pinyin.f_h),
							toggle_field(
								"matching.fuzzy.an_ang",
								"an / ang",
								"",
								self.fuzzy_pinyin.an_ang,
							),
							toggle_field(
								"matching.fuzzy.en_eng",
								"en / eng",
								"",
								self.fuzzy_pinyin.en_eng,
							),
							toggle_field(
								"matching.fuzzy.in_ing",
								"in / ing",
								"",
								self.fuzzy_pinyin.in_ing,
							),
						],
					}],
				},
				SettingGroup {
					id: "files".into(),
					title: "File Search".into(),
					sections: vec![
						SettingSection {
							id: "search_paths".into(),
							title: "Search Paths".into(),
							description: Some("Directories searched when file mode is active.".into()),
							fields: vec![SettingField {
								key: "files.search_paths".into(),
								label: "Search Paths".into(),
								description: String::new(),
								kind: SettingKind::StringList,
								value: SettingValue::StringList(self.search_paths.clone()),
							}],
						},
						SettingSection {
							id: "excluded_paths".into(),
							title: "Excluded Paths".into(),
							description: Some("Folder names or paths skipped during file search.".into()),
							fields: vec![SettingField {
								key: "files.excluded_paths".into(),
								label: "Excluded Paths".into(),
								description: String::new(),
								kind: SettingKind::StringList,
								value: SettingValue::StringList(self.excluded_paths.clone()),
							}],
						},
					],
				},
				SettingGroup {
					id: "about".into(),
					title: "About".into(),
					sections: Vec::new(),
				},
			],
		}
	}

	/// Validates and applies a single setting update emitted from the native settings UI.
	pub fn apply_setting(&mut self, key: &str, value: SettingValue) -> Result<(), ConfigError> {
		match (key, value) {
			("general.hotkey", SettingValue::Text(v)) => {
				if v.trim().is_empty() {
					return Err(ConfigError::InvalidValue {
						key: key.into(),
						reason: "hotkey cannot be empty".into(),
					});
				}
				self.hotkey = v;
			}
			("general.replace_system_window_switcher", SettingValue::Bool(v)) => {
				self.replace_system_window_switcher = v;
			}
			("general.panel_input_source", SettingValue::Text(v)) => {
				let trimmed = v.trim();
				self.panel_input_source = (!trimmed.is_empty()).then(|| trimmed.to_owned());
			}
			("general.show_status_bar_icon", SettingValue::Bool(v)) => {
				self.show_status_bar_icon = v;
			}
			("general.show_windows_on_empty_query", SettingValue::Bool(v)) => {
				self.show_windows_on_empty_query = v;
			}
			("general.show_recent_on_empty_query", SettingValue::Bool(v)) => {
				self.show_recent_on_empty_query = v;
			}
			("general.max_results", SettingValue::Int(v)) => {
				if !(5..=50).contains(&v) {
					return Err(ConfigError::InvalidValue {
						key: key.into(),
						reason: "must be between 5 and 50".into(),
					});
				}
				self.max_results = v as u32;
			}
			("general.window_mode_prefix", SettingValue::Text(v)) => {
				validate_mode_prefix(
					key,
					&v,
					&[
						(&self.file_mode_prefix, "file prefix"),
						(&self.dictionary_mode_prefix, "dictionary prefix"),
						(&self.eject_mode_prefix, "eject prefix"),
					],
				)?;
				self.window_mode_prefix = v;
			}
			("general.file_mode_prefix", SettingValue::Text(v)) => {
				validate_mode_prefix(
					key,
					&v,
					&[
						(&self.window_mode_prefix, "window prefix"),
						(&self.dictionary_mode_prefix, "dictionary prefix"),
						(&self.eject_mode_prefix, "eject prefix"),
					],
				)?;
				self.file_mode_prefix = v;
			}
			("general.dictionary_mode_prefix", SettingValue::Text(v)) => {
				validate_mode_prefix(
					key,
					&v,
					&[
						(&self.window_mode_prefix, "window prefix"),
						(&self.file_mode_prefix, "file prefix"),
						(&self.eject_mode_prefix, "eject prefix"),
					],
				)?;
				self.dictionary_mode_prefix = v;
			}
			("general.eject_mode_prefix", SettingValue::Text(v)) => {
				validate_mode_prefix(
					key,
					&v,
					&[
						(&self.window_mode_prefix, "window prefix"),
						(&self.file_mode_prefix, "file prefix"),
						(&self.dictionary_mode_prefix, "dictionary prefix"),
					],
				)?;
				self.eject_mode_prefix = v;
			}
			("appearance.panel_width", SettingValue::Int(v)) => {
				if !(MIN_PANEL_WIDTH as i32..=MAX_PANEL_WIDTH as i32).contains(&v) {
					return Err(ConfigError::InvalidValue {
						key: key.into(),
						reason: format!("must be between {MIN_PANEL_WIDTH} and {MAX_PANEL_WIDTH}"),
					});
				}
				self.panel_width = v as u32;
			}
			("appearance.density", SettingValue::Text(v)) => {
				let Some(density) = UiDensity::from_key(&v) else {
					return Err(ConfigError::InvalidValue {
						key: key.into(),
						reason: "expected compact, comfortable, or spacious".into(),
					});
				};
				self.density = density;
			}
			("appearance.font_size", SettingValue::Int(v)) => {
				if !(11..=22).contains(&v) {
					return Err(ConfigError::InvalidValue {
						key: key.into(),
						reason: "must be between 11 and 22".into(),
					});
				}
				self.font_size = v as u32;
			}
			("appearance.row_padding", SettingValue::Int(v)) => {
				if !(4..=16).contains(&v) {
					return Err(ConfigError::InvalidValue {
						key: key.into(),
						reason: "must be between 4 and 16".into(),
					});
				}
				self.row_padding = v as u32;
			}
			("matching.fuzzy.zh_z", SettingValue::Bool(v)) => self.fuzzy_pinyin.zh_z = v,
			("matching.fuzzy.ch_c", SettingValue::Bool(v)) => self.fuzzy_pinyin.ch_c = v,
			("matching.fuzzy.sh_s", SettingValue::Bool(v)) => self.fuzzy_pinyin.sh_s = v,
			("matching.fuzzy.l_n", SettingValue::Bool(v)) => self.fuzzy_pinyin.l_n = v,
			("matching.fuzzy.f_h", SettingValue::Bool(v)) => self.fuzzy_pinyin.f_h = v,
			("matching.fuzzy.an_ang", SettingValue::Bool(v)) => self.fuzzy_pinyin.an_ang = v,
			("matching.fuzzy.en_eng", SettingValue::Bool(v)) => self.fuzzy_pinyin.en_eng = v,
			("matching.fuzzy.in_ing", SettingValue::Bool(v)) => self.fuzzy_pinyin.in_ing = v,
			("files.search_paths", SettingValue::StringList(v)) => self.search_paths = v,
			("files.excluded_paths", SettingValue::StringList(v)) => self.excluded_paths = v,
			(
				"general.hotkey"
				| "general.replace_system_window_switcher"
				| "general.panel_input_source"
				| "general.show_status_bar_icon"
				| "general.show_windows_on_empty_query"
				| "general.show_recent_on_empty_query"
				| "general.max_results"
				| "general.window_mode_prefix"
				| "general.file_mode_prefix"
				| "general.dictionary_mode_prefix"
				| "general.eject_mode_prefix"
				| "appearance.panel_width"
				| "appearance.density"
				| "appearance.font_size"
				| "appearance.row_padding"
				| "matching.fuzzy.zh_z"
				| "matching.fuzzy.ch_c"
				| "matching.fuzzy.sh_s"
				| "matching.fuzzy.l_n"
				| "matching.fuzzy.f_h"
				| "matching.fuzzy.an_ang"
				| "matching.fuzzy.en_eng"
				| "matching.fuzzy.in_ing"
				| "files.search_paths"
				| "files.excluded_paths",
				_,
			) => {
				return Err(ConfigError::TypeMismatch { key: key.into() });
			}
			_ => return Err(ConfigError::UnknownKey(key.into())),
		}
		Ok(())
	}

	/// Normalizes loaded configuration values, clamping out-of-range dimensions
	/// and migrating legacy trailing-space mode prefixes (such as `"w "`, `"f "`,
	/// and `"d "`) to bare keywords.
	pub fn normalize(&mut self) {
		self.panel_width = self.panel_width.clamp(MIN_PANEL_WIDTH, MAX_PANEL_WIDTH);
		self.window_mode_prefix = normalize_mode_prefix(&self.window_mode_prefix, "w");
		self.file_mode_prefix = normalize_mode_prefix(&self.file_mode_prefix, "f");
		self.dictionary_mode_prefix = normalize_mode_prefix(&self.dictionary_mode_prefix, "d");
		self.eject_mode_prefix = normalize_mode_prefix(&self.eject_mode_prefix, "e");
		let prefixes = [
			self.window_mode_prefix.as_str(),
			self.file_mode_prefix.as_str(),
			self.dictionary_mode_prefix.as_str(),
			self.eject_mode_prefix.as_str(),
		];
		let unique: HashSet<&str> = prefixes.into_iter().collect();
		if unique.len() != prefixes.len() {
			self.window_mode_prefix = "w".into();
			self.file_mode_prefix = "f".into();
			self.dictionary_mode_prefix = "d".into();
			self.eject_mode_prefix = "e".into();
		}
	}
}

fn normalize_mode_prefix(raw: &str, fallback: &str) -> String {
	let trimmed = raw.trim();
	if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
		fallback.to_owned()
	} else {
		trimmed.to_owned()
	}
}

fn validate_mode_prefix(
	key: &str,
	value: &str,
	others: &[(&str, &str)],
) -> Result<(), ConfigError> {
	if value.is_empty() {
		return Err(ConfigError::InvalidValue {
			key: key.into(),
			reason: "prefix cannot be empty".into(),
		});
	}
	if value.chars().any(char::is_whitespace) {
		return Err(ConfigError::InvalidValue {
			key: key.into(),
			reason: "prefix cannot contain whitespace".into(),
		});
	}
	for &(other, other_label) in others {
		if value == other {
			return Err(ConfigError::InvalidValue {
				key: key.into(),
				reason: format!("prefix must be distinct from {other_label}"),
			});
		}
	}
	Ok(())
}

fn toggle_field(key: &str, label: &str, description: &str, value: bool) -> SettingField {
	SettingField {
		key: key.into(),
		label: label.into(),
		description: description.into(),
		kind: SettingKind::Toggle,
		value: SettingValue::Bool(value),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn schema_round_trips_and_validates_bounds() {
		let mut config = Config::default();
		config
			.apply_setting("appearance.font_size", SettingValue::Int(18))
			.unwrap();
		assert_eq!(config.font_size, 18);

		let err = config
			.apply_setting("appearance.font_size", SettingValue::Int(40))
			.unwrap_err();
		assert!(matches!(err, ConfigError::InvalidValue { .. }));

		let err = config
			.apply_setting("general.file_mode_prefix", SettingValue::Text("d".into()))
			.unwrap_err();
		assert!(matches!(err, ConfigError::InvalidValue { .. }));

		let err = config
			.apply_setting("general.file_mode_prefix", SettingValue::Text("w".into()))
			.unwrap_err();
		assert!(matches!(err, ConfigError::InvalidValue { .. }));

		let err = config
			.apply_setting("general.window_mode_prefix", SettingValue::Text("f".into()))
			.unwrap_err();
		assert!(matches!(err, ConfigError::InvalidValue { .. }));

		let err = config
			.apply_setting("general.eject_mode_prefix", SettingValue::Text("w".into()))
			.unwrap_err();
		assert!(matches!(err, ConfigError::InvalidValue { .. }));

		config
			.apply_setting(
				"general.eject_mode_prefix",
				SettingValue::Text("eject".into()),
			)
			.unwrap();
		assert_eq!(config.eject_mode_prefix, "eject");

		for invalid in ["", " ", "f ", " f", "f s", "f\ts"] {
			let err = config
				.apply_setting(
					"general.file_mode_prefix",
					SettingValue::Text(invalid.into()),
				)
				.unwrap_err();
			assert!(
				matches!(err, ConfigError::InvalidValue { .. }),
				"expected {invalid:?} to fail"
			);
		}

		config
			.apply_setting(
				"general.window_mode_prefix",
				SettingValue::Text("win".into()),
			)
			.unwrap();
		assert_eq!(config.window_mode_prefix, "win");

		config
			.apply_setting("general.file_mode_prefix", SettingValue::Text("?".into()))
			.unwrap();
		assert_eq!(config.file_mode_prefix, "?");

		let schema = config.schema();
		let general = schema.groups.iter().find(|g| g.id == "general").unwrap();
		assert_eq!(
			general
				.sections
				.iter()
				.map(|s| s.id.as_str())
				.collect::<Vec<_>>(),
			vec!["general", "mode_prefixes", "empty_query"]
		);
		assert_eq!(
			general.sections[1]
				.fields
				.iter()
				.map(|f| f.key.as_str())
				.collect::<Vec<_>>(),
			vec![
				"general.window_mode_prefix",
				"general.file_mode_prefix",
				"general.dictionary_mode_prefix",
				"general.eject_mode_prefix",
			]
		);
		let font_field = schema
			.groups
			.iter()
			.flat_map(|g| &g.sections)
			.flat_map(|s| &s.fields)
			.find(|f| f.key == "appearance.font_size")
			.unwrap();
		assert_eq!(font_field.value, SettingValue::Int(18));
	}

	#[test]
	fn panel_input_source_schema_includes_keep_current_and_unavailable_fallback() {
		let mut config = Config::default();
		config
			.apply_setting(
				"general.panel_input_source",
				SettingValue::Text("com.example.missing".into()),
			)
			.unwrap();
		assert_eq!(
			config.panel_input_source.as_deref(),
			Some("com.example.missing")
		);

		let schema = config.schema_with_input_sources(&[
			InputSource {
				id: "com.apple.keylayout.ABC".into(),
				name: "ABC".into(),
			},
			InputSource {
				id: "com.apple.keylayout.ABC".into(),
				name: "Duplicate".into(),
			},
		]);
		let field = schema
			.groups
			.iter()
			.flat_map(|g| &g.sections)
			.flat_map(|s| &s.fields)
			.find(|f| f.key == "general.panel_input_source")
			.unwrap();
		assert_eq!(
			field.kind,
			SettingKind::Select {
				options: vec![
					SettingOption {
						value: String::new(),
						label: "Keep Current".into(),
					},
					SettingOption {
						value: "com.apple.keylayout.ABC".into(),
						label: "ABC".into(),
					},
					SettingOption {
						value: "com.example.missing".into(),
						label: "com.example.missing (Unavailable)".into(),
					},
				],
			}
		);

		config
			.apply_setting(
				"general.panel_input_source",
				SettingValue::Text("  ".into()),
			)
			.unwrap();
		assert_eq!(config.panel_input_source, None);

		let err = config
			.apply_setting("general.panel_input_source", SettingValue::Bool(true))
			.unwrap_err();
		assert!(matches!(err, ConfigError::TypeMismatch { .. }));
	}

	#[test]
	fn empty_query_visibility_settings_round_trip_and_validate_types() {
		let mut config = Config::default();
		assert!(config.show_windows_on_empty_query);
		assert!(config.show_recent_on_empty_query);

		config
			.apply_setting(
				"general.show_windows_on_empty_query",
				SettingValue::Bool(false),
			)
			.unwrap();
		config
			.apply_setting(
				"general.show_recent_on_empty_query",
				SettingValue::Bool(false),
			)
			.unwrap();
		assert!(!config.show_windows_on_empty_query);
		assert!(!config.show_recent_on_empty_query);

		let schema = config.schema();
		let general = schema.groups.iter().find(|g| g.id == "general").unwrap();
		let empty_query_section = general
			.sections
			.iter()
			.find(|s| s.id == "empty_query")
			.unwrap();
		assert_eq!(
			empty_query_section
				.fields
				.iter()
				.map(|f| f.key.as_str())
				.collect::<Vec<_>>(),
			vec![
				"general.show_windows_on_empty_query",
				"general.show_recent_on_empty_query",
			]
		);

		let windows_field = &empty_query_section.fields[0];
		assert_eq!(windows_field.kind, SettingKind::Toggle);
		assert_eq!(windows_field.value, SettingValue::Bool(false));

		let recent_field = &empty_query_section.fields[1];
		assert_eq!(recent_field.kind, SettingKind::Toggle);
		assert_eq!(recent_field.value, SettingValue::Bool(false));

		let err = config
			.apply_setting("general.show_windows_on_empty_query", SettingValue::Int(0))
			.unwrap_err();
		assert!(matches!(err, ConfigError::TypeMismatch { .. }));

		let err = config
			.apply_setting(
				"general.show_recent_on_empty_query",
				SettingValue::Text("no".into()),
			)
			.unwrap_err();
		assert!(matches!(err, ConfigError::TypeMismatch { .. }));
	}

	#[test]
	fn panel_width_round_trips_validates_and_normalizes() {
		let mut config = Config::default();
		assert_eq!(config.panel_width, DEFAULT_PANEL_WIDTH);

		config
			.apply_setting("appearance.panel_width", SettingValue::Int(760))
			.unwrap();
		assert_eq!(config.panel_width, 760);

		let schema = config.schema();
		let width_field = schema
			.groups
			.iter()
			.flat_map(|g| &g.sections)
			.flat_map(|s| &s.fields)
			.find(|f| f.key == "appearance.panel_width")
			.unwrap();
		assert_eq!(
			width_field.kind,
			SettingKind::Slider {
				min: MIN_PANEL_WIDTH as i32,
				max: MAX_PANEL_WIDTH as i32,
				step: 20,
			}
		);
		assert_eq!(width_field.value, SettingValue::Int(760));

		for out_of_range in [MIN_PANEL_WIDTH as i32 - 1, MAX_PANEL_WIDTH as i32 + 1] {
			let err = config
				.apply_setting("appearance.panel_width", SettingValue::Int(out_of_range))
				.unwrap_err();
			assert!(matches!(err, ConfigError::InvalidValue { .. }));
		}

		let err = config
			.apply_setting("appearance.panel_width", SettingValue::Text("760".into()))
			.unwrap_err();
		assert!(matches!(err, ConfigError::TypeMismatch { .. }));

		config.panel_width = 100;
		config.normalize();
		assert_eq!(config.panel_width, MIN_PANEL_WIDTH);

		config.panel_width = 9999;
		config.normalize();
		assert_eq!(config.panel_width, MAX_PANEL_WIDTH);
	}

	#[test]
	fn file_search_schema_uses_separate_sections_for_each_list() {
		let schema = Config::default().schema();
		let files = schema.groups.iter().find(|g| g.id == "files").unwrap();
		assert_eq!(
			files
				.sections
				.iter()
				.map(|s| s.id.as_str())
				.collect::<Vec<_>>(),
			vec!["search_paths", "excluded_paths"]
		);
		assert_eq!(files.sections[0].title, "Search Paths");
		assert_eq!(files.sections[0].fields.len(), 1);
		assert_eq!(files.sections[0].fields[0].key, "files.search_paths");
		assert_eq!(files.sections[1].title, "Excluded Paths");
		assert_eq!(files.sections[1].fields.len(), 1);
		assert_eq!(files.sections[1].fields[0].key, "files.excluded_paths");
	}

	#[test]
	fn schema_includes_about_group_last() {
		let schema = Config::default().schema();
		let last = schema.groups.last().unwrap();
		assert_eq!(last.id, "about");
		assert_eq!(last.title, "About");
		assert!(last.sections.is_empty());
	}

	#[test]
	fn replace_system_window_switcher_defaults_false_and_validates() {
		let mut config = Config::default();
		assert!(!config.replace_system_window_switcher);

		config
			.apply_setting(
				"general.replace_system_window_switcher",
				SettingValue::Bool(true),
			)
			.unwrap();
		assert!(config.replace_system_window_switcher);

		let schema = config.schema();
		let field = schema
			.groups
			.iter()
			.flat_map(|g| &g.sections)
			.flat_map(|s| &s.fields)
			.find(|f| f.key == "general.replace_system_window_switcher")
			.unwrap();
		assert_eq!(field.kind, SettingKind::Toggle);
		assert_eq!(field.value, SettingValue::Bool(true));

		let err = config
			.apply_setting(
				"general.replace_system_window_switcher",
				SettingValue::Int(1),
			)
			.unwrap_err();
		assert!(matches!(err, ConfigError::TypeMismatch { .. }));
	}

	#[test]
	fn show_status_bar_icon_defaults_true_and_validates() {
		let mut config = Config::default();
		assert!(config.show_status_bar_icon);

		config
			.apply_setting("general.show_status_bar_icon", SettingValue::Bool(false))
			.unwrap();
		assert!(!config.show_status_bar_icon);

		let schema = config.schema();
		let field = schema
			.groups
			.iter()
			.flat_map(|g| &g.sections)
			.flat_map(|s| &s.fields)
			.find(|f| f.key == "general.show_status_bar_icon")
			.unwrap();
		assert_eq!(field.kind, SettingKind::Toggle);
		assert_eq!(field.value, SettingValue::Bool(false));

		let err = config
			.apply_setting("general.show_status_bar_icon", SettingValue::Int(0))
			.unwrap_err();
		assert!(matches!(err, ConfigError::TypeMismatch { .. }));
	}
}
