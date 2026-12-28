//! Atomic local persistence for user configuration (`config.toml`),
//! multi-process JSONL journals (`frecency/`, `history/`), and cached
//! currency exchange rates (`exchange_rates.json`).

use std::path::{Path, PathBuf};
use std::{fmt, fs};

use ashley_core::calc::ExchangeRates;
use ashley_core::{Config, FrecencyEvent, FrecencyStore, HistoryEvent, HistoryStore};
use ashley_store::{JournalOptions, JournalStore, StoreError};

const APP_DISPLAY_NAME: &str = "Ashley";
const APP_UNIX_NAME: &str = "ashley";

const CONFIG_FILE_NAME: &str = "config.toml";
const LEGACY_FRECENCY_FILE_NAME: &str = "frecency.json";
const LEGACY_HISTORY_FILE_NAME: &str = "history.json";
const FRECENCY_JOURNAL_DIR_NAME: &str = "frecency";
const HISTORY_JOURNAL_DIR_NAME: &str = "history";
const EXCHANGE_RATES_FILE_NAME: &str = "exchange_rates.json";

/// Multi-process JSONL journal backing [`FrecencyStore`].
pub type FrecencyJournal = JournalStore<FrecencyStore, FrecencyEvent>;

/// Multi-process JSONL journal backing [`HistoryStore`].
pub type HistoryJournal = JournalStore<HistoryStore, HistoryEvent>;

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

impl From<StoreError> for StorageError {
	fn from(err: StoreError) -> Self {
		match err {
			StoreError::NoDataDir => Self::NoDataDir,
			StoreError::Io { .. } => Self::Io(err.to_string()),
			StoreError::Format(msg) => Self::Format(msg),
		}
	}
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

/// Returns the platform directory where Ashley stores `config.toml`, journals, and caches.
///
/// - macOS: `~/Library/Application Support/Ashley`
/// - Windows: `%APPDATA%\Ashley`
/// - Fallback: `$XDG_CONFIG_HOME/ashley` or `~/.config/ashley`
pub fn default_data_dir() -> Result<PathBuf, StorageError> {
	ashley_store::app_data_dir(APP_DISPLAY_NAME, APP_UNIX_NAME).map_err(Into::into)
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

/// Opens the multi-process frecency journal inside [`default_data_dir`],
/// automatically seeding it from legacy `frecency.json` when uninitialized.
pub fn open_frecency_journal() -> Result<FrecencyJournal, StorageError> {
	let data_dir = default_data_dir()?;
	open_frecency_journal_in(&data_dir)
}

/// Opens the multi-process frecency journal under an explicit `data_dir`,
/// automatically seeding it from legacy `frecency.json` when uninitialized.
pub fn open_frecency_journal_in(data_dir: &Path) -> Result<FrecencyJournal, StorageError> {
	let journal_dir = data_dir.join(FRECENCY_JOURNAL_DIR_NAME);
	let mut journal = JournalStore::open(
		&journal_dir,
		FrecencyStore::apply_event,
		JournalOptions::default(),
	)?;

	let legacy_path = data_dir.join(LEGACY_FRECENCY_FILE_NAME);
	if journal.generation() == 0
		&& journal.event_count() == 0
		&& legacy_path.exists()
		&& let Ok(legacy) = load_frecency_from(&legacy_path)
	{
		let _ = journal.seed_if_empty(legacy)?;
	}

	Ok(journal)
}

/// Opens the multi-process history journal inside [`default_data_dir`],
/// automatically seeding it from legacy `history.json` when uninitialized.
pub fn open_history_journal() -> Result<HistoryJournal, StorageError> {
	let data_dir = default_data_dir()?;
	open_history_journal_in(&data_dir)
}

/// Opens the multi-process history journal under an explicit `data_dir`,
/// automatically seeding it from legacy `history.json` when uninitialized.
pub fn open_history_journal_in(data_dir: &Path) -> Result<HistoryJournal, StorageError> {
	let journal_dir = data_dir.join(HISTORY_JOURNAL_DIR_NAME);
	let mut journal = JournalStore::open(
		&journal_dir,
		HistoryStore::apply_event,
		JournalOptions::default(),
	)?;

	let legacy_path = data_dir.join(LEGACY_HISTORY_FILE_NAME);
	if journal.generation() == 0
		&& journal.event_count() == 0
		&& legacy_path.exists()
		&& let Ok(mut legacy) = load_history_from(&legacy_path)
	{
		prune_missing_files(&mut legacy);
		let _ = journal.seed_if_empty(legacy)?;
	}

	Ok(journal)
}

/// Loads the projected [`FrecencyStore`] from [`open_frecency_journal`].
pub fn load_frecency() -> Result<FrecencyStore, StorageError> {
	Ok(open_frecency_journal()?.state().clone())
}

/// Loads the projected [`HistoryStore`] from [`open_history_journal`],
/// dropping recent files whose paths no longer exist on disk.
pub fn load_history() -> Result<HistoryStore, StorageError> {
	let mut history = open_history_journal()?.state().clone();
	prune_missing_files(&mut history);
	Ok(history)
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
	ashley_store::write_atomic(path, body.as_bytes()).map_err(Into::into)
}

/// Loads a legacy JSON [`FrecencyStore`] from an explicit file path.
pub fn load_frecency_from(path: &Path) -> Result<FrecencyStore, StorageError> {
	Ok(ashley_store::read_json(path)?.unwrap_or_default())
}

/// Atomically saves a JSON [`FrecencyStore`] to an explicit file path.
pub fn save_frecency_to(path: &Path, frecency: &FrecencyStore) -> Result<(), StorageError> {
	ashley_store::write_json(path, frecency).map_err(Into::into)
}

/// Loads a legacy JSON [`HistoryStore`] from an explicit file path.
pub fn load_history_from(path: &Path) -> Result<HistoryStore, StorageError> {
	Ok(ashley_store::read_json(path)?.unwrap_or_default())
}

/// Atomically saves a JSON [`HistoryStore`] to an explicit file path.
pub fn save_history_to(path: &Path, history: &HistoryStore) -> Result<(), StorageError> {
	ashley_store::write_json(path, history).map_err(Into::into)
}

/// Loads a JSON [`ExchangeRates`] snapshot from an explicit file path.
pub fn load_exchange_rates_from(path: &Path) -> Result<Option<ExchangeRates>, StorageError> {
	ashley_store::read_json(path).map_err(Into::into)
}

/// Atomically saves a JSON [`ExchangeRates`] snapshot to an explicit file path,
/// avoiding replacing a newer cached snapshot with an older one.
pub fn save_exchange_rates_to(path: &Path, rates: &ExchangeRates) -> Result<(), StorageError> {
	if let Ok(Some(existing)) = ashley_store::read_json::<ExchangeRates>(path)
		&& existing.updated_at_secs > rates.updated_at_secs
	{
		return Ok(());
	}
	ashley_store::write_json(path, rates).map_err(Into::into)
}

/// Drops persisted recent files whose paths no longer exist on disk.
pub fn prune_missing_files(history: &mut HistoryStore) {
	history.retain_files(|file| Path::new(&file.path).exists());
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
		let dir = std::env::temp_dir().join(format!(
			"ashley-storage-{name}-{}-{nanos}",
			std::process::id()
		));
		fs::create_dir_all(&dir).unwrap();
		dir
	}

	#[test]
	fn round_trips_config_toml_and_frecency_json() {
		let dir = unique_temp_dir("roundtrip");
		let config_path = dir.join("config.toml");
		let frecency_path = dir.join("frecency.json");

		assert_eq!(load_config_from(&config_path).unwrap(), Config::default());
		assert_eq!(
			load_frecency_from(&frecency_path).unwrap(),
			FrecencyStore::new()
		);

		let mut config = Config {
			density: UiDensity::Compact,
			max_results: 12,
			panel_width: 720,
			show_windows_on_empty_query: false,
			show_recent_on_empty_query: false,
			replace_system_window_switcher: true,
			panel_input_source: Some("com.apple.keylayout.ABC".into()),
			show_status_bar_icon: false,
			..Config::default()
		};
		config.fuzzy_pinyin.zh_z = true;
		save_config_to(&config_path, &config).unwrap();
		assert_eq!(load_config_from(&config_path).unwrap(), config);

		// Legacy config.toml files without `panel_width` load with the default width.
		let legacy_path = dir.join("legacy.toml");
		fs::write(
			&legacy_path,
			"hotkey = \"Alt+Space\"\ndensity = \"compact\"\nmax_results = 8\n",
		)
		.unwrap();
		let legacy = load_config_from(&legacy_path).unwrap();
		assert_eq!(legacy.panel_width, DEFAULT_PANEL_WIDTH);
		assert!(legacy.show_windows_on_empty_query);
		assert!(legacy.show_recent_on_empty_query);
		assert!(!legacy.replace_system_window_switcher);
		assert_eq!(legacy.panel_input_source, None);
		assert!(legacy.show_status_bar_icon);

		// Out-of-range persisted panel widths are clamped on load.
		fs::write(&config_path, "panel_width = 5000\n").unwrap();
		assert_eq!(
			load_config_from(&config_path).unwrap().panel_width,
			MAX_PANEL_WIDTH
		);

		let mut frec = FrecencyStore::new();
		frec.record_use_for_query("app:com.apple.Safari", "saf", 1_700_000_000);
		save_frecency_to(&frecency_path, &frec).unwrap();
		assert!(!fs::read_to_string(&frecency_path).unwrap().contains('\n'));
		let loaded = load_frecency_from(&frecency_path).unwrap();
		assert_eq!(loaded, frec);

		// Legacy frecency.json files without `query_entries` deserialize cleanly.
		let legacy_frecency_path = dir.join("frecency-legacy.json");
		fs::write(
			&legacy_frecency_path,
			r#"{"entries":{"app:com.apple.Safari":{"count":3,"last_used_secs":1700000000}}}"#,
		)
		.unwrap();
		let legacy = load_frecency_from(&legacy_frecency_path).unwrap();
		assert_eq!(legacy.get("app:com.apple.Safari").unwrap().count, 3);
		assert_eq!(legacy.get_for_query("app:com.apple.Safari", "saf"), None);

		let history_path = dir.join("history.json");
		assert_eq!(
			load_history_from(&history_path).unwrap(),
			HistoryStore::new()
		);
		let existing_file = dir.join("keep.txt");
		let missing_file = dir.join("gone.txt");
		fs::write(&existing_file, "ok").unwrap();
		let mut history = HistoryStore::new();
		history.record_query("safari");
		history.record_query("f");
		history.record_file(ashley_core::RecentFile {
			title: "keep.txt".into(),
			subtitle: Some(dir.to_string_lossy().into_owned()),
			path: existing_file.to_string_lossy().into_owned(),
			is_dir: false,
			size_bytes: Some(2),
			modified_unix_secs: Some(1_700_000_000),
		});
		history.record_file(ashley_core::RecentFile {
			title: "gone.txt".into(),
			subtitle: Some(dir.to_string_lossy().into_owned()),
			path: missing_file.to_string_lossy().into_owned(),
			is_dir: false,
			size_bytes: Some(0),
			modified_unix_secs: Some(1_700_000_000),
		});
		history.record_dict_entry(ashley_core::dict::DictEntry::plain(
			"hello",
			"greeting",
			Some("macOS"),
		));
		save_history_to(&history_path, &history).unwrap();
		let history_json = fs::read_to_string(&history_path).unwrap();
		assert!(!history_json.contains('\n'));
		assert!(!history_json.contains("latest_query_dismissed"));
		let mut loaded_history = load_history_from(&history_path).unwrap();
		assert_eq!(loaded_history, history);
		prune_missing_files(&mut loaded_history);
		assert_eq!(loaded_history.recent_files().len(), 1);
		assert_eq!(loaded_history.recent_files()[0].title, "keep.txt");

		// Dismissed-query state round-trips through JSON snapshots and preserves legacy defaults.
		let dismissed_history_path = dir.join("history-dismissed.json");
		let mut dismissed_history = HistoryStore::new();
		dismissed_history.record_query("safari");
		dismissed_history.record_dismissed_query("draft1");
		save_history_to(&dismissed_history_path, &dismissed_history).unwrap();
		assert!(
			fs::read_to_string(&dismissed_history_path)
				.unwrap()
				.contains("latest_query_dismissed")
		);
		let mut restored_dismissed = load_history_from(&dismissed_history_path).unwrap();
		assert_eq!(restored_dismissed, dismissed_history);
		restored_dismissed.record_dismissed_query("draft2");
		assert_eq!(restored_dismissed.queries(), &["draft2", "safari"]);

		let legacy_history_path = dir.join("history-legacy.json");
		fs::write(&legacy_history_path, r#"{"queries":["safari"]}"#).unwrap();
		let mut legacy_history = load_history_from(&legacy_history_path).unwrap();
		legacy_history.record_dismissed_query("draft");
		assert_eq!(legacy_history.queries(), &["draft", "safari"]);

		let rates_path = dir.join("exchange_rates.json");
		assert_eq!(load_exchange_rates_from(&rates_path).unwrap(), None);
		let rates = ExchangeRates::new(
			"USD",
			[("CNY".to_owned(), 6.71), ("EUR".to_owned(), 0.85)],
			1_700_000_000,
		);
		save_exchange_rates_to(&rates_path, &rates).unwrap();
		assert_eq!(load_exchange_rates_from(&rates_path).unwrap(), Some(rates));

		// Older exchange-rate snapshots never overwrite newer ones.
		let stale_rates = ExchangeRates::new("USD", [("CNY".to_owned(), 7.20)], 1_600_000_000);
		save_exchange_rates_to(&rates_path, &stale_rates).unwrap();
		assert_eq!(
			load_exchange_rates_from(&rates_path)
				.unwrap()
				.unwrap()
				.updated_at_secs,
			1_700_000_000
		);

		let _ = fs::remove_dir_all(&dir);
	}

	#[test]
	fn migrates_legacy_frecency_and_history_into_journals_and_syncs_across_handles() {
		let dir = unique_temp_dir("journal-migration");
		let existing_file = dir.join("doc.md");
		let missing_file = dir.join("missing.md");
		fs::write(&existing_file, "# ashley").unwrap();

		let mut legacy_frec = FrecencyStore::new();
		legacy_frec.record_use_for_query("app:com.apple.Safari", "saf", 1_700_000_000);
		save_frecency_to(&dir.join(LEGACY_FRECENCY_FILE_NAME), &legacy_frec).unwrap();

		let mut legacy_hist = HistoryStore::new();
		legacy_hist.record_query("safari");
		legacy_hist.record_file(ashley_core::RecentFile {
			title: "doc.md".into(),
			subtitle: None,
			path: existing_file.to_string_lossy().into_owned(),
			is_dir: false,
			size_bytes: Some(8),
			modified_unix_secs: None,
		});
		legacy_hist.record_file(ashley_core::RecentFile {
			title: "missing.md".into(),
			subtitle: None,
			path: missing_file.to_string_lossy().into_owned(),
			is_dir: false,
			size_bytes: None,
			modified_unix_secs: None,
		});
		save_history_to(&dir.join(LEGACY_HISTORY_FILE_NAME), &legacy_hist).unwrap();

		let mut desktop_frec = open_frecency_journal_in(&dir).unwrap();
		assert_eq!(desktop_frec.generation(), 1);
		assert_eq!(
			desktop_frec
				.state()
				.get("app:com.apple.Safari")
				.unwrap()
				.count,
			1
		);

		let mut cli_frec = open_frecency_journal_in(&dir).unwrap();
		cli_frec
			.append(FrecencyEvent::Use {
				item_id: "app:dev.zed.Zed".into(),
				query: "zed".into(),
				now_secs: 1_700_000_100,
			})
			.unwrap();

		// Desktop catches up with CLI's event and retains legacy seeded data.
		assert!(desktop_frec.sync().unwrap());
		assert_eq!(
			desktop_frec
				.state()
				.get("app:com.apple.Safari")
				.unwrap()
				.count,
			1
		);
		assert_eq!(
			desktop_frec.state().get("app:dev.zed.Zed").unwrap().count,
			1
		);

		cli_frec
			.append(FrecencyEvent::ResetItem {
				item_id: "app:com.apple.Safari".into(),
			})
			.unwrap();
		assert!(desktop_frec.sync().unwrap());
		assert_eq!(desktop_frec.state().get("app:com.apple.Safari"), None);
		assert_eq!(
			desktop_frec
				.state()
				.get_for_query("app:com.apple.Safari", "saf"),
			None
		);
		assert_eq!(
			desktop_frec.state().get("app:dev.zed.Zed").unwrap().count,
			1
		);

		let mut desktop_hist = open_history_journal_in(&dir).unwrap();
		assert_eq!(desktop_hist.generation(), 1);
		assert_eq!(desktop_hist.state().queries(), &["safari"]);
		assert_eq!(desktop_hist.state().recent_files().len(), 1);
		assert_eq!(desktop_hist.state().recent_files()[0].title, "doc.md");

		desktop_hist
			.append(HistoryEvent::Query("zed".into()))
			.unwrap();
		desktop_hist
			.append(HistoryEvent::DismissedQuery("draft1".into()))
			.unwrap();
		let mut reopened_hist = open_history_journal_in(&dir).unwrap();
		assert_eq!(
			reopened_hist.state().queries(),
			&["draft1", "zed", "safari"]
		);

		reopened_hist
			.append(HistoryEvent::DismissedQuery("draft2".into()))
			.unwrap();
		assert!(desktop_hist.sync().unwrap());
		assert_eq!(desktop_hist.state().queries(), &["draft2", "zed", "safari"]);

		reopened_hist
			.append(HistoryEvent::DictEntry(
				ashley_core::dict::DictEntry::plain("apple", "a fruit", None::<&str>),
			))
			.unwrap();
		reopened_hist
			.append(HistoryEvent::RemoveFile(
				existing_file.to_string_lossy().into_owned(),
			))
			.unwrap();
		reopened_hist
			.append(HistoryEvent::RemoveDictEntry("apple".into()))
			.unwrap();
		assert!(desktop_hist.sync().unwrap());
		assert!(desktop_hist.state().recent_files().is_empty());
		assert!(desktop_hist.state().recent_dict_entries().is_empty());

		let _ = fs::remove_dir_all(&dir);
	}
}
