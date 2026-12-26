use std::path::{Path, PathBuf};
use std::{fs, io};

use ashley_match::FuzzyPinyin;
use serde::Deserialize;

const APP_DISPLAY_NAME: &str = "Ashley";
const APP_UNIX_NAME: &str = "ashley";
const CONFIG_FILE_NAME: &str = "config.toml";

/// Returns the shared Ashley per-user data directory (`config.toml`, `exchange_rates.json`, etc.).
pub(crate) fn default_data_dir() -> Option<PathBuf> {
	ashley_store::app_data_dir(APP_DISPLAY_NAME, APP_UNIX_NAME).ok()
}

/// Returns the default shared `config.toml` path.
pub(crate) fn default_config_path() -> Option<PathBuf> {
	default_data_dir().map(|dir| dir.join(CONFIG_FILE_NAME))
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub(crate) struct FuzzyPinyinSection {
	pub(crate) zh_z: bool,
	pub(crate) ch_c: bool,
	pub(crate) sh_s: bool,
	pub(crate) l_n: bool,
	pub(crate) f_h: bool,
	pub(crate) an_ang: bool,
	pub(crate) en_eng: bool,
	pub(crate) in_ing: bool,
}

impl From<FuzzyPinyinSection> for FuzzyPinyin {
	fn from(section: FuzzyPinyinSection) -> Self {
		Self {
			zh_z: section.zh_z,
			ch_c: section.ch_c,
			sh_s: section.sh_s,
			l_n: section.l_n,
			f_h: section.f_h,
			an_ang: section.an_ang,
			en_eng: section.en_eng,
			in_ing: section.in_ing,
		}
	}
}

/// Read-only subset of Ashley's `config.toml` relevant to the CLI.
///
/// Unknown desktop-specific keys (such as `hotkey`, `panel_width`, or `search_paths`)
/// are ignored automatically so the CLI stays forward-compatible with desktop releases.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub(crate) struct CliConfig {
	pub(crate) fuzzy_pinyin: FuzzyPinyinSection,
}

/// Loads `config.toml` from an explicit path, returning an error if missing or malformed.
pub(crate) fn load_from(path: &Path) -> Result<CliConfig, String> {
	let raw = fs::read_to_string(path)
		.map_err(|err| format!("failed to read config at {}: {err}", path.display()))?;
	parse_toml(&raw).map_err(|err| format!("failed to parse config at {}: {err}", path.display()))
}

/// Loads `config.toml` from the default data directory when present.
///
/// Returns `Ok(CliConfig::default())` when no config file exists yet, or `Err` with a
/// warning message if an existing file could not be read or parsed.
pub(crate) fn load_default_if_present() -> Result<CliConfig, String> {
	let Some(path) = default_config_path() else {
		return Ok(CliConfig::default());
	};
	let raw = match fs::read_to_string(&path) {
		Ok(raw) => raw,
		Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(CliConfig::default()),
		Err(err) => return Err(format!("failed to read {}: {err}", path.display())),
	};
	parse_toml(&raw).map_err(|err| format!("failed to parse {}: {err}", path.display()))
}

fn parse_toml(raw: &str) -> Result<CliConfig, String> {
	toml::from_str(raw).map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn parses_fuzzy_pinyin_and_ignores_desktop_fields() {
		let sample = r#"
hotkey = "Alt+Space"
panel_width = 720
density = "compact"
search_paths = ["~"]

[fuzzy_pinyin]
zh_z = true
an_ang = true
"#;

		let cfg = parse_toml(sample).unwrap();
		let fuzzy: FuzzyPinyin = cfg.fuzzy_pinyin.into();
		assert!(fuzzy.zh_z);
		assert!(fuzzy.an_ang);
		assert!(!fuzzy.ch_c);
		assert!(!fuzzy.sh_s);
		assert!(!fuzzy.l_n);
		assert!(!fuzzy.f_h);
		assert!(!fuzzy.en_eng);
		assert!(!fuzzy.in_ing);
	}

	#[test]
	fn defaults_when_fuzzy_pinyin_section_is_absent() {
		let cfg = parse_toml("hotkey = \"Alt+Space\"\n").unwrap();
		assert_eq!(FuzzyPinyin::from(cfg.fuzzy_pinyin), FuzzyPinyin::default());
	}
}
