//! Atomic local persistence for user configuration (`config.toml`) and
//! transparent frecency history (`frecency.json`).

use std::path::{Path, PathBuf};
use std::{fmt, fs};

use ashley_core::{Config, FrecencyStore};

const CONFIG_FILE_NAME: &str = "config.toml";
const FRECENCY_FILE_NAME: &str = "frecency.json";

/// Errors raised when reading or writing Ashley's local data directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageError {
	/// Could not locate the platform application-support/config directory.
	NoDataDir,
	/// Filesystem I/O failed.
	Io(String),
	/// Serialization or deserialization failed.
	Format(String),
}

impl fmt::Display for StorageError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::NoDataDir => f.write_str("could not determine Ashley data directory"),
			Self::Io(msg) => write!(f, "storage I/O error: {msg}"),
			Self::Format(msg) => write!(f, "storage format error: {msg}"),
		}
	}
}

impl std::error::Error for StorageError {}

/// Returns the platform directory where Ashley stores `config.toml` and `frecency.json`.
///
/// - macOS: `~/Library/Application Support/Ashley`
/// - Windows: `%APPDATA%\Ashley`
/// - Fallback: `$XDG_CONFIG_HOME/ashley` or `~/.config/ashley`
pub fn default_data_dir() -> Result<PathBuf, StorageError> {
	#[cfg(target_os = "macos")]
	{
		let home = std::env::var("HOME").map_err(|_| StorageError::NoDataDir)?;
		Ok(
			PathBuf::from(home)
				.join("Library")
				.join("Application Support")
				.join("Ashley"),
		)
	}
	#[cfg(target_os = "windows")]
	{
		let appdata = std::env::var("APPDATA").map_err(|_| StorageError::NoDataDir)?;
		Ok(PathBuf::from(appdata).join("Ashley"))
	}
	#[cfg(not(any(target_os = "macos", target_os = "windows")))]
	{
		if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
			&& !xdg.is_empty()
		{
			return Ok(PathBuf::from(xdg).join("ashley"));
		}
		let home = std::env::var("HOME").map_err(|_| StorageError::NoDataDir)?;
		Ok(PathBuf::from(home).join(".config").join("ashley"))
	}
}

/// Loads `config.toml` from [`default_data_dir`], falling back to [`Config::default`]
/// if the file does not exist yet.
pub fn load_config() -> Result<Config, StorageError> {
	let path = default_data_dir()?.join(CONFIG_FILE_NAME);
	load_config_from(&path)
}

/// Atomically writes `config` to `config.toml` inside [`default_data_dir`].
pub fn save_config(config: &Config) -> Result<(), StorageError> {
	let path = default_data_dir()?.join(CONFIG_FILE_NAME);
	save_config_to(&path, config)
}

/// Loads `frecency.json` from [`default_data_dir`], falling back to an empty store
/// if the file does not exist yet.
pub fn load_frecency() -> Result<FrecencyStore, StorageError> {
	let path = default_data_dir()?.join(FRECENCY_FILE_NAME);
	load_frecency_from(&path)
}

/// Atomically writes `frecency` to `frecency.json` inside [`default_data_dir`].
pub fn save_frecency(frecency: &FrecencyStore) -> Result<(), StorageError> {
	let path = default_data_dir()?.join(FRECENCY_FILE_NAME);
	save_frecency_to(&path, frecency)
}

/// Loads a TOML [`Config`] from an explicit file path.
pub fn load_config_from(path: &Path) -> Result<Config, StorageError> {
	if !path.exists() {
		return Ok(Config::default());
	}
	let raw = fs::read_to_string(path).map_err(|e| StorageError::Io(e.to_string()))?;
	let mut config: Config = toml::from_str(&raw).map_err(|e| StorageError::Format(e.to_string()))?;
	config.normalize();
	Ok(config)
}

/// Atomically saves a TOML [`Config`] to an explicit file path.
pub fn save_config_to(path: &Path, config: &Config) -> Result<(), StorageError> {
	let body = toml::to_string_pretty(config).map_err(|e| StorageError::Format(e.to_string()))?;
	write_atomic(path, body.as_bytes())
}

/// Loads a JSON [`FrecencyStore`] from an explicit file path.
pub fn load_frecency_from(path: &Path) -> Result<FrecencyStore, StorageError> {
	if !path.exists() {
		return Ok(FrecencyStore::new());
	}
	let raw = fs::read_to_string(path).map_err(|e| StorageError::Io(e.to_string()))?;
	serde_json::from_str(&raw).map_err(|e| StorageError::Format(e.to_string()))
}

/// Atomically saves a JSON [`FrecencyStore`] to an explicit file path.
pub fn save_frecency_to(path: &Path, frecency: &FrecencyStore) -> Result<(), StorageError> {
	let body =
		serde_json::to_string_pretty(frecency).map_err(|e| StorageError::Format(e.to_string()))?;
	write_atomic(path, body.as_bytes())
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), StorageError> {
	if let Some(parent) = path.parent() {
		fs::create_dir_all(parent).map_err(|e| StorageError::Io(e.to_string()))?;
	}
	let tmp_path = path.with_extension("tmp");
	fs::write(&tmp_path, bytes).map_err(|e| StorageError::Io(e.to_string()))?;
	fs::rename(&tmp_path, path).map_err(|e| StorageError::Io(e.to_string()))
}

#[cfg(test)]
mod tests {
	use std::time::{SystemTime, UNIX_EPOCH};

	use ashley_core::UiDensity;

	use super::*;

	fn unique_temp_dir(name: &str) -> PathBuf {
		let nanos = SystemTime::now()
			.duration_since(UNIX_EPOCH)
			.unwrap()
			.as_nanos();
		std::env::temp_dir().join(format!("ashley-test-{name}-{nanos}"))
	}

	#[test]
	fn round_trips_config_toml_and_frecency_json() {
		let dir = unique_temp_dir("storage");
		let config_path = dir.join("config.toml");
		let frecency_path = dir.join("frecency.json");

		// Missing files fall back to defaults cleanly.
		assert_eq!(load_config_from(&config_path).unwrap(), Config::default());
		assert_eq!(
			load_frecency_from(&frecency_path).unwrap(),
			FrecencyStore::new()
		);

		let mut config = Config {
			hotkey: "Cmd+Space".into(),
			panel_input_source: Some("com.apple.keylayout.ABC".into()),
			show_windows_on_empty_query: false,
			show_recent_on_empty_query: false,
			density: UiDensity::Compact,
			font_size: 16,
			..Config::default()
		};
		config.fuzzy_pinyin.zh_z = true;
		save_config_to(&config_path, &config).unwrap();
		assert_eq!(load_config_from(&config_path).unwrap(), config);

		// Existing config files omitting the empty-query visibility flags default both to true,
		// and legacy trailing-space mode prefixes are trimmed to bare keywords.
		fs::write(
			&config_path,
			"hotkey = \"Cmd+Space\"\nfile_mode_prefix = \"f \"\ndictionary_mode_prefix = \"d \"\n",
		)
		.unwrap();
		let partial = load_config_from(&config_path).unwrap();
		assert!(partial.show_windows_on_empty_query);
		assert!(partial.show_recent_on_empty_query);
		assert_eq!(partial.file_mode_prefix, "f");
		assert_eq!(partial.dictionary_mode_prefix, "d");

		let mut frec = FrecencyStore::new();
		frec.record_use("app:com.apple.finder", 123_456);
		frec.record_use("app:com.apple.finder", 123_500);
		save_frecency_to(&frecency_path, &frec).unwrap();
		let loaded = load_frecency_from(&frecency_path).unwrap();
		assert_eq!(loaded, frec);

		let _ = fs::remove_dir_all(&dir);
	}
}
