//! Atomic local persistence for user configuration (`config.toml`),
//! transparent frecency history (`frecency.json`), and query/mode history (`history.json`).

use std::path::{Path, PathBuf};
use std::{fmt, fs};

use ashley_core::calc::ExchangeRates;
use ashley_core::{Config, FrecencyStore, HistoryStore};

const CONFIG_FILE_NAME: &str = "config.toml";
const FRECENCY_FILE_NAME: &str = "frecency.json";
const HISTORY_FILE_NAME: &str = "history.json";
const EXCHANGE_RATES_FILE_NAME: &str = "exchange_rates.json";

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

/// Loads `history.json` from [`default_data_dir`], falling back to an empty store
/// if the file does not exist yet, and drops recent files whose paths no longer exist.
pub fn load_history() -> Result<HistoryStore, StorageError> {
	let path = default_data_dir()?.join(HISTORY_FILE_NAME);
	let mut history = load_history_from(&path)?;
	prune_missing_files(&mut history);
	Ok(history)
}

/// Atomically writes `history` to `history.json` inside [`default_data_dir`].
pub fn save_history(history: &HistoryStore) -> Result<(), StorageError> {
	let path = default_data_dir()?.join(HISTORY_FILE_NAME);
	save_history_to(&path, history)
}

/// Loads cached `exchange_rates.json` from [`default_data_dir`], returning `Ok(None)`
/// if no cache file exists yet.
pub fn load_exchange_rates() -> Result<Option<ExchangeRates>, StorageError> {
	let path = default_data_dir()?.join(EXCHANGE_RATES_FILE_NAME);
	load_exchange_rates_from(&path)
}

/// Atomically writes `rates` to `exchange_rates.json` inside [`default_data_dir`].
pub fn save_exchange_rates(rates: &ExchangeRates) -> Result<(), StorageError> {
	let path = default_data_dir()?.join(EXCHANGE_RATES_FILE_NAME);
	save_exchange_rates_to(&path, rates)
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
	let body = serde_json::to_vec(frecency).map_err(|e| StorageError::Format(e.to_string()))?;
	write_atomic(path, &body)
}

/// Loads a JSON [`HistoryStore`] from an explicit file path.
pub fn load_history_from(path: &Path) -> Result<HistoryStore, StorageError> {
	if !path.exists() {
		return Ok(HistoryStore::new());
	}
	let raw = fs::read_to_string(path).map_err(|e| StorageError::Io(e.to_string()))?;
	serde_json::from_str(&raw).map_err(|e| StorageError::Format(e.to_string()))
}

/// Atomically saves a JSON [`HistoryStore`] to an explicit file path.
pub fn save_history_to(path: &Path, history: &HistoryStore) -> Result<(), StorageError> {
	let body = serde_json::to_vec(history).map_err(|e| StorageError::Format(e.to_string()))?;
	write_atomic(path, &body)
}

/// Loads a JSON [`ExchangeRates`] snapshot from an explicit file path.
pub fn load_exchange_rates_from(path: &Path) -> Result<Option<ExchangeRates>, StorageError> {
	if !path.exists() {
		return Ok(None);
	}
	let raw = fs::read_to_string(path).map_err(|e| StorageError::Io(e.to_string()))?;
	serde_json::from_str(&raw)
		.map(Some)
		.map_err(|e| StorageError::Format(e.to_string()))
}

/// Atomically saves a JSON [`ExchangeRates`] snapshot to an explicit file path.
pub fn save_exchange_rates_to(path: &Path, rates: &ExchangeRates) -> Result<(), StorageError> {
	let body = serde_json::to_vec(rates).map_err(|e| StorageError::Format(e.to_string()))?;
	write_atomic(path, &body)
}

/// Drops persisted recent files whose paths no longer exist on disk.
pub fn prune_missing_files(history: &mut HistoryStore) {
	history.retain_files(|file| Path::new(&file.path).exists());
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

	use ashley_core::{DEFAULT_PANEL_WIDTH, MAX_PANEL_WIDTH, UiDensity};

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
			panel_width: 820,
			density: UiDensity::Compact,
			font_size: 16,
			..Config::default()
		};
		config.fuzzy_pinyin.zh_z = true;
		save_config_to(&config_path, &config).unwrap();
		assert_eq!(load_config_from(&config_path).unwrap(), config);

		// Existing config files omitting newer fields or containing removed keys
		// fall back cleanly, and legacy trailing-space mode prefixes are trimmed.
		fs::write(
			&config_path,
			"hotkey = \"Cmd+Space\"\nfile_mode_prefix = \"f \"\ndictionary_mode_prefix = \"d \"\ndictionary_sources = [\"system\"]\n",
		)
		.unwrap();
		let partial = load_config_from(&config_path).unwrap();
		assert!(partial.show_windows_on_empty_query);
		assert!(partial.show_recent_on_empty_query);
		assert_eq!(partial.panel_width, DEFAULT_PANEL_WIDTH);
		assert_eq!(partial.window_mode_prefix, "w");
		assert_eq!(partial.file_mode_prefix, "f");
		assert_eq!(partial.dictionary_mode_prefix, "d");
		assert_eq!(partial.eject_mode_prefix, "e");

		// Out-of-range persisted panel widths are clamped on load.
		fs::write(&config_path, "panel_width = 5000\n").unwrap();
		let clamped = load_config_from(&config_path).unwrap();
		assert_eq!(clamped.panel_width, MAX_PANEL_WIDTH);

		let mut frec = FrecencyStore::new();
		frec.record_use("app:com.apple.finder", 123_456);
		frec.record_use_for_query("app:com.apple.finder", "fin", 123_500);
		save_frecency_to(&frecency_path, &frec).unwrap();
		assert!(!fs::read_to_string(&frecency_path).unwrap().contains('\n'));
		let loaded = load_frecency_from(&frecency_path).unwrap();
		assert_eq!(loaded, frec);

		// Legacy frecency.json files without `query_entries` deserialize cleanly.
		let legacy_frecency_path = dir.join("frecency-legacy.json");
		fs::write(
			&legacy_frecency_path,
			r#"{"entries":{"app:com.apple.finder":{"count":2,"last_used_secs":123500}}}"#,
		)
		.unwrap();
		let legacy = load_frecency_from(&legacy_frecency_path).unwrap();
		assert_eq!(legacy.get("app:com.apple.finder").unwrap().count, 2);
		assert_eq!(legacy.get_for_query("app:com.apple.finder", "fin"), None);

		let history_path = dir.join("history.json");
		assert_eq!(
			load_history_from(&history_path).unwrap(),
			HistoryStore::new()
		);

		let existing_file = dir.join("keep.txt");
		fs::write(&existing_file, "ok").unwrap();
		let mut history = HistoryStore::new();
		history.record_query("safari");
		history.record_query("f");
		history.record_file(ashley_core::RecentFile {
			title: "keep.txt".into(),
			subtitle: None,
			path: existing_file.to_string_lossy().into_owned(),
			is_dir: false,
			size_bytes: Some(2),
			modified_unix_secs: None,
		});
		history.record_file(ashley_core::RecentFile {
			title: "gone.txt".into(),
			subtitle: None,
			path: dir.join("gone.txt").to_string_lossy().into_owned(),
			is_dir: false,
			size_bytes: None,
			modified_unix_secs: None,
		});
		history.record_dict_entry(ashley_core::dict::DictEntry::plain(
			"rust",
			"a systems language",
			Some("Dict"),
		));

		save_history_to(&history_path, &history).unwrap();
		let mut loaded_history = load_history_from(&history_path).unwrap();
		assert_eq!(loaded_history, history);

		prune_missing_files(&mut loaded_history);
		assert_eq!(loaded_history.recent_files().len(), 1);
		assert_eq!(loaded_history.recent_files()[0].title, "keep.txt");

		let rates_path = dir.join("exchange_rates.json");
		assert_eq!(load_exchange_rates_from(&rates_path).unwrap(), None);
		let rates = ExchangeRates::new(
			"USD",
			[("CNY".into(), 6.7001), ("EUR".into(), 0.93538)],
			1_700_000_000,
		);
		save_exchange_rates_to(&rates_path, &rates).unwrap();
		assert_eq!(load_exchange_rates_from(&rates_path).unwrap(), Some(rates));

		let _ = fs::remove_dir_all(&dir);
	}
}
