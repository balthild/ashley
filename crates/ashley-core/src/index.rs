//! Unified searchable item index and transparent frecency store.
//!
//! Applications, open windows, files, and commands share one index record
//! format carrying primary labels and bilingual aliases. Ranking uses an
//! explicit local frecency score with no opaque recommendations.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use ashley_match::{MatchConfig, MatchProfile, Matcher, TextGraph};
use serde::{Deserialize, Serialize};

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

/// Transparent, deterministic local frecency store.
///
/// Scores depend solely on local confirmation count and elapsed time buckets
/// supplied by the caller (`now_secs`), so ranking stays explainable and
/// deterministic in tests.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrecencyStore {
	entries: HashMap<String, FrecencyEntry>,
}

const SECS_PER_HOUR: u64 = 3_600;
const SECS_PER_DAY: u64 = 86_400;
const SECS_PER_WEEK: u64 = 7 * SECS_PER_DAY;
const SECS_PER_MONTH: u64 = 30 * SECS_PER_DAY;

/// Upper bound on the frecency tie-breaking bonus added to non-empty query match scores.
///
/// Keeping this bounded prevents a frequently used item with a weak fuzzy match
/// from outranking a crisp prefix match on a different item.
const MAX_QUERY_FRECENCY_BONUS: u32 = 36;

impl FrecencyStore {
	/// Creates an empty frecency store.
	pub fn new() -> Self {
		Self::default()
	}

	/// Records a user confirmation of `item_id` at `now_secs`.
	pub fn record_use(&mut self, item_id: &str, now_secs: u64) {
		let entry = self
			.entries
			.entry(item_id.to_owned())
			.or_insert(FrecencyEntry {
				count: 0,
				last_used_secs: now_secs,
			});
		entry.count = entry.count.saturating_add(1);
		entry.last_used_secs = entry.last_used_secs.max(now_secs);
	}

	/// Returns the stored usage record for `item_id`, if any.
	pub fn get(&self, item_id: &str) -> Option<FrecencyEntry> {
		self.entries.get(item_id).copied()
	}

	/// Computes the raw transparent frecency score at `now_secs`.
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

	/// Computes the bounded tie-break bonus added to non-empty query scores.
	pub fn query_bonus(&self, item_id: &str, now_secs: u64) -> u32 {
		let raw = self.score(item_id, now_secs);
		if raw == 0 {
			return 0;
		}
		// Logarithmic-ish stepped compression onto 1..=MAX_QUERY_FRECENCY_BONUS.
		let scaled = (raw / 25).saturating_add(4);
		scaled.min(MAX_QUERY_FRECENCY_BONUS)
	}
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

	fn alias_text(&self, alias_index: usize) -> &str {
		if alias_index == 0 {
			&self.record.title
		} else {
			&self.record.aliases[alias_index - 1]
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
	/// Highlight spans on `record.title` when the primary title won; empty when a secondary alias won.
	pub title_spans: Vec<Range<usize>>,
	/// Secondary alias text that matched, when an alias outscored the primary title.
	pub matched_alias: Option<String>,
	/// Highlight spans on `matched_alias` when a secondary alias won; empty when the primary title won.
	pub alias_spans: Vec<Range<usize>>,
}

/// In-memory searchable index of applications, system settings, open windows,
/// removable disks, and built-in commands.
#[derive(Debug, Default)]
pub struct SearchIndex {
	apps: Vec<CompiledRecord>,
	system_settings: Vec<CompiledRecord>,
	windows: Vec<CompiledRecord>,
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

	/// Replaces the live open-window list.
	pub fn set_windows(&mut self, items: Vec<IndexRecord>) {
		self.windows = items.into_iter().map(CompiledRecord::compile).collect();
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
	/// Returns `true` when at least one cached window was removed.
	pub fn prune_windows(&mut self, live_window_ids: &[u64]) -> bool {
		let live: HashSet<u64> = live_window_ids.iter().copied().collect();
		let before = self.windows.len();
		self.windows.retain(|entry| match &entry.record.payload {
			ItemPayload::Window { window_id, .. } => live.contains(window_id),
			_ => true,
		});
		self.windows.len() != before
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
		let mut hits = Vec::new();

		for entry in self
			.apps
			.iter()
			.chain(&self.system_settings)
			.chain(&self.commands)
		{
			if let Some(hit) = score_compiled_record(&mut matcher, trimmed, entry, frecency, now_secs) {
				hits.push(hit);
			}
		}

		hits.sort_by(|a, b| {
			b.score
				.cmp(&a.score)
				.then_with(|| kind_tie_priority(a.record.kind).cmp(&kind_tie_priority(b.record.kind)))
				.then_with(|| a.record.title.cmp(&b.record.title))
				.then_with(|| a.record.id.cmp(&b.record.id))
		});
		hits.truncate(limit);
		hits
	}

	/// Searches open windows for `query`, ranked by match score and frecency.
	///
	/// When `query` is empty, returns all open windows ordered by frecency and title.
	pub fn search_windows(
		&self,
		query: &str,
		match_config: MatchConfig,
		frecency: &FrecencyStore,
		now_secs: u64,
		limit: usize,
	) -> Vec<SearchHit> {
		search_compiled_slice(
			&self.windows,
			query,
			match_config,
			frecency,
			now_secs,
			limit,
		)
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
		let mut matcher = Matcher::new(match_config);
		let mut hits = Vec::new();

		for record in files {
			let compiled = CompiledRecord::compile(record.clone());
			if trimmed.is_empty() {
				hits.push(SearchHit {
					score: frecency.score(&record.id, now_secs),
					record: record.clone(),
					title_spans: Vec::new(),
					matched_alias: None,
					alias_spans: Vec::new(),
				});
			} else if let Some(hit) =
				score_compiled_record(&mut matcher, trimmed, &compiled, frecency, now_secs)
			{
				hits.push(hit);
			}
		}

		hits.sort_by(|a, b| {
			b.score
				.cmp(&a.score)
				.then_with(|| a.record.title.cmp(&b.record.title))
				.then_with(|| a.record.id.cmp(&b.record.id))
		});
		hits.truncate(limit);
		hits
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

		let mut hits: Vec<SearchHit> = Vec::new();

		if options.show_windows {
			for entry in &self.windows {
				let frec = frecency.score(&entry.record.id, now_secs);
				hits.push(SearchHit {
					record: entry.record.clone(),
					// Open windows surface first on an empty prompt for instant window switching.
					score: 10_000u32.saturating_add(frec),
					title_spans: Vec::new(),
					matched_alias: None,
					alias_spans: Vec::new(),
				});
			}
		}

		if options.show_recent {
			for entry in self
				.apps
				.iter()
				.chain(&self.system_settings)
				.chain(&self.commands)
			{
				let frec = frecency.score(&entry.record.id, now_secs);
				if frec > 0 {
					hits.push(SearchHit {
						record: entry.record.clone(),
						score: frec,
						title_spans: Vec::new(),
						matched_alias: None,
						alias_spans: Vec::new(),
					});
				}
			}
		}

		hits.sort_by(|a, b| {
			b.score
				.cmp(&a.score)
				.then_with(|| a.record.title.cmp(&b.record.title))
				.then_with(|| a.record.id.cmp(&b.record.id))
		});
		hits.truncate(limit);
		hits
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
	let mut hits = Vec::new();

	if trimmed.is_empty() {
		for entry in entries {
			hits.push(SearchHit {
				record: entry.record.clone(),
				score: frecency.score(&entry.record.id, now_secs),
				title_spans: Vec::new(),
				matched_alias: None,
				alias_spans: Vec::new(),
			});
		}
	} else {
		let mut matcher = Matcher::new(match_config);
		for entry in entries {
			if let Some(hit) = score_compiled_record(&mut matcher, trimmed, entry, frecency, now_secs) {
				hits.push(hit);
			}
		}
	}

	hits.sort_by(|a, b| {
		b.score
			.cmp(&a.score)
			.then_with(|| a.record.title.cmp(&b.record.title))
			.then_with(|| a.record.id.cmp(&b.record.id))
	});
	hits.truncate(limit);
	hits
}

fn score_compiled_record(
	matcher: &mut Matcher,
	query: &str,
	compiled: &CompiledRecord,
	frecency: &FrecencyStore,
	now_secs: u64,
) -> Option<SearchHit> {
	let mut best_alias_idx: Option<usize> = None;
	let mut best_score = 0u32;
	let mut best_spans: Vec<Range<usize>> = Vec::new();

	for (idx, graph) in compiled.alias_graphs.iter().enumerate() {
		let text = compiled.alias_text(idx);
		if let Some(matched) = matcher.match_compiled(query, text, graph)
			&& (best_alias_idx.is_none() || matched.score > best_score)
		{
			best_alias_idx = Some(idx);
			best_score = matched.score;
			best_spans = matched.spans;
		}
	}

	let alias_idx = best_alias_idx?;
	let bonus = frecency.query_bonus(&compiled.record.id, now_secs);

	let (title_spans, matched_alias, alias_spans) = if alias_idx == 0 {
		(best_spans, None, Vec::new())
	} else {
		(
			Vec::new(),
			Some(compiled.alias_text(alias_idx).to_owned()),
			best_spans,
		)
	};

	Some(SearchHit {
		record: compiled.record.clone(),
		score: best_score.saturating_add(bonus),
		title_spans,
		matched_alias,
		alias_spans,
	})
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

/// Built-in commands always available in the default launcher mode.
pub fn default_commands() -> Vec<IndexRecord> {
	vec![
		IndexRecord {
			id: "cmd:open-settings".into(),
			kind: ItemKind::Command,
			title: "Ashley Settings".into(),
			subtitle: Some("Configure hotkeys, appearance, and search paths".into()),
			aliases: vec!["设置".into(), "偏好设置".into(), "Preferences".into()],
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
			aliases: vec!["刷新索引".into(), "重新扫描".into()],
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
			aliases: vec![
				"弹出所有磁盘".into(),
				"弹出全部磁盘".into(),
				"推出所有磁盘".into(),
				"卸载所有磁盘".into(),
				"Unmount All Disks".into(),
			],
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
}
