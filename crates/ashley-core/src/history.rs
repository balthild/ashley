//! Persisted MRU query history and prefix-mode recent item stores.
//!
//! Default mode stores queries recorded on confirm or panel dismissal for
//! shell-style Up/Down recall on empty input (special prefix modes never write
//! bare prefixes into default query history). File search and dictionary modes
//! store recently used items directly so they appear immediately in the result
//! list on an empty query.

use ashley_dict::DictEntry;
use serde::{Deserialize, Serialize};

use crate::index::{IndexRecord, ItemKind, ItemPayload};

/// Maximum number of queries retained in default-mode history.
pub const DEFAULT_QUERY_HISTORY_LIMIT: usize = 100;

/// Maximum number of recent files retained for file-search mode.
pub const DEFAULT_RECENT_FILES_LIMIT: usize = 50;

/// Maximum number of recent dictionary entries retained for dictionary mode.
pub const DEFAULT_RECENT_DICT_LIMIT: usize = 50;

/// Persisted snapshot of a recently accessed file or directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentFile {
	/// Display filename.
	pub title: String,
	/// Optional parent directory subtitle.
	pub subtitle: Option<String>,
	/// Canonical or full path on disk.
	pub path: String,
	/// Whether the entry is a directory.
	pub is_dir: bool,
	/// File size in bytes when known.
	pub size_bytes: Option<u64>,
	/// Last modification timestamp in Unix seconds when known.
	pub modified_unix_secs: Option<i64>,
}

impl RecentFile {
	/// Extracts a [`RecentFile`] snapshot from a file [`IndexRecord`].
	pub fn from_record(record: &IndexRecord) -> Option<Self> {
		let ItemPayload::File {
			path,
			is_dir,
			size_bytes,
			modified_unix_secs,
		} = &record.payload
		else {
			return None;
		};
		if path.is_empty() {
			return None;
		}
		Some(Self {
			title: record.title.clone(),
			subtitle: record.subtitle.clone(),
			path: path.clone(),
			is_dir: *is_dir,
			size_bytes: *size_bytes,
			modified_unix_secs: *modified_unix_secs,
		})
	}

	/// Reconstructs an [`IndexRecord`] suitable for display in file-search mode.
	pub fn to_index_record(&self) -> IndexRecord {
		IndexRecord {
			id: format!("file:{}", self.path),
			kind: ItemKind::File,
			title: self.title.clone(),
			subtitle: self.subtitle.clone(),
			aliases: Vec::new(),
			icon_key: format!("file:{}", self.path),
			payload: ItemPayload::File {
				path: self.path.clone(),
				is_dir: self.is_dir,
				size_bytes: self.size_bytes,
				modified_unix_secs: self.modified_unix_secs,
			},
		}
	}
}

/// Persisted delta event for [`HistoryStore`] journals.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HistoryEvent {
	/// Records a confirmed default-mode query in MRU order.
	Query(String),
	/// Records a default-mode query dismissed without confirming an item,
	/// replacing the newest entry when it was also recorded on dismissal.
	DismissedQuery(String),
	/// Records a recently accessed file or directory.
	File(RecentFile),
	/// Records a recently looked-up dictionary entry.
	DictEntry(DictEntry),
	/// Removes a file or directory path from recent file history.
	RemoveFile(String),
	/// Removes a headword from recent dictionary history.
	RemoveDictEntry(String),
}

/// Persistent MRU store for default query history and prefix-mode recent items.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HistoryStore {
	/// Most-recently-used default-mode queries (index 0 is newest).
	queries: Vec<String>,
	/// Whether `queries[0]` was recorded on panel dismissal without confirming an item.
	#[serde(skip_serializing_if = "std::ops::Not::not")]
	latest_query_dismissed: bool,
	/// Most-recently-used files for file-search empty-query results (index 0 is newest).
	recent_files: Vec<RecentFile>,
	/// Most-recently-used dictionary entries for dictionary empty-query results (index 0 is newest).
	recent_dict_entries: Vec<DictEntry>,
}

impl HistoryStore {
	/// Creates an empty history store.
	pub fn new() -> Self {
		Self::default()
	}

	/// Applies a persisted [`HistoryEvent`] to this store.
	pub fn apply_event(&mut self, event: HistoryEvent) {
		match event {
			HistoryEvent::Query(query) => {
				self.record_query(&query);
			}
			HistoryEvent::DismissedQuery(query) => {
				self.record_dismissed_query(&query);
			}
			HistoryEvent::File(file) => {
				self.record_file(file);
			}
			HistoryEvent::DictEntry(entry) => {
				self.record_dict_entry(entry);
			}
			HistoryEvent::RemoveFile(path) => {
				self.remove_file(&path);
			}
			HistoryEvent::RemoveDictEntry(headword) => {
				self.remove_dict_entry(&headword);
			}
		}
	}

	/// Returns stored default-mode queries ordered from newest to oldest.
	pub fn queries(&self) -> &[String] {
		&self.queries
	}

	/// Returns stored recent files ordered from newest to oldest.
	pub fn recent_files(&self) -> &[RecentFile] {
		&self.recent_files
	}

	/// Returns stored recent dictionary entries ordered from newest to oldest.
	pub fn recent_dict_entries(&self) -> &[DictEntry] {
		&self.recent_dict_entries
	}

	/// Records a confirmed default-mode query in MRU order, returning `true` if the store changed.
	pub fn record_query(&mut self, query: &str) -> bool {
		let trimmed = query.trim();
		if trimmed.is_empty() {
			return false;
		}
		if self.queries.first().map(String::as_str) == Some(trimmed) {
			if self.latest_query_dismissed {
				self.latest_query_dismissed = false;
				return true;
			}
			return false;
		}
		self.queries.retain(|existing| existing != trimmed);
		self.queries.insert(0, trimmed.to_owned());
		self.queries.truncate(DEFAULT_QUERY_HISTORY_LIMIT);
		self.latest_query_dismissed = false;
		true
	}

	/// Records a default-mode query dismissed without confirming an item, returning `true`
	/// if the store changed.
	///
	/// When the newest stored query was also recorded on dismissal, it is replaced instead of
	/// accumulating consecutive cancelled inputs. Re-recording a query that already exists in
	/// retained history moves it to the front without making it replaceable on a later dismissal.
	pub fn record_dismissed_query(&mut self, query: &str) -> bool {
		let trimmed = query.trim();
		if trimmed.is_empty() {
			return false;
		}
		if self.queries.first().map(String::as_str) == Some(trimmed) {
			return false;
		}
		if self.latest_query_dismissed && !self.queries.is_empty() {
			self.queries.remove(0);
		}
		let existed = self.queries.iter().any(|existing| existing == trimmed);
		self.queries.retain(|existing| existing != trimmed);
		self.queries.insert(0, trimmed.to_owned());
		self.queries.truncate(DEFAULT_QUERY_HISTORY_LIMIT);
		self.latest_query_dismissed = !existed;
		true
	}

	/// Records a recently accessed file in MRU order, returning `true` if the store changed.
	pub fn record_file(&mut self, file: RecentFile) -> bool {
		if file.path.is_empty() {
			return false;
		}
		if self.recent_files.first() == Some(&file) {
			return false;
		}
		self
			.recent_files
			.retain(|existing| existing.path != file.path);
		self.recent_files.insert(0, file);
		self.recent_files.truncate(DEFAULT_RECENT_FILES_LIMIT);
		true
	}

	/// Records a recently looked-up dictionary entry in MRU order, returning `true` if the store changed.
	pub fn record_dict_entry(&mut self, entry: DictEntry) -> bool {
		if entry.headword.trim().is_empty() {
			return false;
		}
		if self.recent_dict_entries.first() == Some(&entry) {
			return false;
		}
		self
			.recent_dict_entries
			.retain(|existing| existing.headword != entry.headword);
		self.recent_dict_entries.insert(0, entry);
		self.recent_dict_entries.truncate(DEFAULT_RECENT_DICT_LIMIT);
		true
	}

	/// Returns whether `path` is present in recent file history.
	pub fn contains_file(&self, path: &str) -> bool {
		self
			.recent_files
			.iter()
			.any(|existing| existing.path == path)
	}

	/// Returns whether `headword` is present in recent dictionary history.
	pub fn contains_dict_entry(&self, headword: &str) -> bool {
		self
			.recent_dict_entries
			.iter()
			.any(|existing| existing.headword == headword)
	}

	/// Removes `path` from recent file history, returning `true` if an entry was removed.
	pub fn remove_file(&mut self, path: &str) -> bool {
		let before = self.recent_files.len();
		self.recent_files.retain(|existing| existing.path != path);
		self.recent_files.len() != before
	}

	/// Removes `headword` from recent dictionary history, returning `true` if an entry was removed.
	pub fn remove_dict_entry(&mut self, headword: &str) -> bool {
		let before = self.recent_dict_entries.len();
		self
			.recent_dict_entries
			.retain(|existing| existing.headword != headword);
		self.recent_dict_entries.len() != before
	}

	/// Retains only recent files matching `predicate` (for example, paths still on disk).
	pub fn retain_files<F>(&mut self, predicate: F)
	where
		F: FnMut(&RecentFile) -> bool,
	{
		self.recent_files.retain(predicate);
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn query_history_deduplicates_mru_and_enforces_limit() {
		let mut store = HistoryStore::new();
		assert!(!store.record_query("   "));

		assert!(store.record_query("safari"));
		assert!(store.record_query(" wechat "));
		assert!(!store.record_query("wechat"));
		assert!(store.record_query("safari"));
		assert_eq!(store.queries(), &["safari", "wechat"]);

		for i in 0..(DEFAULT_QUERY_HISTORY_LIMIT + 25) {
			store.record_query(&format!("q{i}"));
		}
		assert_eq!(store.queries().len(), DEFAULT_QUERY_HISTORY_LIMIT);
		assert_eq!(
			store.queries()[0],
			format!("q{}", DEFAULT_QUERY_HISTORY_LIMIT + 24)
		);
	}

	#[test]
	fn dismissed_query_replaces_previous_dismissed_query_only() {
		let mut store = HistoryStore::new();
		assert!(!store.record_dismissed_query("   "));

		// Consecutive dismissed queries replace the newest entry instead of stacking.
		assert!(store.record_dismissed_query("first"));
		assert_eq!(store.queries(), &["first"]);
		assert!(!store.record_dismissed_query(" first "));
		assert!(store.record_dismissed_query("second"));
		assert_eq!(store.queries(), &["second"]);

		// Confirming a different query retains the previous entry and clears the dismissed flag.
		assert!(store.record_query("safari"));
		assert_eq!(store.queries(), &["safari", "second"]);

		// Dismissing the confirmed head is a no-op and keeps it protected.
		assert!(!store.record_dismissed_query("safari"));
		assert!(store.record_dismissed_query("draft1"));
		assert_eq!(store.queries(), &["draft1", "safari", "second"]);
		assert!(store.record_dismissed_query("draft2"));
		assert_eq!(store.queries(), &["draft2", "safari", "second"]);

		// Confirming the current dismissed head promotes it so later dismissals prepend instead of replacing.
		assert!(store.record_query("draft2"));
		assert!(!store.record_query("draft2"));
		assert!(store.record_dismissed_query("draft3"));
		assert_eq!(store.queries(), &["draft3", "draft2", "safari", "second"]);

		// Re-dismissing an already-retained query moves it to the front without making it replaceable.
		assert!(store.record_dismissed_query("safari"));
		assert_eq!(store.queries(), &["safari", "draft2", "second"]);
		assert!(store.record_dismissed_query("draft4"));
		assert_eq!(store.queries(), &["draft4", "safari", "draft2", "second"]);
	}

	#[test]
	fn dismissed_query_replacement_preserves_oldest_entry_at_limit() {
		let mut store = HistoryStore::new();
		for i in 0..(DEFAULT_QUERY_HISTORY_LIMIT - 1) {
			store.record_query(&format!("q{i}"));
		}
		assert!(store.record_dismissed_query("draft1"));
		assert_eq!(store.queries().len(), DEFAULT_QUERY_HISTORY_LIMIT);
		assert_eq!(store.queries().last().map(String::as_str), Some("q0"));

		assert!(store.record_dismissed_query("draft2"));
		assert_eq!(store.queries().len(), DEFAULT_QUERY_HISTORY_LIMIT);
		assert_eq!(store.queries()[0], "draft2");
		assert_eq!(store.queries().last().map(String::as_str), Some("q0"));
	}

	#[test]
	fn dismissed_query_events_apply_consistently() {
		let mut store = HistoryStore::new();
		store.apply_event(HistoryEvent::Query("safari".into()));
		store.apply_event(HistoryEvent::DismissedQuery("draft1".into()));
		assert_eq!(store.queries(), &["draft1", "safari"]);

		store.apply_event(HistoryEvent::DismissedQuery("draft2".into()));
		assert_eq!(store.queries(), &["draft2", "safari"]);

		store.apply_event(HistoryEvent::Query("draft2".into()));
		store.apply_event(HistoryEvent::DismissedQuery("draft3".into()));
		assert_eq!(store.queries(), &["draft3", "draft2", "safari"]);
	}

	#[test]
	fn recent_files_and_dict_entries_deduplicate_mru() {
		let mut store = HistoryStore::new();

		let file_a = RecentFile {
			title: "a.txt".into(),
			subtitle: Some("~/docs".into()),
			path: "/Users/dev/docs/a.txt".into(),
			is_dir: false,
			size_bytes: Some(10),
			modified_unix_secs: Some(100),
		};
		let file_b = RecentFile {
			title: "b.txt".into(),
			subtitle: Some("~/docs".into()),
			path: "/Users/dev/docs/b.txt".into(),
			is_dir: false,
			size_bytes: Some(20),
			modified_unix_secs: Some(200),
		};

		assert!(store.record_file(file_a.clone()));
		assert!(store.record_file(file_b.clone()));
		assert!(!store.record_file(file_b.clone()));
		assert!(store.record_file(file_a.clone()));
		assert_eq!(store.recent_files(), &[file_a, file_b]);

		let dict_a = DictEntry::plain("apple", "a fruit", None::<&str>);
		let dict_b = DictEntry::plain("banana", "a yellow fruit", None::<&str>);
		assert!(store.record_dict_entry(dict_a.clone()));
		assert!(store.record_dict_entry(dict_b.clone()));
		assert!(!store.record_dict_entry(dict_b.clone()));
		assert!(store.record_dict_entry(dict_a.clone()));
		assert_eq!(store.recent_dict_entries(), &[dict_a, dict_b]);
	}

	#[test]
	fn remove_recent_files_and_dict_entries_and_replay_events() {
		let mut store = HistoryStore::new();
		let file_a = RecentFile {
			title: "a.txt".into(),
			subtitle: Some("~/docs".into()),
			path: "/Users/dev/docs/a.txt".into(),
			is_dir: false,
			size_bytes: Some(10),
			modified_unix_secs: Some(100),
		};
		let file_b = RecentFile {
			title: "b.txt".into(),
			subtitle: Some("~/docs".into()),
			path: "/Users/dev/docs/b.txt".into(),
			is_dir: false,
			size_bytes: Some(20),
			modified_unix_secs: Some(200),
		};
		let dict_a = DictEntry::plain("apple", "a fruit", None::<&str>);
		let dict_b = DictEntry::plain("banana", "a yellow fruit", None::<&str>);

		store.apply_event(HistoryEvent::File(file_a.clone()));
		store.apply_event(HistoryEvent::File(file_b.clone()));
		store.apply_event(HistoryEvent::DictEntry(dict_a.clone()));
		store.apply_event(HistoryEvent::DictEntry(dict_b.clone()));

		assert!(store.contains_file(&file_a.path));
		assert!(store.contains_dict_entry("apple"));
		assert!(!store.remove_file("/Users/dev/docs/missing.txt"));
		assert!(!store.remove_dict_entry("missing"));

		store.apply_event(HistoryEvent::RemoveFile(file_a.path.clone()));
		assert!(!store.contains_file(&file_a.path));
		assert_eq!(store.recent_files(), &[file_b]);

		store.apply_event(HistoryEvent::RemoveDictEntry("apple".into()));
		assert!(!store.contains_dict_entry("apple"));
		assert_eq!(store.recent_dict_entries(), &[dict_b]);
	}
}
