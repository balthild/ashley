use std::path::{Path, PathBuf};

use ashley_core::Config;
use ashley_platform::storage;

const CONFIG_FILE_NAME: &str = "config.toml";

/// Returns the shared Ashley per-user data directory (`config.toml`, `exchange_rates.json`, etc.).
pub(crate) fn default_data_dir() -> Option<PathBuf> {
	storage::default_data_dir().ok()
}

/// Returns the default shared `config.toml` path.
pub(crate) fn default_config_path() -> Option<PathBuf> {
	default_data_dir().map(|dir| dir.join(CONFIG_FILE_NAME))
}

/// Loads `config.toml` from an explicit path, returning an error if missing or malformed.
pub(crate) fn load_from(path: &Path) -> Result<Config, String> {
	if !path.exists() {
		return Err(format!("config file not found at {}", path.display()));
	}
	storage::load_config_from(path)
		.map_err(|err| format!("failed to load config at {}: {err}", path.display()))
}

/// Loads `config.toml` from the default data directory when present.
///
/// Returns `Ok(Config::default())` when no config file exists yet, or `Err` with a
/// warning message if an existing file could not be read or parsed.
pub(crate) fn load_default_if_present() -> Result<Config, String> {
	let Some(path) = default_config_path() else {
		return Ok(Config::default());
	};
	if !path.exists() {
		return Ok(Config::default());
	}
	storage::load_config_from(&path)
		.map_err(|err| format!("failed to load {}: {err}", path.display()))
}

#[cfg(test)]
mod tests {
	use std::fs;

	use ashley_match::FuzzyPinyin;

	use super::*;

	#[test]
	fn loads_shared_config_toml_and_fuzzy_pinyin() {
		let dir = std::env::temp_dir().join(format!("ashley-cli-config-{}", std::process::id()));
		fs::create_dir_all(&dir).unwrap();
		let path = dir.join("config.toml");
		fs::write(
			&path,
			"hotkey = \"Alt+Space\"\npanel_width = 720\n[fuzzy_pinyin]\nzh_z = true\nan_ang = true\n",
		)
		.unwrap();

		let cfg = load_from(&path).unwrap();
		let fuzzy: FuzzyPinyin = cfg.fuzzy_pinyin.into();
		assert!(fuzzy.zh_z);
		assert!(fuzzy.an_ang);
		assert!(!fuzzy.ch_c);

		let _ = fs::remove_dir_all(&dir);
	}
}
