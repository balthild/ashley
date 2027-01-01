//! Unified searchable item index and transparent frecency store.
//!
//! Applications, open windows, files, and commands share one index record
//! format carrying primary labels and bilingual aliases. Ranking uses an
//! explicit local frecency score with no opaque recommendations.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use ashley_match::{
	FIELD_WEIGHT_FULL, MatchConfig, MatchField, MatchProfile, Matcher, MultiFieldMatch, TextGraph,
};
use serde::{Deserialize, Serialize};

use crate::event::WindowFocusUpdate;
use crate::locale::{AliasLanguages, LocalizedAliases};

/// Category of an indexed launcher item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ItemKind {
	/// Installed application bundle or executable.
	App,
	/// Currently open application window.
	Window,
	/// File or directory on disk.
	File,
	/// Built-in launcher command (for example, opening settings).
	Command,
	/// OS system settings pane or sub-section.
	SystemSetting,
	/// Removable disk, external drive, or mounted disk image.
	Disk,
}

/// Desktop / virtual workspace placement metadata for an open window.
#[derive(Debug, Clone, PartialEq, Eq)]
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

/// Kind-specific metadata carried by an [`IndexRecord`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemPayload {
	/// Installed application metadata.
	App {
		/// Bundle identifier on macOS (or AppUserModelID on Windows), when available.
		bundle_id: Option<String>,
		/// Canonical filesystem path to the application bundle or executable.
		path: String,
	},
	/// Open OS window metadata.
	Window {
		/// OS-specific window identifier.
		window_id: u64,
		/// Owning application's display name.
		app_name: String,
		/// Owning process identifier.
		pid: u32,
		/// Optional desktop/Space placement metadata (`None` treats the window as
		/// always belonging to the current desktop, such as sticky "All Desktops"
		/// windows or platforms without virtual desktop grouping).
		space: Option<WindowSpace>,
	},
	/// Filesystem entry metadata.
	File {
		/// Canonical or display path on disk.
		path: String,
		/// Whether this entry is a directory.
		is_dir: bool,
		/// File size in bytes when known.
		size_bytes: Option<u64>,
		/// Last modification timestamp in Unix seconds when known.
		modified_unix_secs: Option<i64>,
	},
	/// Built-in launcher command metadata.
	Command {
		/// Stable command identifier handled by `ashley-core`.
		command_id: String,
	},
	/// OS system settings pane or sub-section metadata.
	SystemSetting {
		/// Deep-link URL (`x-apple.systempreferences:...` on macOS, `ms-settings:...` on Windows),
		/// when available.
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
		/// Human-readable device category label (for example, `"External Drive"`, `"Disk Image"`).
		kind_label: String,
		/// Volume capacity in bytes when known.
		size_bytes: Option<u64>,
	},
}

/// Unified record stored in [`SearchIndex`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexRecord {
	/// Stable unique identifier used for selection tracking and frecency storage.
	pub id: String,
	/// Item category.
	pub kind: ItemKind,
	/// Primary display label shown in the result list.
	pub title: String,
	/// Secondary metadata line (English app name, app name for a window, parent directory).
	pub subtitle: Option<String>,
	/// Additional searchable names (such as localized English/Chinese app names).
	pub aliases: Vec<String>,
	/// Opaque icon lookup key resolved by the native platform shell.
	pub icon_key: String,
	/// Actionable kind-specific payload.
	pub payload: ItemPayload,
}

/// Recorded usage history for one item in [`FrecencyStore`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrecencyEntry {
	/// Number of times the user confirmed this item.
	pub count: u32,
	/// Unix timestamp (seconds) of the most recent confirmation.
	pub last_used_secs: u64,
}

/// Persisted delta event for [`FrecencyStore`] journals.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FrecencyEvent {
	/// Records a user confirmation of `item_id` made under `query` at `now_secs`.
	Use {
		/// Confirmed item identifier.
		item_id: String,
		/// Raw or normalized query string active at confirmation time.
		#[serde(default, skip_serializing_if = "String::is_empty")]
		query: String,
		/// Unix timestamp in seconds when the selection occurred.
		now_secs: u64,
	},
	/// Clears all recorded global and per-query frecency data for `item_id`.
	ResetItem {
		/// Identifier of the item whose ranking history should be cleared.
		item_id: String,
	},
}

/// Transparent, deterministic local frecency store.
///
/// Scores depend solely on local confirmation count and elapsed time buckets
/// supplied by the caller (`now_secs`), so ranking stays explainable and
/// deterministic in tests. Non-empty search queries combine a bounded global
/// frecency bonus with a stronger query-aware affinity bonus (exact match or
/// shared prefix) so selections made under one query do not hijack unrelated
/// queries.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FrecencyStore {
	entries: HashMap<String, FrecencyEntry>,
	#[serde(skip_serializing_if = "HashMap::is_empty")]
	query_entries: HashMap<String, HashMap<String, FrecencyEntry>>,
}

const SECS_PER_HOUR: u64 = 3_600;
const SECS_PER_DAY: u64 = 86_400;
const SECS_PER_WEEK: u64 = 7 * SECS_PER_DAY;
const SECS_PER_MONTH: u64 = 30 * SECS_PER_DAY;

/// Upper bound on the global frecency bonus added to non-empty query match scores.
///
/// High enough that a frequently used item can overcome a moderate word-boundary
/// gap against an unused item on a new query, while staying below typical
/// two-character prefix-vs-mid-word gaps and exact query-affinity bonuses.
const MAX_GLOBAL_QUERY_BONUS: u32 = 24;

/// Upper bound on the affinity bonus when the current query exactly matches a
/// recorded query for the candidate item.
const MAX_EXACT_QUERY_AFFINITY_BONUS: u32 = 48;

/// Upper bound on the affinity bonus when the current query shares a prefix
/// relationship with a recorded query for the candidate item.
const MAX_PREFIX_QUERY_AFFINITY_BONUS: u32 = 24;

/// Minimum character length required on both sides before prefix affinity
/// applies, avoiding noisy cross-talk from single-character queries.
const MIN_PREFIX_AFFINITY_CHARS: usize = 2;

/// Maximum UTF-8 byte length of a normalized query recorded for query affinity.
const MAX_RECORDED_QUERY_BYTES: usize = 64;

/// Maximum distinct queries retained per item in [`FrecencyStore`].
const MAX_QUERIES_PER_ITEM: usize = 16;

/// Retention caps per item category so high-churn items (`file:`, `win:`) cannot
/// evict long-lived default-mode items (`app:`, `setting:`, `cmd:`) or grow
/// `FrecencyStore` without bound.
const MAX_APP_FRECENCY_ITEMS: usize = 500;
const MAX_SYSTEM_SETTING_FRECENCY_ITEMS: usize = 150;
const MAX_COMMAND_FRECENCY_ITEMS: usize = 50;
const MAX_FILE_FRECENCY_ITEMS: usize = 250;
const MAX_WINDOW_FRECENCY_ITEMS: usize = 64;
const MAX_DISK_FRECENCY_ITEMS: usize = 32;

/// Category bucket inferred from an [`IndexRecord::id`] prefix for independent
/// frecency retention limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrecencyBucket {
	/// Installed applications (`app:` and legacy unprefixed IDs).
	App,
	/// OS system settings panes and sub-sections (`setting:`).
	SystemSetting,
	/// Built-in launcher commands (`cmd:`).
	Command,
	/// Files and directories (`file:`).
	File,
	/// Ephemeral open windows (`win:`).
	Window,
	/// Removable drives and disk images (`disk:`).
	Disk,
}

impl FrecencyBucket {
	fn from_item_id(item_id: &str) -> Self {
		if item_id.starts_with("file:") {
			Self::File
		} else if item_id.starts_with("win:") {
			Self::Window
		} else if item_id.starts_with("setting:") {
			Self::SystemSetting
		} else if item_id.starts_with("cmd:") {
			Self::Command
		} else if item_id.starts_with("disk:") {
			Self::Disk
		} else {
			Self::App
		}
	}

	const fn max_items(self) -> usize {
		match self {
			Self::App => MAX_APP_FRECENCY_ITEMS,
			Self::SystemSetting => MAX_SYSTEM_SETTING_FRECENCY_ITEMS,
			Self::Command => MAX_COMMAND_FRECENCY_ITEMS,
			Self::File => MAX_FILE_FRECENCY_ITEMS,
			Self::Window => MAX_WINDOW_FRECENCY_ITEMS,
			Self::Disk => MAX_DISK_FRECENCY_ITEMS,
		}
	}
}

impl FrecencyStore {
	/// Creates an empty frecency store.
	pub fn new() -> Self {
		Self::default()
	}

	/// Applies a persisted [`FrecencyEvent`] to this store.
	pub fn apply_event(&mut self, event: FrecencyEvent) {
		match event {
			FrecencyEvent::Use {
				item_id,
				query,
				now_secs,
			} => self.record_use_for_query(&item_id, &query, now_secs),
			FrecencyEvent::ResetItem { item_id } => {
				let _ = self.reset_item(&item_id);
			}
		}
	}

	/// Clears all global and per-query frecency records for `item_id`.
	///
	/// Returns `true` when any stored data was removed, or `false` when `item_id`
	/// had no recorded usage history.
	pub fn reset_item(&mut self, item_id: &str) -> bool {
		let removed_global = self.entries.remove(item_id).is_some();
		let removed_queries = self.query_entries.remove(item_id).is_some();
		removed_global || removed_queries
	}

	/// Records a global user confirmation of `item_id` at `now_secs`.
	pub fn record_use(&mut self, item_id: &str, now_secs: u64) {
		record_entry(&mut self.entries, item_id, now_secs);
		self.enforce_entry_cap(FrecencyBucket::from_item_id(item_id), item_id, now_secs);
	}

	/// Records a user confirmation of `item_id` made under `query` at `now_secs`.
	///
	/// Always updates the global usage count. When `query` is non-empty after
	/// normalization (and within the stored length cap), also records per-query
	/// affinity for `(item_id, normalized_query)`.
	pub fn record_use_for_query(&mut self, item_id: &str, query: &str, now_secs: u64) {
		self.record_use(item_id, now_secs);

		let normalized = normalize_frecency_query(query);
		if normalized.is_empty() || normalized.len() > MAX_RECORDED_QUERY_BYTES {
			return;
		}

		let per_item = self.query_entries.entry(item_id.to_owned()).or_default();
		record_entry(per_item, &normalized, now_secs);

		if per_item.len() > MAX_QUERIES_PER_ITEM
			&& let Some(victim) = per_item
				.iter()
				.filter(|(q, _)| q.as_str() != normalized.as_str())
				.min_by(|(qa, ea), (qb, eb)| {
					entry_raw_score(**ea, now_secs)
						.cmp(&entry_raw_score(**eb, now_secs))
						.then_with(|| ea.last_used_secs.cmp(&eb.last_used_secs))
						.then_with(|| ea.count.cmp(&eb.count))
						.then_with(|| qa.cmp(qb))
				})
				.map(|(q, _)| q.clone())
		{
			per_item.remove(&victim);
		}

		self.enforce_query_item_cap(FrecencyBucket::from_item_id(item_id), item_id, now_secs);
	}

	fn enforce_entry_cap(&mut self, bucket: FrecencyBucket, keep_id: &str, now_secs: u64) {
		let cap = bucket.max_items();
		let mut count = self
			.entries
			.keys()
			.filter(|id| FrecencyBucket::from_item_id(id) == bucket)
			.count();

		while count > cap {
			let Some(victim) = self
				.entries
				.iter()
				.filter(|(id, _)| id.as_str() != keep_id && FrecencyBucket::from_item_id(id) == bucket)
				.min_by(|(id_a, ea), (id_b, eb)| {
					entry_raw_score(**ea, now_secs)
						.cmp(&entry_raw_score(**eb, now_secs))
						.then_with(|| ea.last_used_secs.cmp(&eb.last_used_secs))
						.then_with(|| ea.count.cmp(&eb.count))
						.then_with(|| id_a.cmp(id_b))
				})
				.map(|(id, _)| id.clone())
			else {
				break;
			};
			self.entries.remove(&victim);
			self.query_entries.remove(&victim);
			count -= 1;
		}
	}

	fn enforce_query_item_cap(&mut self, bucket: FrecencyBucket, keep_id: &str, now_secs: u64) {
		let cap = bucket.max_items();
		let mut count = self
			.query_entries
			.keys()
			.filter(|id| FrecencyBucket::from_item_id(id) == bucket)
			.count();

		while count > cap {
			let Some(victim) = self
				.query_entries
				.iter()
				.filter(|(id, _)| id.as_str() != keep_id && FrecencyBucket::from_item_id(id) == bucket)
				.min_by(|(id_a, queries_a), (id_b, queries_b)| {
					item_query_summary(queries_a, now_secs)
						.cmp(&item_query_summary(queries_b, now_secs))
						.then_with(|| id_a.cmp(id_b))
				})
				.map(|(id, _)| id.clone())
			else {
				break;
			};
			self.query_entries.remove(&victim);
			count -= 1;
		}
	}

	/// Returns the stored global usage record for `item_id`, if any.
	pub fn get(&self, item_id: &str) -> Option<FrecencyEntry> {
		self.entries.get(item_id).copied()
	}

	/// Returns the stored query-specific usage record for `(item_id, query)`, if any.
	pub fn get_for_query(&self, item_id: &str, query: &str) -> Option<FrecencyEntry> {
		let normalized = normalize_frecency_query(query);
		if normalized.is_empty() {
			return None;
		}
		self
			.query_entries
			.get(item_id)
			.and_then(|per_item| per_item.get(&normalized))
			.copied()
	}

	/// Computes the raw transparent global frecency score at `now_secs`.
	///
	/// Formula: `recency_bucket_weight * count`, where buckets are:
	/// - `< 1 hour`: 100
	/// - `< 1 day`: 70
	/// - `< 1 week`: 40
	/// - `< 1 month`: 20
	/// - older: 10
	pub fn score(&self, item_id: &str, now_secs: u64) -> u32 {
		let Some(entry) = self.entries.get(item_id) else {
			return 0;
		};
		entry_raw_score(*entry, now_secs)
	}

	/// Computes the bounded bonus added to non-empty query match scores.
	///
	/// Combines a small global frecency bonus with a stronger query-affinity
	/// bonus derived from exact matches or shared prefixes against queries
	/// previously used to select `item_id`.
	pub fn query_bonus(&self, item_id: &str, query: &str, now_secs: u64) -> u32 {
		let normalized = normalize_frecency_query(query);
		let q_chars = normalized.chars().count();
		self.query_bonus_normalized(item_id, &normalized, q_chars, now_secs)
	}

	fn query_bonus_normalized(
		&self,
		item_id: &str,
		normalized: &str,
		q_chars: usize,
		now_secs: u64,
	) -> u32 {
		let global = global_query_bonus(self.score(item_id, now_secs));
		if normalized.is_empty() {
			return global;
		}
		let Some(per_item) = self.query_entries.get(item_id) else {
			return global;
		};

		let mut best_affinity = 0u32;

		for (recorded_query, entry) in per_item {
			let raw = entry_raw_score(*entry, now_secs);
			if raw == 0 {
				continue;
			}
			if recorded_query == normalized {
				best_affinity = best_affinity.max(exact_affinity_bonus(raw));
				continue;
			}

			let rec_chars = recorded_query.chars().count();
			let shorter = q_chars.min(rec_chars);
			if shorter >= MIN_PREFIX_AFFINITY_CHARS
				&& (recorded_query.starts_with(normalized)
					|| normalized.starts_with(recorded_query.as_str()))
			{
				let longer = q_chars.max(rec_chars) as u64;
				let scaled_raw =
					((u64::from(raw) * shorter as u64) / longer).min(u64::from(u32::MAX)) as u32;
				best_affinity = best_affinity.max(prefix_affinity_bonus(scaled_raw));
			}
		}

		global.saturating_add(best_affinity)
	}
}

fn record_entry(map: &mut HashMap<String, FrecencyEntry>, key: &str, now_secs: u64) {
	let entry = map.entry(key.to_owned()).or_insert(FrecencyEntry {
		count: 0,
		last_used_secs: now_secs,
	});
	entry.count = entry.count.saturating_add(1);
	entry.last_used_secs = entry.last_used_secs.max(now_secs);
}

fn entry_raw_score(entry: FrecencyEntry, now_secs: u64) -> u32 {
	let age = now_secs.saturating_sub(entry.last_used_secs);
	let bucket_weight: u32 = if age < SECS_PER_HOUR {
		100
	} else if age < SECS_PER_DAY {
		70
	} else if age < SECS_PER_WEEK {
		40
	} else if age < SECS_PER_MONTH {
		20
	} else {
		10
	};
	bucket_weight.saturating_mul(entry.count)
}

fn global_query_bonus(raw: u32) -> u32 {
	if raw == 0 {
		return 0;
	}
	(raw / 25).saturating_add(4).min(MAX_GLOBAL_QUERY_BONUS)
}

fn exact_affinity_bonus(raw: u32) -> u32 {
	if raw == 0 {
		return 0;
	}
	(raw / 20)
		.saturating_add(12)
		.min(MAX_EXACT_QUERY_AFFINITY_BONUS)
}

fn prefix_affinity_bonus(scaled_raw: u32) -> u32 {
	if scaled_raw == 0 {
		return 0;
	}
	(scaled_raw / 25)
		.saturating_add(4)
		.min(MAX_PREFIX_QUERY_AFFINITY_BONUS)
}

fn item_query_summary(queries: &HashMap<String, FrecencyEntry>, now_secs: u64) -> (u32, u64) {
	let mut max_raw = 0u32;
	let mut max_last_used = 0u64;
	for entry in queries.values() {
		max_raw = max_raw.max(entry_raw_score(*entry, now_secs));
		max_last_used = max_last_used.max(entry.last_used_secs);
	}
	(max_raw, max_last_used)
}

fn normalize_frecency_query(query: &str) -> String {
	let mut out = String::with_capacity(query.len());
	let mut prev_space = true;
	for ch in query.chars() {
		if ch.is_whitespace() {
			if !prev_space {
				out.push(' ');
				prev_space = true;
			}
		} else {
			for lower in ch.to_lowercase() {
				out.push(lower);
			}
			prev_space = false;
		}
	}
	if out.ends_with(' ') {
		out.pop();
	}
	out
}

/// Compiled entry pairing an [`IndexRecord`] with prebuilt pinyin [`TextGraph`]s.
#[derive(Debug, Clone)]
struct CompiledRecord {
	record: IndexRecord,
	/// Index 0 corresponds to `record.title`, subsequent entries to `record.aliases`.
	alias_graphs: Vec<TextGraph>,
}

impl CompiledRecord {
	fn compile(record: IndexRecord) -> Self {
		let mut alias_graphs = Vec::with_capacity(1 + record.aliases.len());
		alias_graphs.push(TextGraph::new(&record.title));
		for alias in &record.aliases {
			alias_graphs.push(TextGraph::new(alias));
		}
		Self {
			record,
			alias_graphs,
		}
	}
}

/// Controls which item groups appear in default mode when the search query is empty.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmptyQueryOptions {
	/// Include currently open windows.
	pub show_windows: bool,
	/// Include recently used apps and commands.
	pub show_recent: bool,
}

impl Default for EmptyQueryOptions {
	fn default() -> Self {
		Self {
			show_windows: true,
			show_recent: true,
		}
	}
}

/// Ranked search hit produced by [`SearchIndex::search`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
	/// Matched index record.
	pub record: IndexRecord,
	/// Combined match + frecency score.
	pub score: u32,
	/// Highlight spans on `record.title` when the primary title won or highlighted the same characters as the winning alias.
	pub title_spans: Vec<Range<usize>>,
	/// Secondary alias text that matched when it outscored the primary title with different highlighted characters.
	pub matched_alias: Option<String>,
	/// Highlight spans on `matched_alias` when a secondary alias is shown; empty otherwise.
	pub alias_spans: Vec<Range<usize>>,
}

/// Maximum distinct window IDs retained in [`SearchIndex`]'s in-memory MRU focus list.
const MAX_WINDOW_MRU_ENTRIES: usize = 256;

/// In-memory searchable index of applications, system settings, open windows,
/// removable disks, and built-in commands.
#[derive(Debug, Default)]
pub struct SearchIndex {
	apps: Vec<CompiledRecord>,
	system_settings: Vec<CompiledRecord>,
	windows: Vec<CompiledRecord>,
	/// Observed window focus history ordered most-recently-focused first.
	window_mru: Vec<u64>,
	/// Uncached window IDs observed via `record_window_focus` since the last full
	/// `set_windows` refresh, eligible for fast-snapshot backfill before AX completes.
	pending_mru_window_ids: HashSet<u64>,
	/// Currently focused OS window identifier, or `None` when no standard user
	/// window holds focus (for example, the macOS Finder Desktop).
	focused_window_id: Option<u64>,
	disks: Vec<CompiledRecord>,
	commands: Vec<CompiledRecord>,
}

impl SearchIndex {
	/// Creates a new index seeded with built-in commands.
	pub fn new() -> Self {
		let mut index = Self::default();
		index.set_commands(default_commands());
		index
	}

	/// Replaces the indexed application list.
	pub fn set_apps(&mut self, items: Vec<IndexRecord>) {
		self.apps = items.into_iter().map(CompiledRecord::compile).collect();
	}

	/// Replaces the indexed OS system settings list.
	pub fn set_system_settings(&mut self, items: Vec<IndexRecord>) {
		self.system_settings = items.into_iter().map(CompiledRecord::compile).collect();
	}

	/// Replaces the live open-window list, preserving the platform-supplied order
	/// (such as front-to-back WindowServer z-order) as the fallback for windows
	/// not yet observed in MRU focus history.
	pub fn set_windows(&mut self, items: Vec<IndexRecord>) {
		self.windows = items.into_iter().map(CompiledRecord::compile).collect();
		self.pending_mru_window_ids.clear();
	}

	/// Returns the currently focused OS window identifier, or `None` when no
	/// standard user window holds focus.
	pub fn focused_window_id(&self) -> Option<u64> {
		self.focused_window_id
	}

	/// Returns MRU window identifiers newly observed since the last full
	/// [`Self::set_windows`] refresh that are not yet present in the cached
	/// open-window list (for example, a newly opened window whose focus
	/// notification arrived before full AX enumeration completed).
	///
	/// Historical MRU entries already excluded by a completed full refresh (such
	/// as windows ordered out to the menu bar or living on another Space) are not
	/// returned, preventing fast snapshots from briefly resurrecting them.
	pub fn uncached_mru_window_ids(&self) -> Vec<u64> {
		if self.pending_mru_window_ids.is_empty() {
			return Vec::new();
		}
		let cached: HashSet<u64> = self.windows.iter().filter_map(record_window_id).collect();
		self
			.window_mru
			.iter()
			.copied()
			.filter(|id| self.pending_mru_window_ids.contains(id) && !cached.contains(id))
			.collect()
	}

	/// Records the currently focused OS window (or `None` when focus moved off
	/// standard user windows, such as onto the macOS Finder Desktop).
	///
	/// Returns `true` when either the active focused window or the MRU order changed.
	pub fn record_window_focus(&mut self, window_id: Option<u64>) -> bool {
		let mut changed = self.focused_window_id != window_id;
		self.focused_window_id = window_id;
		if let Some(wid) = window_id {
			if !self
				.windows
				.iter()
				.any(|entry| record_window_id(entry) == Some(wid))
			{
				self.pending_mru_window_ids.insert(wid);
			}
			match self.window_mru.iter().position(|&id| id == wid) {
				Some(0) => {}
				Some(pos) => {
					self.window_mru.remove(pos);
					self.window_mru.insert(0, wid);
					changed = true;
				}
				None => {
					self.window_mru.insert(0, wid);
					if self.window_mru.len() > MAX_WINDOW_MRU_ENTRIES {
						self.window_mru.truncate(MAX_WINDOW_MRU_ENTRIES);
					}
					changed = true;
				}
			}
		}
		changed
	}

	/// Replaces the live mounted removable-disk list.
	pub fn set_disks(&mut self, items: Vec<IndexRecord>) {
		self.disks = items.into_iter().map(CompiledRecord::compile).collect();
	}

	/// Returns `true` when at least one removable/ejectable disk is currently indexed.
	pub fn has_disks(&self) -> bool {
		!self.disks.is_empty()
	}

	/// Removes cached windows whose `window_id` is absent from `live_window_ids`.
	///
	/// May reorder `live_window_ids` in place to binary-search without allocating
	/// a `HashSet`. Returns `true` when at least one cached window was removed.
	pub fn prune_windows(&mut self, live_window_ids: &mut [u64]) -> bool {
		if self.windows.is_empty() {
			return false;
		}
		let before = self.windows.len();
		if live_window_ids.is_empty() {
			self
				.windows
				.retain(|entry| !matches!(entry.record.payload, ItemPayload::Window { .. }));
			return self.windows.len() != before;
		}

		if self.windows.len() <= 8 || live_window_ids.len() <= 64 {
			self.windows.retain(|entry| match &entry.record.payload {
				ItemPayload::Window { window_id, .. } => live_window_ids.contains(window_id),
				_ => true,
			});
		} else {
			live_window_ids.sort_unstable();
			self.windows.retain(|entry| match &entry.record.payload {
				ItemPayload::Window { window_id, .. } => live_window_ids.binary_search(window_id).is_ok(),
				_ => true,
			});
		}
		self.windows.len() != before
	}

	/// Reconciles cached open windows against a fast WindowServer snapshot.
	///
	/// Prunes closed windows absent from `live_window_ids`, refreshes cached
	/// `WindowSpace::is_current` flags against `active_space_ids`, preserves
	/// already-cached records (retaining their AX titles and bilingual aliases),
	/// inserts newly opened windows from `candidate_windows` that are not yet
	/// cached, and applies `focus_update`.
	pub fn sync_windows_fast(
		&mut self,
		live_window_ids: &mut [u64],
		candidate_windows: Vec<IndexRecord>,
		focus_update: WindowFocusUpdate,
		active_space_ids: &[u64],
	) -> bool {
		let mut changed = self.prune_windows(live_window_ids);

		if !active_space_ids.is_empty() {
			for entry in &mut self.windows {
				if let ItemPayload::Window {
					space: Some(space), ..
				} = &mut entry.record.payload
				{
					let now_current = active_space_ids.contains(&space.id);
					if space.is_current != now_current {
						space.is_current = now_current;
						changed = true;
					}
				}
			}
		}

		if !candidate_windows.is_empty() {
			let mut newly_added = Vec::new();
			for record in candidate_windows {
				let ItemPayload::Window { window_id, .. } = record.payload else {
					continue;
				};
				let already_present = self
					.windows
					.iter()
					.chain(newly_added.iter())
					.any(|entry| record_window_id(entry) == Some(window_id));
				if !already_present {
					newly_added.push(CompiledRecord::compile(record));
				}
			}
			if !newly_added.is_empty() {
				newly_added.append(&mut self.windows);
				self.windows = newly_added;
				changed = true;
			}
		}

		match focus_update {
			WindowFocusUpdate::Unchanged => {}
			WindowFocusUpdate::None => {
				changed |= self.record_window_focus(None);
			}
			WindowFocusUpdate::Window(window_id) => {
				changed |= self.record_window_focus(Some(window_id));
			}
		}

		changed
	}

	/// Replaces the built-in command list.
	pub fn set_commands(&mut self, items: Vec<IndexRecord>) {
		self.commands = items.into_iter().map(CompiledRecord::compile).collect();
	}

	/// Searches apps and commands for `query`, ranked by match score and frecency.
	///
	/// Open windows are excluded from typed default-mode queries (use
	/// [`Self::search_windows`] for window switching mode). When `query` is empty,
	/// returns open windows and/or recently used items according to `empty_query`.
	pub fn search(
		&self,
		query: &str,
		match_config: MatchConfig,
		frecency: &FrecencyStore,
		now_secs: u64,
		limit: usize,
		empty_query: EmptyQueryOptions,
	) -> Vec<SearchHit> {
		if limit == 0 {
			return Vec::new();
		}

		let trimmed = query.trim();
		if trimmed.is_empty() {
			return self.empty_query_results(frecency, now_secs, limit, empty_query);
		}

		let mut matcher = Matcher::new(match_config);
		let normalized_query = normalize_frecency_query(trimmed);
		let normalized_query_chars = normalized_query.chars().count();
		let mut candidates = Vec::new();

		for entry in self
			.apps
			.iter()
			.chain(&self.system_settings)
			.chain(&self.commands)
		{
			if let Some(candidate) = score_compiled_record(
				&mut matcher,
				trimmed,
				&normalized_query,
				normalized_query_chars,
				entry,
				frecency,
				now_secs,
			) {
				candidates.push(candidate);
			}
		}

		candidates.sort_by(|a, b| {
			b.score
				.cmp(&a.score)
				.then_with(|| kind_tie_priority(a.record.kind).cmp(&kind_tie_priority(b.record.kind)))
				.then_with(|| a.record.title.cmp(&b.record.title))
				.then_with(|| a.record.id.cmp(&b.record.id))
		});
		candidates.truncate(limit);
		candidates
			.into_iter()
			.map(ScoredCandidate::into_hit)
			.collect()
	}

	/// Searches open windows for `query`, grouped by desktop (current desktop
	/// first, followed by other desktops in Mission Control order).
	///
	/// When `query` is empty, orders each group by observed focus MRU (with
	/// platform-supplied z-order as fallback for unobserved windows). When
	/// `query` is non-empty, ranks hits within each group by match score plus
	/// query-aware frecency and hides groups with zero matches.
	pub fn search_windows(
		&self,
		query: &str,
		match_config: MatchConfig,
		frecency: &FrecencyStore,
		now_secs: u64,
		limit: usize,
	) -> Vec<SearchHit> {
		if limit == 0 {
			return Vec::new();
		}
		let trimmed = query.trim();
		if trimmed.is_empty() {
			return self.ordered_windows_for_empty_query(limit);
		}
		let mut matcher = Matcher::new(match_config);
		let normalized_query = normalize_frecency_query(trimmed);
		let normalized_query_chars = normalized_query.chars().count();
		let mut candidates = Vec::new();

		for entry in &self.windows {
			if let Some(candidate) = score_compiled_record(
				&mut matcher,
				trimmed,
				&normalized_query,
				normalized_query_chars,
				entry,
				frecency,
				now_secs,
			) {
				candidates.push(candidate);
			}
		}

		candidates.sort_by(|a, b| {
			window_space_sort_key(&a.record.payload)
				.cmp(&window_space_sort_key(&b.record.payload))
				.then_with(|| b.score.cmp(&a.score))
				.then_with(|| a.record.title.cmp(&b.record.title))
				.then_with(|| a.record.id.cmp(&b.record.id))
		});
		candidates.truncate(limit);
		candidates
			.into_iter()
			.map(ScoredCandidate::into_hit)
			.collect()
	}

	/// Searches mounted removable disks for `query`, ranked by match score and frecency.
	///
	/// When `query` is empty, returns all removable disks ordered by frecency and title.
	pub fn search_disks(
		&self,
		query: &str,
		match_config: MatchConfig,
		frecency: &FrecencyStore,
		now_secs: u64,
		limit: usize,
	) -> Vec<SearchHit> {
		search_compiled_slice(&self.disks, query, match_config, frecency, now_secs, limit)
	}

	/// Ranks an externally supplied list of file records for `query` using the path profile.
	///
	/// Single-term queries match only the entry name (and explicit aliases) so folder
	/// names do not flood results with every descendant file. Multi-term queries also
	/// include the shortened parent directory at a lower weight (`FILE_DIR_FIELD_WEIGHT`)
	/// so queries like `"2026 report"` can combine folder and filename terms while still
	/// ranking filename hits first.
	pub fn rank_files(
		query: &str,
		files: &[IndexRecord],
		mut match_config: MatchConfig,
		frecency: &FrecencyStore,
		now_secs: u64,
		limit: usize,
	) -> Vec<SearchHit> {
		if limit == 0 {
			return Vec::new();
		}
		match_config.profile = MatchProfile::Path;
		let trimmed = query.trim();
		let mut candidates = Vec::new();

		if trimmed.is_empty() {
			for record in files {
				candidates.push(ScoredCandidate {
					record,
					score: frecency.score(&record.id, now_secs),
					title_spans: Vec::new(),
					matched_alias: None,
					alias_spans: Vec::new(),
				});
			}
		} else {
			let mut matcher = Matcher::new(match_config);
			let normalized_query = normalize_frecency_query(trimmed);
			let normalized_query_chars = normalized_query.chars().count();
			let include_dir_field = trimmed.split_whitespace().nth(1).is_some();
			for record in files {
				if let Some(candidate) = score_file_record(
					&mut matcher,
					trimmed,
					&normalized_query,
					normalized_query_chars,
					record,
					include_dir_field,
					frecency,
					now_secs,
				) {
					candidates.push(candidate);
				}
			}
		}

		candidates.sort_by(|a, b| {
			b.score
				.cmp(&a.score)
				.then_with(|| a.record.title.cmp(&b.record.title))
				.then_with(|| a.record.id.cmp(&b.record.id))
		});
		candidates.truncate(limit);
		candidates
			.into_iter()
			.map(ScoredCandidate::into_hit)
			.collect()
	}

	fn ordered_windows_for_empty_query(&self, limit: usize) -> Vec<SearchHit> {
		if limit == 0 || self.windows.is_empty() {
			return Vec::new();
		}

		let mut ordered: Vec<(Option<usize>, usize, &CompiledRecord)> = self
			.windows
			.iter()
			.enumerate()
			.map(|(platform_idx, entry)| {
				let mru_rank =
					record_window_id(entry).and_then(|wid| self.window_mru.iter().position(|&id| id == wid));
				(mru_rank, platform_idx, entry)
			})
			.collect();

		ordered.sort_by_key(|(mru_rank, platform_idx, entry)| {
			(
				window_space_sort_key(&entry.record.payload),
				mru_rank.is_none(),
				mru_rank.unwrap_or(usize::MAX),
				*platform_idx,
			)
		});

		ordered
			.into_iter()
			.take(limit)
			.map(|(_, _, entry)| SearchHit {
				record: entry.record.clone(),
				score: 0,
				title_spans: Vec::new(),
				matched_alias: None,
				alias_spans: Vec::new(),
			})
			.collect()
	}

	fn empty_query_results(
		&self,
		frecency: &FrecencyStore,
		now_secs: u64,
		limit: usize,
		options: EmptyQueryOptions,
	) -> Vec<SearchHit> {
		if !options.show_windows && !options.show_recent {
			return Vec::new();
		}

		// Open windows surface first on an empty prompt for instant window switching.
		let mut hits = if options.show_windows {
			self.ordered_windows_for_empty_query(limit)
		} else {
			Vec::new()
		};

		if options.show_recent && hits.len() < limit {
			let mut recent: Vec<(u32, &IndexRecord)> = Vec::new();
			for entry in self
				.apps
				.iter()
				.chain(&self.system_settings)
				.chain(&self.commands)
			{
				let frec = frecency.score(&entry.record.id, now_secs);
				if frec > 0 {
					recent.push((frec, &entry.record));
				}
			}

			recent.sort_by(|a, b| {
				b.0
					.cmp(&a.0)
					.then_with(|| a.1.title.cmp(&b.1.title))
					.then_with(|| a.1.id.cmp(&b.1.id))
			});
			recent.truncate(limit - hits.len());
			hits.extend(recent.into_iter().map(|(score, record)| SearchHit {
				record: record.clone(),
				score,
				title_spans: Vec::new(),
				matched_alias: None,
				alias_spans: Vec::new(),
			}));
		}

		hits
	}
}

struct ScoredCandidate<'a> {
	record: &'a IndexRecord,
	score: u32,
	title_spans: Vec<Range<usize>>,
	matched_alias: Option<&'a str>,
	alias_spans: Vec<Range<usize>>,
}

impl ScoredCandidate<'_> {
	fn into_hit(self) -> SearchHit {
		SearchHit {
			record: self.record.clone(),
			score: self.score,
			title_spans: self.title_spans,
			matched_alias: self.matched_alias.map(str::to_owned),
			alias_spans: self.alias_spans,
		}
	}
}

fn record_window_id(entry: &CompiledRecord) -> Option<u64> {
	match &entry.record.payload {
		ItemPayload::Window { window_id, .. } => Some(*window_id),
		_ => None,
	}
}

fn window_space_sort_key(payload: &ItemPayload) -> (u8, u32, u64) {
	match payload {
		ItemPayload::Window {
			space: Some(space), ..
		} if !space.is_current => (1, space.order, space.id),
		_ => (0, 0, 0),
	}
}

fn search_compiled_slice(
	entries: &[CompiledRecord],
	query: &str,
	match_config: MatchConfig,
	frecency: &FrecencyStore,
	now_secs: u64,
	limit: usize,
) -> Vec<SearchHit> {
	if limit == 0 {
		return Vec::new();
	}

	let trimmed = query.trim();
	let mut candidates = Vec::new();

	if trimmed.is_empty() {
		for entry in entries {
			candidates.push(ScoredCandidate {
				record: &entry.record,
				score: frecency.score(&entry.record.id, now_secs),
				title_spans: Vec::new(),
				matched_alias: None,
				alias_spans: Vec::new(),
			});
		}
	} else {
		let mut matcher = Matcher::new(match_config);
		let normalized_query = normalize_frecency_query(trimmed);
		let normalized_query_chars = normalized_query.chars().count();
		for entry in entries {
			if let Some(candidate) = score_compiled_record(
				&mut matcher,
				trimmed,
				&normalized_query,
				normalized_query_chars,
				entry,
				frecency,
				now_secs,
			) {
				candidates.push(candidate);
			}
		}
	}

	candidates.sort_by(|a, b| {
		b.score
			.cmp(&a.score)
			.then_with(|| a.record.title.cmp(&b.record.title))
			.then_with(|| a.record.id.cmp(&b.record.id))
	});
	candidates.truncate(limit);
	candidates
		.into_iter()
		.map(ScoredCandidate::into_hit)
		.collect()
}

/// Relative score weight (in percent) applied to parent directory paths during
/// multi-term file search so filename matches consistently outrank folder-only hits.
const FILE_DIR_FIELD_WEIGHT: u32 = 55;

fn searchable_file_dir(record: &IndexRecord) -> Option<&str> {
	let raw = record.subtitle.as_deref()?.trim();
	if raw.is_empty() || raw == "~" || raw == "/" {
		return None;
	}
	let stripped = raw
		.strip_prefix("~/")
		.or_else(|| raw.strip_prefix("~\\"))
		.unwrap_or_else(|| raw.trim_start_matches(['/', '\\']));
	(!stripped.is_empty()).then_some(stripped)
}

fn score_compiled_record<'a>(
	matcher: &mut Matcher,
	query: &str,
	normalized_query: &str,
	normalized_query_chars: usize,
	compiled: &'a CompiledRecord,
	frecency: &FrecencyStore,
	now_secs: u64,
) -> Option<ScoredCandidate<'a>> {
	let record = &compiled.record;
	let mut fields = Vec::with_capacity(1 + record.aliases.len());
	fields.push(MatchField {
		text: record.title.as_str(),
		graph: Some(&compiled.alias_graphs[0]),
		weight: FIELD_WEIGHT_FULL,
	});
	for (idx, alias) in record.aliases.iter().enumerate() {
		fields.push(MatchField {
			text: alias.as_str(),
			graph: Some(&compiled.alias_graphs[idx + 1]),
			weight: FIELD_WEIGHT_FULL,
		});
	}

	let matched = matcher.match_fields(query, &fields)?;
	Some(build_scored_candidate(
		record,
		normalized_query,
		normalized_query_chars,
		frecency,
		now_secs,
		matched,
	))
}

#[allow(clippy::too_many_arguments)]
fn score_file_record<'a>(
	matcher: &mut Matcher,
	query: &str,
	normalized_query: &str,
	normalized_query_chars: usize,
	record: &'a IndexRecord,
	include_dir_field: bool,
	frecency: &FrecencyStore,
	now_secs: u64,
) -> Option<ScoredCandidate<'a>> {
	let extra_dir = include_dir_field
		.then(|| searchable_file_dir(record))
		.flatten();
	let mut fields = Vec::with_capacity(1 + record.aliases.len() + usize::from(extra_dir.is_some()));
	fields.push(MatchField {
		text: record.title.as_str(),
		graph: None,
		weight: FIELD_WEIGHT_FULL,
	});
	for alias in &record.aliases {
		fields.push(MatchField {
			text: alias.as_str(),
			graph: None,
			weight: FIELD_WEIGHT_FULL,
		});
	}
	if let Some(dir_text) = extra_dir {
		fields.push(MatchField {
			text: dir_text,
			graph: None,
			weight: FILE_DIR_FIELD_WEIGHT,
		});
	}

	let matched = matcher.match_fields(query, &fields)?;
	Some(build_scored_candidate(
		record,
		normalized_query,
		normalized_query_chars,
		frecency,
		now_secs,
		matched,
	))
}

fn build_scored_candidate<'a>(
	record: &'a IndexRecord,
	normalized_query: &str,
	normalized_query_chars: usize,
	frecency: &FrecencyStore,
	now_secs: u64,
	matched: MultiFieldMatch,
) -> ScoredCandidate<'a> {
	let bonus = frecency.query_bonus_normalized(
		&record.id,
		normalized_query,
		normalized_query_chars,
		now_secs,
	);
	let alias_count = record.aliases.len();

	let (title_spans, matched_alias, alias_spans) =
		if let Some(single_idx) = matched.single_field_index {
			let best_spans = matched
				.fields
				.into_iter()
				.next()
				.map(|f| f.spans)
				.unwrap_or_default();
			if single_idx == 0 {
				(best_spans, None, Vec::new())
			} else if single_idx <= alias_count {
				let alias_text = record.aliases[single_idx - 1].as_str();
				if let Some(p_spans) = matched.primary_full_spans
					&& highlights_match_same_text(&record.title, &p_spans, alias_text, &best_spans)
				{
					(p_spans, None, Vec::new())
				} else {
					(Vec::new(), Some(alias_text), best_spans)
				}
			} else {
				// Matched only via an auxiliary field (such as a file's parent directory already shown in subtitle).
				(Vec::new(), None, Vec::new())
			}
		} else {
			let mut title_spans = Vec::new();
			let mut best_alias: Option<(usize, u32, Vec<Range<usize>>)> = None;

			for field in matched.fields {
				if field.field_index == 0 {
					title_spans = field.spans;
				} else if field.field_index <= alias_count {
					let is_better = best_alias
						.as_ref()
						.is_none_or(|(_, current_score, _)| field.score > *current_score);
					if is_better {
						best_alias = Some((field.field_index, field.score, field.spans));
					}
				}
			}

			let (matched_alias, alias_spans) = match best_alias {
				Some((idx, _, spans)) => (Some(record.aliases[idx - 1].as_str()), spans),
				None => (None, Vec::new()),
			};
			(title_spans, matched_alias, alias_spans)
		};

	ScoredCandidate {
		record,
		score: matched.score.saturating_add(bonus),
		title_spans,
		matched_alias,
		alias_spans,
	}
}

/// Returns `true` when `title` and `alias` highlight the same case-insensitive
/// character sequence across their matched spans.
fn highlights_match_same_text(
	title: &str,
	title_spans: &[Range<usize>],
	alias: &str,
	alias_spans: &[Range<usize>],
) -> bool {
	if title_spans.is_empty() || alias_spans.is_empty() {
		return false;
	}
	let title_chars = title_spans
		.iter()
		.filter_map(|span| title.get(span.clone()))
		.flat_map(str::chars)
		.flat_map(char::to_lowercase);
	let alias_chars = alias_spans
		.iter()
		.filter_map(|span| alias.get(span.clone()))
		.flat_map(str::chars)
		.flat_map(char::to_lowercase);
	title_chars.eq(alias_chars)
}

fn kind_tie_priority(kind: ItemKind) -> u8 {
	match kind {
		ItemKind::Window => 0,
		ItemKind::App => 1,
		ItemKind::SystemSetting => 2,
		ItemKind::Command => 3,
		ItemKind::Disk => 4,
		ItemKind::File => 5,
	}
}

/// Built-in commands always available in the default launcher mode, using
/// English baseline aliases until OS preferred languages are supplied.
pub fn default_commands() -> Vec<IndexRecord> {
	default_commands_for_alias_languages(AliasLanguages::default())
}

/// Built-in commands with curated aliases filtered for the given OS preferred
/// languages.
pub fn default_commands_for_languages<S: AsRef<str>>(
	preferred_languages: &[S],
) -> Vec<IndexRecord> {
	default_commands_for_alias_languages(AliasLanguages::from_preferred_languages(
		preferred_languages,
	))
}

fn default_commands_for_alias_languages(langs: AliasLanguages) -> Vec<IndexRecord> {
	const OPEN_SETTINGS_ALIASES: LocalizedAliases = LocalizedAliases {
		en: &["Preferences"],
		zh_hans: &["设置", "偏好设置"],
		zh_hant: &["設定", "偏好設定"],
	};
	const REFRESH_INDEX_ALIASES: LocalizedAliases = LocalizedAliases {
		en: &[],
		zh_hans: &["刷新索引", "重新扫描"],
		zh_hant: &["重新整理索引", "重新掃描"],
	};
	const EJECT_ALL_DISKS_ALIASES: LocalizedAliases = LocalizedAliases {
		en: &["Unmount All Disks"],
		zh_hans: &[
			"弹出所有磁盘",
			"弹出全部磁盘",
			"推出所有磁盘",
			"卸载所有磁盘",
		],
		zh_hant: &["退出所有磁碟", "退出全部磁碟", "卸載所有磁碟"],
	};

	vec![
		IndexRecord {
			id: "cmd:open-settings".into(),
			kind: ItemKind::Command,
			title: "Ashley Settings".into(),
			subtitle: Some("Configure hotkeys, appearance, and search paths".into()),
			aliases: OPEN_SETTINGS_ALIASES
				.iter_for(langs)
				.map(str::to_owned)
				.collect(),
			icon_key: "symbol:gearshape".into(),
			payload: ItemPayload::Command {
				command_id: "open_settings".into(),
			},
		},
		IndexRecord {
			id: "cmd:refresh-index".into(),
			kind: ItemKind::Command,
			title: "Refresh Index".into(),
			subtitle: Some("Rescan installed applications, system settings, and open windows".into()),
			aliases: REFRESH_INDEX_ALIASES
				.iter_for(langs)
				.map(str::to_owned)
				.collect(),
			icon_key: "symbol:arrow.clockwise".into(),
			payload: ItemPayload::Command {
				command_id: "refresh_index".into(),
			},
		},
		IndexRecord {
			id: "cmd:eject-all-disks".into(),
			kind: ItemKind::Command,
			title: "Eject All Disks".into(),
			subtitle: Some("Eject all external drives, USB disks, and disk images".into()),
			aliases: EJECT_ALL_DISKS_ALIASES
				.iter_for(langs)
				.map(str::to_owned)
				.collect(),
			icon_key: "symbol:eject".into(),
			payload: ItemPayload::Command {
				command_id: "eject_all_disks".into(),
			},
		},
	]
}

#[cfg(test)]
mod tests {
	use super::*;

	fn sample_app(id: &str, title: &str, aliases: &[&str]) -> IndexRecord {
		IndexRecord {
			id: id.into(),
			kind: ItemKind::App,
			title: title.into(),
			subtitle: Some(format!("/Applications/{title}.app")),
			aliases: aliases.iter().map(|s| (*s).to_owned()).collect(),
			icon_key: format!("app:{id}"),
			payload: ItemPayload::App {
				bundle_id: Some(id.into()),
				path: format!("/Applications/{title}.app"),
			},
		}
	}

	#[test]
	fn frecency_decays_across_recency_buckets_and_breaks_ties() {
		let mut frec = FrecencyStore::new();
		frec.record_use("app:a", 1_000);
		frec.record_use("app:b", 1_000);
		frec.record_use("app:b", 5_000);

		assert!(frec.score("app:b", 5_100) > frec.score("app:a", 5_100));
		assert!(frec.score("app:a", 1_100) > frec.score("app:a", 1_000 + 2 * SECS_PER_WEEK));
	}

	#[test]
	fn bilingual_index_matches_both_chinese_and_english_aliases() {
		let mut index = SearchIndex::new();
		index.set_apps(vec![
			sample_app("com.tencent.xinWeChat", "微信", &["WeChat"]),
			sample_app("com.apple.finder", "Finder", &["访达"]),
		]);

		let frec = FrecencyStore::new();
		let by_pinyin = index.search(
			"fangda",
			MatchConfig::default(),
			&frec,
			1_000,
			10,
			EmptyQueryOptions::default(),
		);
		assert_eq!(by_pinyin[0].record.title, "Finder");
		assert_eq!(by_pinyin[0].matched_alias.as_deref(), Some("访达"));
		assert_eq!(by_pinyin[0].alias_spans, vec![0.."访达".len()]);

		let by_en = index.search(
			"wechat",
			MatchConfig::default(),
			&frec,
			1_000,
			10,
			EmptyQueryOptions::default(),
		);
		assert_eq!(by_en[0].record.title, "微信");
		assert_eq!(by_en[0].matched_alias.as_deref(), Some("WeChat"));
		assert_eq!(by_en[0].alias_spans, vec![0.."WeChat".len()]);
	}

	#[test]
	fn prefers_primary_title_highlights_only_when_highlighted_text_matches_alias() {
		let mut index = SearchIndex::new();
		index.set_apps(vec![
			sample_app(
				"com.bluepoch.reverse1999",
				"重返未来：1999",
				&["1999", "Reverse: 1999"],
			),
			sample_app("com.example.title-only", "重返未来：1999", &[]),
			sample_app("com.microsoft.VSCode", "Visual Studio Code", &["VSCode"]),
			sample_app("com.apple.finder", "Finder", &["访达"]),
		]);

		let frec = FrecencyStore::new();
		let hits = index.search(
			"19",
			MatchConfig::default(),
			&frec,
			1_000,
			10,
			EmptyQueryOptions::default(),
		);
		assert_eq!(hits.len(), 2);

		let with_alias = &hits[0];
		let title_only = &hits[1];
		assert_eq!(with_alias.record.id, "com.bluepoch.reverse1999");
		assert_eq!(title_only.record.id, "com.example.title-only");

		// Ranking still benefits from the prefix match on alias `"1999"`.
		assert!(with_alias.score > title_only.score);

		// Display prefers the primary title because both highlight `"19"`.
		let start = "重返未来：".len();
		assert_eq!(with_alias.title_spans, vec![start..(start + "19".len())]);
		assert_eq!(with_alias.matched_alias, None);
		assert!(with_alias.alias_spans.is_empty());

		// Split title highlights that spell the same characters as the alias also prefer the title.
		let vscode = index.search(
			"vscode",
			MatchConfig::default(),
			&frec,
			1_000,
			10,
			EmptyQueryOptions::default(),
		);
		assert_eq!(vscode.len(), 1);
		let vscode_slices: Vec<&str> = vscode[0]
			.title_spans
			.iter()
			.map(|span| &vscode[0].record.title[span.clone()])
			.collect();
		assert_eq!(vscode_slices, vec!["V", "S", "Code"]);
		assert_eq!(vscode[0].matched_alias, None);
		assert!(vscode[0].alias_spans.is_empty());

		// Cross-script matches (`"Fd"` vs `"访达"`) highlight different text, so the alias stays visible.
		let finder = index.search(
			"fd",
			MatchConfig::default(),
			&frec,
			1_000,
			10,
			EmptyQueryOptions::default(),
		);
		assert_eq!(finder[0].record.id, "com.apple.finder");
		assert!(finder[0].title_spans.is_empty());
		assert_eq!(finder[0].matched_alias.as_deref(), Some("访达"));
		assert_eq!(finder[0].alias_spans, vec![0.."访达".len()]);

		// When the primary title does not match at all, the winning alias is still surfaced.
		let alias_only = index.search(
			"rev",
			MatchConfig::default(),
			&frec,
			1_000,
			10,
			EmptyQueryOptions::default(),
		);
		assert_eq!(alias_only.len(), 1);
		assert!(alias_only[0].title_spans.is_empty());
		assert_eq!(
			alias_only[0].matched_alias.as_deref(),
			Some("Reverse: 1999")
		);
		assert_eq!(alias_only[0].alias_spans, vec![0.."Rev".len()]);
	}

	#[test]
	fn empty_query_results_respect_visibility_options() {
		let mut index = SearchIndex::new();
		index.set_apps(vec![sample_app("com.apple.Safari", "Safari", &[])]);
		index.set_windows(vec![IndexRecord {
			id: "win:1".into(),
			kind: ItemKind::Window,
			title: "Safari Docs".into(),
			subtitle: Some("Safari".into()),
			aliases: Vec::new(),
			icon_key: "app:com.apple.Safari".into(),
			payload: ItemPayload::Window {
				window_id: 1,
				app_name: "Safari".into(),
				pid: 100,
				space: None,
			},
		}]);

		let mut frec = FrecencyStore::new();
		frec.record_use("com.apple.Safari", 900);

		let both = index.search(
			"",
			MatchConfig::default(),
			&frec,
			1_000,
			10,
			EmptyQueryOptions {
				show_windows: true,
				show_recent: true,
			},
		);
		assert_eq!(
			both
				.iter()
				.map(|h| h.record.id.as_str())
				.collect::<Vec<_>>(),
			vec!["win:1", "com.apple.Safari"]
		);

		let windows_only = index.search(
			"",
			MatchConfig::default(),
			&frec,
			1_000,
			10,
			EmptyQueryOptions {
				show_windows: true,
				show_recent: false,
			},
		);
		assert_eq!(
			windows_only
				.iter()
				.map(|h| h.record.id.as_str())
				.collect::<Vec<_>>(),
			vec!["win:1"]
		);

		let recent_only = index.search(
			"",
			MatchConfig::default(),
			&frec,
			1_000,
			10,
			EmptyQueryOptions {
				show_windows: false,
				show_recent: true,
			},
		);
		assert_eq!(
			recent_only
				.iter()
				.map(|h| h.record.id.as_str())
				.collect::<Vec<_>>(),
			vec!["com.apple.Safari"]
		);

		let neither = index.search(
			"",
			MatchConfig::default(),
			&frec,
			1_000,
			10,
			EmptyQueryOptions {
				show_windows: false,
				show_recent: false,
			},
		);
		assert!(neither.is_empty());

		// Non-empty default queries exclude windows and only match apps/commands.
		let typed = index.search(
			"safari",
			MatchConfig::default(),
			&frec,
			1_000,
			10,
			EmptyQueryOptions {
				show_windows: false,
				show_recent: false,
			},
		);
		assert_eq!(
			typed
				.iter()
				.map(|h| h.record.id.as_str())
				.collect::<Vec<_>>(),
			vec!["com.apple.Safari"]
		);

		// Window search matches only open windows for both empty and typed queries.
		let all_windows = index.search_windows("", MatchConfig::default(), &frec, 1_000, 10);
		assert_eq!(
			all_windows
				.iter()
				.map(|h| h.record.id.as_str())
				.collect::<Vec<_>>(),
			vec!["win:1"]
		);

		let matched_windows = index.search_windows("safari", MatchConfig::default(), &frec, 1_000, 10);
		assert_eq!(
			matched_windows
				.iter()
				.map(|h| h.record.id.as_str())
				.collect::<Vec<_>>(),
			vec!["win:1"]
		);
	}

	#[test]
	fn query_aware_frecency_prefers_query_matched_item_over_globally_hot_item() {
		let mut index = SearchIndex::new();
		index.set_apps(vec![sample_app(
			"com.apple.systempreferences",
			"System Settings",
			&["系统设置"],
		)]);

		let mut frec = FrecencyStore::new();
		for i in 0..10 {
			frec.record_use_for_query("cmd:open-settings", "ash", 1_000 + i);
		}
		for i in 0..3 {
			frec.record_use_for_query("com.apple.systempreferences", "set", 1_100 + i);
		}

		let set_hits = index.search(
			"set",
			MatchConfig::default(),
			&frec,
			1_200,
			10,
			EmptyQueryOptions::default(),
		);
		assert_eq!(set_hits[0].record.title, "System Settings");
		assert_eq!(set_hits[1].record.title, "Ashley Settings");

		let ash_hits = index.search(
			"ash",
			MatchConfig::default(),
			&frec,
			1_200,
			10,
			EmptyQueryOptions::default(),
		);
		assert_eq!(ash_hits[0].record.title, "Ashley Settings");
	}

	#[test]
	fn query_aware_frecency_applies_prefix_affinity_with_min_length_guard() {
		let mut frec = FrecencyStore::new();
		for i in 0..3 {
			frec.record_use_for_query("app:sys", "sett", 1_000 + i);
		}
		for i in 0..10 {
			frec.record_use_for_query("cmd:ashley", "ash", 1_000 + i);
		}

		// Shorter query `"set"` inherits prefix affinity from recorded `"sett"`,
		// and longer query `"setting"` inherits from `"sett"`.
		let sys_set = frec.query_bonus("app:sys", "set", 1_100);
		let sys_setting = frec.query_bonus("app:sys", "setting", 1_100);
		let sys_exact = frec.query_bonus("app:sys", "sett", 1_100);
		let ash_set = frec.query_bonus("cmd:ashley", "set", 1_100);
		assert!(sys_exact > sys_set);
		assert!(sys_set > ash_set);
		assert!(sys_setting > ash_set);

		// Single-character queries do not inherit prefix affinity from longer queries.
		let sys_single = frec.query_bonus("app:sys", "s", 1_100);
		let sys_unrelated = frec.query_bonus("app:sys", "xyz", 1_100);
		assert_eq!(sys_single, sys_unrelated);

		// Single-character recorded queries only match exact single-character lookups.
		let mut single_rec = FrecencyStore::new();
		single_rec.record_use_for_query("app:safari", "s", 1_000);
		assert!(
			single_rec.query_bonus("app:safari", "s", 1_100)
				> single_rec.query_bonus("app:safari", "sa", 1_100)
		);
		assert_eq!(
			single_rec.query_bonus("app:safari", "sa", 1_100),
			single_rec.query_bonus("app:safari", "xyz", 1_100)
		);
	}

	#[test]
	fn query_aware_frecency_normalizes_and_enforces_per_item_cap() {
		let mut frec = FrecencyStore::new();
		frec.record_use_for_query("app:sys", "  SET   Now  ", 1_000);
		frec.record_use_for_query("app:sys", "set now", 1_005);
		assert_eq!(
			frec.get_for_query("app:sys", "SET now"),
			Some(FrecencyEntry {
				count: 2,
				last_used_secs: 1_005,
			})
		);

		// Empty and oversized queries update global count without adding query entries.
		frec.record_use_for_query("app:sys", "   ", 1_010);
		let oversized = "a".repeat(MAX_RECORDED_QUERY_BYTES + 1);
		frec.record_use_for_query("app:sys", &oversized, 1_011);
		assert_eq!(frec.get("app:sys").unwrap().count, 4);
		assert_eq!(frec.get_for_query("app:sys", &oversized), None);

		// Exceeding MAX_QUERIES_PER_ITEM evicts the weakest query while retaining hot queries.
		for i in 0..(MAX_QUERIES_PER_ITEM + 5) {
			frec.record_use_for_query("app:sys", &format!("q{i:02}"), 2_000 + i as u64);
		}
		assert_eq!(frec.query_entries["app:sys"].len(), MAX_QUERIES_PER_ITEM);
		// `"set now"` had count 2, so it survives eviction against single-use queries.
		assert!(frec.get_for_query("app:sys", "set now").is_some());
	}

	#[test]
	fn global_frecency_promotes_hot_item_across_unrelated_query_without_breaking_prefix_guard() {
		let mut index = SearchIndex::new();
		index.set_apps(vec![
			sample_app("com.bluepoch.r1999", "重返未来：1999", &["Reverse: 1999"]),
			sample_app("com.hexrays.idafree", "IDA Free 9.3", &[]),
			sample_app("com.apple.Safari", "Safari", &[]),
			sample_app("com.apple.MobileSMS", "Messages", &[]),
			sample_app("com.apple.systempreferences", "System Settings", &[]),
		]);

		let mut frec = FrecencyStore::new();
		for i in 0..5 {
			frec.record_use_for_query("com.bluepoch.r1999", "19", 1_000 + i);
		}
		for i in 0..10 {
			frec.record_use_for_query("com.apple.MobileSMS", "msg", 1_000 + i);
			frec.record_use_for_query("cmd:open-settings", "ash", 1_000 + i);
		}
		frec.record_use_for_query("com.apple.systempreferences", "set", 1_050);

		// A frequently used item beats an unused word-boundary match on a different query ("9").
		let nine_hits = index.search(
			"9",
			MatchConfig::default(),
			&frec,
			1_100,
			10,
			EmptyQueryOptions::default(),
		);
		assert_eq!(nine_hits[0].record.title, "重返未来：1999");

		// A crisp two-character prefix match ("Safari") still outranks a globally hot mid-word match ("Messages").
		let sa_hits = index.search(
			"sa",
			MatchConfig::default(),
			&frec,
			1_100,
			10,
			EmptyQueryOptions::default(),
		);
		assert_eq!(sa_hits[0].record.title, "Safari");

		// Even one exact confirmation on "set" still beats 10 confirmations on "ash".
		let set_hits = index.search(
			"set",
			MatchConfig::default(),
			&frec,
			1_100,
			10,
			EmptyQueryOptions::default(),
		);
		assert_eq!(set_hits[0].record.title, "System Settings");
	}

	fn sample_window(window_id: u64, title: &str, app_name: &str) -> IndexRecord {
		IndexRecord {
			id: format!("win:{window_id}"),
			kind: ItemKind::Window,
			title: title.to_owned(),
			subtitle: Some(app_name.to_owned()),
			aliases: vec![app_name.to_owned()],
			icon_key: format!("pid:{window_id}"),
			payload: ItemPayload::Window {
				window_id,
				app_name: app_name.to_owned(),
				pid: window_id as u32,
				space: None,
			},
		}
	}

	#[test]
	fn empty_window_order_uses_pure_mru_and_falls_back_to_z_order() {
		let mut index = SearchIndex::new();
		// Platform-supplied z-order: 3 (top), 4, 2, 1 (bottom).
		index.set_windows(vec![
			sample_window(3, "Zeta", "AppC"),
			sample_window(4, "Alpha", "AppD"),
			sample_window(2, "Beta", "AppB"),
			sample_window(1, "Gamma", "AppA"),
		]);

		// Even heavy frecency on window 1 must not override MRU ordering on empty queries.
		let mut frec = FrecencyStore::new();
		for i in 0..50 {
			frec.record_use("win:1", 1_000 + i);
		}
		frec.record_use("cmd:open-settings", 1_050);

		// Focus sequence: 1 -> 2 -> 3 (currently in 3; 4 was never focused).
		assert!(index.record_window_focus(Some(1)));
		assert!(index.record_window_focus(Some(2)));
		assert!(index.record_window_focus(Some(3)));
		// Repeated notification for the same focused window is a no-op.
		assert!(!index.record_window_focus(Some(3)));

		// Both `search_windows("")` and default-mode empty query share pure MRU order:
		// most recent (3), then 2, then 1, then unobserved z-order fallback (4).
		let window_mode_ids: Vec<String> = index
			.search_windows("", MatchConfig::default(), &frec, 1_100, 10)
			.into_iter()
			.map(|hit| hit.record.id)
			.collect();
		assert_eq!(window_mode_ids, vec!["win:3", "win:2", "win:1", "win:4"]);

		let default_mode_ids: Vec<String> = index
			.search(
				"",
				MatchConfig::default(),
				&frec,
				1_100,
				10,
				EmptyQueryOptions::default(),
			)
			.into_iter()
			.map(|hit| hit.record.id)
			.collect();
		assert_eq!(
			default_mode_ids,
			vec!["win:3", "win:2", "win:1", "win:4", "cmd:open-settings"]
		);

		// Switching focus to Finder Desktop (`None`) preserves the MRU sequence.
		assert!(index.record_window_focus(None));
		let desktop_focus_ids: Vec<String> = index
			.search_windows("", MatchConfig::default(), &frec, 1_100, 10)
			.into_iter()
			.map(|hit| hit.record.id)
			.collect();
		assert_eq!(desktop_focus_ids, vec!["win:3", "win:2", "win:1", "win:4"]);

		// Typed window search still uses match score + frecency rather than empty-query MRU.
		let typed_ids: Vec<String> = index
			.search_windows("app", MatchConfig::default(), &frec, 1_100, 10)
			.into_iter()
			.map(|hit| hit.record.id)
			.collect();
		assert_eq!(typed_ids[0], "win:1");
	}

	#[test]
	fn empty_window_order_handles_single_window_and_closed_current_window() {
		let mut index = SearchIndex::new();
		index.set_windows(vec![sample_window(10, "Only Window", "Terminal")]);
		index.record_window_focus(Some(10));

		let frec = FrecencyStore::new();
		let single: Vec<String> = index
			.search_windows("", MatchConfig::default(), &frec, 1_000, 10)
			.into_iter()
			.map(|hit| hit.record.id)
			.collect();
		assert_eq!(single, vec!["win:10"]);

		// If the focused window closes and is pruned before a new focus event arrives,
		// the next most recent alive window moves directly to index 0.
		index.set_windows(vec![
			sample_window(20, "Second", "Safari"),
			sample_window(30, "Third", "Mail"),
		]);
		index.record_window_focus(Some(30));
		index.record_window_focus(Some(20));
		index.record_window_focus(Some(10));
		// Window 10 is absent from `self.windows`, so 20 should surface first and 30 second.
		let after_close: Vec<String> = index
			.search_windows("", MatchConfig::default(), &frec, 1_000, 10)
			.into_iter()
			.map(|hit| hit.record.id)
			.collect();
		assert_eq!(after_close, vec!["win:20", "win:30"]);
	}

	#[test]
	fn prune_windows_handles_small_and_large_live_sets() {
		let mut index = SearchIndex::new();
		// Empty index returns false without modifying anything.
		assert!(!index.prune_windows(&mut [1, 2, 3]));

		// Small scan path (<= 8 windows).
		index.set_windows(vec![
			sample_window(10, "A", "App"),
			sample_window(20, "B", "App"),
			sample_window(30, "C", "App"),
		]);
		assert!(index.prune_windows(&mut [30, 10]));
		assert_eq!(
			index
				.windows
				.iter()
				.map(|e| e.record.id.as_str())
				.collect::<Vec<_>>(),
			vec!["win:10", "win:30"]
		);
		assert!(!index.prune_windows(&mut [30, 10]));

		// Large sort + binary-search path (> 8 windows and > 64 live IDs).
		let windows: Vec<IndexRecord> = (1..=12)
			.map(|id| sample_window(id * 10, &format!("W{id}"), "App"))
			.collect();
		index.set_windows(windows);
		let mut live: Vec<u64> = (1..=100).rev().map(|n| n * 20).collect();
		assert!(index.prune_windows(&mut live));
		let remaining: Vec<String> = index.windows.iter().map(|e| e.record.id.clone()).collect();
		assert_eq!(
			remaining,
			vec!["win:20", "win:40", "win:60", "win:80", "win:100", "win:120"]
		);

		// Empty live set prunes all windows.
		assert!(index.prune_windows(&mut []));
		assert!(index.windows.is_empty());
	}

	#[test]
	fn uncached_mru_window_ids_only_returns_focus_since_last_full_refresh() {
		let mut index = SearchIndex::new();
		index.set_windows(vec![
			sample_window(10, "Editor", "Zed"),
			sample_window(20, "Chat", "Telegram"),
		]);
		index.record_window_focus(Some(10));
		index.record_window_focus(Some(20));
		// Already cached windows do not need fast-snapshot backfill.
		assert!(index.uncached_mru_window_ids().is_empty());

		// A newly opened window focused before the next full refresh is eligible for backfill.
		index.record_window_focus(Some(30));
		assert_eq!(index.uncached_mru_window_ids(), vec![30]);

		// Full refresh drops hidden/ordered-out window 20 and picks up window 30.
		index.set_windows(vec![
			sample_window(10, "Editor", "Zed"),
			sample_window(30, "Browser", "Brave"),
		]);
		// Window 20 stays in MRU history but must not be returned for fast backfill.
		assert!(index.uncached_mru_window_ids().is_empty());

		// If window 20 is later re-opened and focused before the next full refresh,
		// it becomes eligible for backfill again and retains MRU ordering once restored.
		index.record_window_focus(Some(20));
		assert_eq!(index.uncached_mru_window_ids(), vec![20]);
		index.set_windows(vec![
			sample_window(10, "Editor", "Zed"),
			sample_window(20, "Chat", "Telegram"),
			sample_window(30, "Browser", "Brave"),
		]);
		assert!(index.uncached_mru_window_ids().is_empty());
		let frec = FrecencyStore::new();
		let ordered: Vec<String> = index
			.search_windows("", MatchConfig::default(), &frec, 1_000, 10)
			.into_iter()
			.map(|hit| hit.record.id)
			.collect();
		assert_eq!(ordered, vec!["win:20", "win:30", "win:10"]);
	}

	#[test]
	fn cross_field_multi_term_matches_window_title_and_app_alias() {
		let mut index = SearchIndex::new();
		index.set_windows(vec![
			sample_window(1, "README.md — ashley", "Zed"),
			sample_window(2, "README.md — notes", "Zed"),
			sample_window(3, "ashley — Pull Requests", "Google Chrome"),
		]);

		let frec = FrecencyStore::new();
		let hits = index.search_windows("zed ashley", MatchConfig::default(), &frec, 1_000, 10);
		assert_eq!(hits.len(), 1);
		assert_eq!(hits[0].record.id, "win:1");
		assert_eq!(
			hits[0]
				.title_spans
				.iter()
				.map(|r| &hits[0].record.title[r.clone()])
				.collect::<Vec<_>>(),
			vec!["ashley"]
		);
		assert_eq!(hits[0].matched_alias.as_deref(), Some("Zed"));
		assert_eq!(
			hits[0]
				.alias_spans
				.iter()
				.map(|r| &"Zed"[r.clone()])
				.collect::<Vec<_>>(),
			vec!["Zed"]
		);

		// Reversed order works identically.
		let reversed = index.search_windows("ashley zed", MatchConfig::default(), &frec, 1_000, 10);
		assert_eq!(reversed.len(), 1);
		assert_eq!(reversed[0].record.id, "win:1");
	}

	#[test]
	fn rank_files_uses_filename_only_for_single_term_and_weights_dir_for_multi_term() {
		let files = vec![
			IndexRecord {
				id: "file:/Users/alice/Downloads/2026_report.pdf".into(),
				kind: ItemKind::File,
				title: "2026_report.pdf".into(),
				subtitle: Some("~/Downloads".into()),
				aliases: Vec::new(),
				icon_key: "file:/Users/alice/Downloads/2026_report.pdf".into(),
				payload: ItemPayload::File {
					path: "/Users/alice/Downloads/2026_report.pdf".into(),
					is_dir: false,
					size_bytes: Some(128),
					modified_unix_secs: None,
				},
			},
			IndexRecord {
				id: "file:/Users/alice/Documents/2026/report.pdf".into(),
				kind: ItemKind::File,
				title: "report.pdf".into(),
				subtitle: Some("~/Documents/2026".into()),
				aliases: Vec::new(),
				icon_key: "file:/Users/alice/Documents/2026/report.pdf".into(),
				payload: ItemPayload::File {
					path: "/Users/alice/Documents/2026/report.pdf".into(),
					is_dir: false,
					size_bytes: Some(128),
					modified_unix_secs: None,
				},
			},
			IndexRecord {
				id: "file:/Users/alice/Documents/2026/budget.xlsx".into(),
				kind: ItemKind::File,
				title: "budget.xlsx".into(),
				subtitle: Some("~/Documents/2026".into()),
				aliases: Vec::new(),
				icon_key: "file:/Users/alice/Documents/2026/budget.xlsx".into(),
				payload: ItemPayload::File {
					path: "/Users/alice/Documents/2026/budget.xlsx".into(),
					is_dir: false,
					size_bytes: Some(128),
					modified_unix_secs: None,
				},
			},
			IndexRecord {
				id: "file:/Users/alice/Documents/2026".into(),
				kind: ItemKind::File,
				title: "2026".into(),
				subtitle: Some("~/Documents".into()),
				aliases: Vec::new(),
				icon_key: "file:/Users/alice/Documents/2026".into(),
				payload: ItemPayload::File {
					path: "/Users/alice/Documents/2026".into(),
					is_dir: true,
					size_bytes: None,
					modified_unix_secs: None,
				},
			},
		];

		let frec = FrecencyStore::new();

		// Single-term query (A1): matches entry names only, never pulls in children via parent dir.
		let single = SearchIndex::rank_files(
			"documents",
			&files,
			MatchConfig::default(),
			&frec,
			1_000,
			10,
		);
		assert!(single.is_empty());

		// Multi-term query: filename-both > filename+dir, and never surfaces dir as a matched_alias chip.
		let multi = SearchIndex::rank_files(
			"2026 report",
			&files,
			MatchConfig::default(),
			&frec,
			1_000,
			10,
		);
		let multi_titles: Vec<&str> = multi.iter().map(|h| h.record.title.as_str()).collect();
		assert_eq!(multi_titles, vec!["2026_report.pdf", "report.pdf"]);
		assert_eq!(multi[1].matched_alias, None);
		assert_eq!(
			multi[1]
				.title_spans
				.iter()
				.map(|r| &multi[1].record.title[r.clone()])
				.collect::<Vec<_>>(),
			vec!["report"]
		);

		// Multi-term folder query: the folder entry itself (`title = "2026"`, `dir = "Documents"`)
		// outranks child files that only match via their parent directory.
		let folder_hits = SearchIndex::rank_files(
			"documents 2026",
			&files,
			MatchConfig::default(),
			&frec,
			1_000,
			10,
		);
		assert_eq!(folder_hits[0].record.title, "2026");
		assert!(folder_hits.iter().any(|h| h.record.title == "budget.xlsx"));
	}

	#[test]
	fn reset_item_clears_global_and_query_frecency_without_affecting_other_items() {
		let mut frec = FrecencyStore::new();
		frec.record_use_for_query("app:safari", "sa", 1_000);
		frec.record_use_for_query("app:safari", "safari", 1_010);
		frec.record_use_for_query("app:slack", "sa", 1_020);

		assert!(frec.score("app:safari", 1_030) > 0);
		assert!(frec.query_bonus("app:safari", "sa", 1_030) > 0);
		assert!(frec.reset_item("app:safari"));
		assert_eq!(frec.get("app:safari"), None);
		assert_eq!(frec.get_for_query("app:safari", "sa"), None);
		assert_eq!(frec.get_for_query("app:safari", "safari"), None);
		assert_eq!(frec.score("app:safari", 1_030), 0);
		assert_eq!(frec.query_bonus("app:safari", "sa", 1_030), 0);

		// Resetting an item with no recorded history is a no-op returning false.
		assert!(!frec.reset_item("app:safari"));
		assert!(!frec.reset_item("app:unrecorded"));

		// Other items remain intact until reset via event replay.
		assert!(frec.score("app:slack", 1_030) > 0);
		assert!(frec.get_for_query("app:slack", "sa").is_some());
		frec.apply_event(FrecencyEvent::ResetItem {
			item_id: "app:slack".into(),
		});
		assert_eq!(frec.get("app:slack"), None);
		assert_eq!(frec.get_for_query("app:slack", "sa"), None);
	}

	#[test]
	fn per_category_frecency_caps_isolate_buckets_and_preserve_hot_items() {
		let mut frec = FrecencyStore::new();

		// Seed low-count entries in every non-file/non-window bucket plus a hot file.
		frec.record_use_for_query("app:com.apple.Safari", "saf", 1_000);
		frec.record_use_for_query("com.legacy.App", "leg", 1_001);
		frec.record_use_for_query("setting:com.apple.Mouse", "mouse", 1_002);
		frec.record_use_for_query("cmd:open-settings", "set", 1_003);
		frec.record_use_for_query("disk:/Volumes/Backup", "bak", 1_004);
		for i in 0..5 {
			frec.record_use_for_query("file:/Users/alice/README.md", "readme", 1_010 + i);
		}

		// Flood file and window buckets well beyond their caps with one-off entries.
		for i in 0..(MAX_FILE_FRECENCY_ITEMS + 30) {
			frec.record_use_for_query(
				&format!("file:/tmp/oneoff-{i:04}.txt"),
				&format!("f{i:04}"),
				2_000 + i as u64,
			);
		}
		for i in 0..(MAX_WINDOW_FRECENCY_ITEMS + 20) {
			frec.record_use_for_query(&format!("win:{i}"), &format!("w{i:03}"), 3_000 + i as u64);
		}

		let file_entries = frec
			.entries
			.keys()
			.filter(|id| FrecencyBucket::from_item_id(id) == FrecencyBucket::File)
			.count();
		let file_queries = frec
			.query_entries
			.keys()
			.filter(|id| FrecencyBucket::from_item_id(id) == FrecencyBucket::File)
			.count();
		assert_eq!(file_entries, MAX_FILE_FRECENCY_ITEMS);
		assert_eq!(file_queries, MAX_FILE_FRECENCY_ITEMS);

		let win_entries = frec
			.entries
			.keys()
			.filter(|id| FrecencyBucket::from_item_id(id) == FrecencyBucket::Window)
			.count();
		let win_queries = frec
			.query_entries
			.keys()
			.filter(|id| FrecencyBucket::from_item_id(id) == FrecencyBucket::Window)
			.count();
		assert_eq!(win_entries, MAX_WINDOW_FRECENCY_ITEMS);
		assert_eq!(win_queries, MAX_WINDOW_FRECENCY_ITEMS);

		// Frequently used file survives eviction against newer one-off files.
		assert!(frec.get("file:/Users/alice/README.md").is_some());
		assert!(
			frec
				.get_for_query("file:/Users/alice/README.md", "readme")
				.is_some()
		);
		// Evicted one-off files are removed from both global and query maps.
		assert_eq!(frec.get("file:/tmp/oneoff-0000.txt"), None);
		assert_eq!(
			frec.get_for_query("file:/tmp/oneoff-0000.txt", "f0000"),
			None
		);

		// Flooding file/window buckets never evicts entries from other buckets.
		assert!(frec.get_for_query("app:com.apple.Safari", "saf").is_some());
		assert!(frec.get_for_query("com.legacy.App", "leg").is_some());
		assert!(
			frec
				.get_for_query("setting:com.apple.Mouse", "mouse")
				.is_some()
		);
		assert!(frec.get_for_query("cmd:open-settings", "set").is_some());
		assert!(frec.get_for_query("disk:/Volumes/Backup", "bak").is_some());
	}

	#[test]
	fn over_cap_deserialized_bucket_trims_back_to_cap_on_next_write() {
		let mut entries = HashMap::new();
		let mut query_entries = HashMap::new();
		for i in 0..(MAX_WINDOW_FRECENCY_ITEMS + 10) {
			let id = format!("win:{i}");
			let entry = FrecencyEntry {
				count: 1,
				last_used_secs: 1_000 + i as u64,
			};
			entries.insert(id.clone(), entry);
			query_entries.insert(id, HashMap::from([("term".to_owned(), entry)]));
		}
		entries.insert(
			"app:keep".to_owned(),
			FrecencyEntry {
				count: 1,
				last_used_secs: 500,
			},
		);

		let mut frec = FrecencyStore {
			entries,
			query_entries,
		};
		frec.record_use_for_query("win:9999", "term", 5_000);

		let win_entries = frec
			.entries
			.keys()
			.filter(|id| FrecencyBucket::from_item_id(id) == FrecencyBucket::Window)
			.count();
		let win_queries = frec
			.query_entries
			.keys()
			.filter(|id| FrecencyBucket::from_item_id(id) == FrecencyBucket::Window)
			.count();
		assert_eq!(win_entries, MAX_WINDOW_FRECENCY_ITEMS);
		assert_eq!(win_queries, MAX_WINDOW_FRECENCY_ITEMS);
		assert!(frec.get("win:9999").is_some());
		assert!(frec.get("app:keep").is_some());
	}

	#[test]
	fn filters_default_command_aliases_by_preferred_languages() {
		let en = default_commands_for_languages(&["en-US"]);
		let en_settings = en.iter().find(|r| r.id == "cmd:open-settings").unwrap();
		assert_eq!(en_settings.aliases, vec!["Preferences"]);

		let hans = default_commands_for_languages(&["zh-Hans-US", "en-US"]);
		let hans_settings = hans.iter().find(|r| r.id == "cmd:open-settings").unwrap();
		assert!(hans_settings.aliases.iter().any(|a| a == "偏好设置"));
		assert!(!hans_settings.aliases.iter().any(|a| a == "偏好設定"));

		let hant = default_commands_for_languages(&["zh-Hant-TW", "en-US"]);
		let hant_settings = hant.iter().find(|r| r.id == "cmd:open-settings").unwrap();
		assert!(hant_settings.aliases.iter().any(|a| a == "偏好設定"));
		assert!(!hant_settings.aliases.iter().any(|a| a == "偏好设置"));
	}
}
