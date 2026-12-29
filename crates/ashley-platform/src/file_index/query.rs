//! High-speed two-stage search over [`FileIndex`].
//!
//! - Single-term queries filter by `u32` ASCII/pinyin `char_mask`, tier ASCII hits
//!   by match quality (exact / prefix / word-boundary / substring / subsequence)
//!   to bound scoring work on huge result sets, then pre-rank with `ashley-match`
//!   (`Matcher::score_text`) before materializing `IndexRecord`s for `ashley-core`.
//! - Multi-term queries propagate per-token match bits down directories in a single
//!   forward pass exploiting `FileIndex`'s permanent `parent < child` invariant,
//!   avoiding per-file parent-chain walks and repeated `String` allocations.
//! - Consecutive narrowing queries reuse the previous candidate node ID list when
//!   the index revision and fuzzy-pinyin configuration are unchanged.

use std::path::Path;

use ashley_core::IndexRecord;
use ashley_match::{
	FIELD_WEIGHT_FULL, FuzzyPinyin, MatchConfig, MatchField, MatchProfile, Matcher, QueryMask,
};

use crate::file_index::model::{FileIndex, ROOT_PARENT};
use crate::files::path_to_record_with_home;

/// Relative parent-directory weight aligned with `ashley-core::index::FILE_DIR_FIELD_WEIGHT`.
const FILE_DIR_FIELD_WEIGHT: u32 = 55;
/// Maximum candidates sent into exact `ashley-match` scoring per single-term query.
const SINGLE_TERM_SCORE_CAP: usize = 4_096;
/// Maximum candidates sent into multi-term `match_fields` scoring.
const MULTI_TERM_SCORE_CAP: usize = 2_048;
/// Maximum candidate node IDs retained in [`NarrowCache`].
const MAX_NARROW_CACHE_ENTRIES: usize = 65_536;

/// Cached candidate node IDs from the most recent single-term query to accelerate
/// progressive typing (`a` -> `as` -> `ash` -> `ashley`).
#[derive(Debug, Clone)]
pub struct NarrowCache {
	revision: u64,
	fuzzy: FuzzyPinyin,
	query_lower: String,
	node_ids: Vec<u32>,
}

/// Searches `index` for `query` and returns up to `(limit * 16).max(200)` pre-ranked
/// [`IndexRecord`] candidates for `ashley-core::SearchIndex::rank_files`.
pub fn search_index(
	index: &FileIndex,
	query: &str,
	fuzzy: FuzzyPinyin,
	home_dir: Option<&Path>,
	limit: usize,
	narrow_cache: Option<&mut Option<NarrowCache>>,
) -> Vec<IndexRecord> {
	let trimmed = query.trim();
	if trimmed.is_empty() || limit == 0 || index.nodes.is_empty() {
		return Vec::new();
	}

	let candidate_cap = limit.saturating_mul(6).max(120);
	let stat_cap = limit.saturating_mul(2).max(40);
	let tokens: Vec<String> = trimmed
		.split_whitespace()
		.map(|t| t.to_lowercase())
		.collect();

	if tokens.len() == 1 {
		search_single_term(
			index,
			trimmed,
			&tokens[0],
			fuzzy,
			home_dir,
			candidate_cap,
			stat_cap,
			narrow_cache,
		)
	} else {
		search_multi_term(
			index,
			trimmed,
			&tokens,
			fuzzy,
			home_dir,
			candidate_cap,
			stat_cap,
		)
	}
}

#[allow(clippy::too_many_arguments)]
fn search_single_term(
	index: &FileIndex,
	raw_query: &str,
	lower_token: &str,
	fuzzy: FuzzyPinyin,
	home_dir: Option<&Path>,
	candidate_cap: usize,
	stat_cap: usize,
	narrow_cache: Option<&mut Option<NarrowCache>>,
) -> Vec<IndexRecord> {
	let qmask = QueryMask::from_token(lower_token, fuzzy);
	let query_is_ascii = lower_token.is_ascii();
	let needle = lower_token.as_bytes();

	// Tier buckets: 0 = exact/non-ASCII, 1 = prefix, 2 = word-boundary/substring, 3 = subsequence.
	let mut tier0: Vec<(u16, u32)> = Vec::new();
	let mut tier1: Vec<(u16, u32)> = Vec::new();
	let mut tier2: Vec<(u16, u32)> = Vec::new();
	let mut tier3: Vec<(u16, u32)> = Vec::new();
	let mut all_passed: Vec<u32> = Vec::new();
	let mut track_cache = true;

	let can_narrow = narrow_cache
		.as_deref()
		.and_then(Option::as_ref)
		.is_some_and(|c| {
			c.revision == index.revision() && c.fuzzy == fuzzy && lower_token.starts_with(&c.query_lower)
		});

	let mut visit = |idx: usize| {
		let node = index.nodes[idx];
		if node.is_tombstone() || node.is_root() {
			return;
		}
		let is_ascii = node.is_ascii();
		if !qmask.matches(node.char_mask, is_ascii) {
			return;
		}
		let name = index.name(idx);
		let tier = if is_ascii && query_is_ascii {
			match classify_ascii_match(needle, name.as_bytes()) {
				Some(t) => t,
				None => return,
			}
		} else {
			0
		};

		let node_id = idx as u32;
		if track_cache {
			if all_passed.len() < MAX_NARROW_CACHE_ENTRIES {
				all_passed.push(node_id);
			} else {
				track_cache = false;
				all_passed.clear();
			}
		}

		let key = (node.name_len, node_id);
		match tier {
			0 => tier0.push(key),
			1 => tier1.push(key),
			2 => tier2.push(key),
			_ => tier3.push(key),
		}
	};

	if can_narrow {
		let cached_ids = narrow_cache
			.as_deref()
			.and_then(Option::as_ref)
			.expect("checked can_narrow")
			.node_ids
			.clone();
		for id in cached_ids {
			visit(id as usize);
		}
	} else {
		for idx in 0..index.nodes.len() {
			visit(idx);
		}
	}

	if let Some(slot) = narrow_cache {
		if track_cache {
			*slot = Some(NarrowCache {
				revision: index.revision(),
				fuzzy,
				query_lower: lower_token.to_owned(),
				node_ids: all_passed,
			});
		} else {
			*slot = None;
		}
	}

	// Collect up to SINGLE_TERM_SCORE_CAP candidates from highest-quality tiers first,
	// preferring shorter filenames inside any tier that exceeds the remaining budget.
	let score_budget = SINGLE_TERM_SCORE_CAP.max(candidate_cap.saturating_mul(4));
	let mut pool: Vec<u32> = Vec::with_capacity(score_budget.min(1024));
	for tier in [&mut tier0, &mut tier1, &mut tier2, &mut tier3] {
		if pool.len() >= score_budget {
			break;
		}
		let remaining = score_budget - pool.len();
		if tier.len() > remaining {
			tier.select_nth_unstable_by_key(remaining, |&(len, id)| (len, id));
			pool.extend(tier[..remaining].iter().map(|&(_, id)| id));
		} else {
			pool.extend(tier.iter().map(|&(_, id)| id));
		}
	}

	let mut matcher = Matcher::new(MatchConfig {
		profile: MatchProfile::Path,
		fuzzy_pinyin: fuzzy,
	});
	let mut scored: Vec<(u32, u32)> = Vec::with_capacity(pool.len().min(candidate_cap * 2));
	for id in pool {
		let name = index.name(id as usize);
		if let Some(score) = matcher.score_text(raw_query, name) {
			scored.push((score, id));
		}
	}

	if scored.len() > candidate_cap {
		scored.select_nth_unstable_by(candidate_cap, |a, b| {
			b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1))
		});
		scored.truncate(candidate_cap);
	}
	scored.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

	materialize_records(index, &scored, home_dir, stat_cap)
}

fn search_multi_term(
	index: &FileIndex,
	raw_query: &str,
	tokens: &[String],
	fuzzy: FuzzyPinyin,
	home_dir: Option<&Path>,
	candidate_cap: usize,
	stat_cap: usize,
) -> Vec<IndexRecord> {
	let tracked_terms = tokens.len().min(8);
	let all_mask: u8 = if tracked_terms == 8 {
		u8::MAX
	} else {
		(1u8 << tracked_terms) - 1
	};
	let qmasks: Vec<QueryMask> = tokens[..tracked_terms]
		.iter()
		.map(|t| QueryMask::from_token(t, fuzzy))
		.collect();
	let token_is_ascii: Vec<bool> = tokens[..tracked_terms]
		.iter()
		.map(|t| t.is_ascii())
		.collect();

	// Single forward pass over `nodes` exploiting the permanent `parent < idx` invariant.
	// Stores for every directory node the bitmask of query terms matched anywhere along
	// that directory's relative path beneath its root.
	let mut dir_ancestor_mask: Vec<u8> = vec![0; index.nodes.len()];

	let mut tier0_name_all: Vec<(u16, u32)> = Vec::new();
	let mut tier1_cross: Vec<(u16, u32)> = Vec::new();
	let mut tier2_dir_only: Vec<(u16, u32)> = Vec::new();

	for idx in 0..index.nodes.len() {
		let node = index.nodes[idx];
		if node.is_tombstone() {
			continue;
		}
		if node.is_root() {
			dir_ancestor_mask[idx] = 0;
			continue;
		}

		let parent_mask = if node.parent == ROOT_PARENT {
			0
		} else {
			dir_ancestor_mask[node.parent as usize]
		};

		let is_ascii = node.is_ascii();
		let mut self_mask = 0u8;
		let mut name_loaded: Option<&str> = None;

		for t in 0..tracked_terms {
			if !qmasks[t].matches(node.char_mask, is_ascii) {
				continue;
			}
			let hit = if is_ascii && token_is_ascii[t] {
				let name = *name_loaded.get_or_insert_with(|| index.name(idx));
				is_ascii_subseq_ci(tokens[t].as_bytes(), name.as_bytes())
			} else {
				true
			};
			if hit {
				self_mask |= 1u8 << t;
			}
		}

		if node.is_dir() {
			dir_ancestor_mask[idx] = parent_mask | self_mask;
		}

		let combined = parent_mask | self_mask;
		if combined != all_mask {
			continue;
		}

		let key = (node.name_len, idx as u32);
		if self_mask == all_mask {
			tier0_name_all.push(key);
		} else if self_mask != 0 {
			tier1_cross.push(key);
		} else {
			tier2_dir_only.push(key);
		}
	}

	let score_budget = MULTI_TERM_SCORE_CAP.max(candidate_cap.saturating_mul(4));
	let mut pool: Vec<(u8, u32)> = Vec::with_capacity(score_budget.min(1024));
	for (tier_id, tier) in [
		(0u8, &mut tier0_name_all),
		(1u8, &mut tier1_cross),
		(2u8, &mut tier2_dir_only),
	] {
		if pool.len() >= score_budget {
			break;
		}
		let remaining = score_budget - pool.len();
		if tier.len() > remaining {
			tier.select_nth_unstable_by_key(remaining, |&(len, id)| (len, id));
			pool.extend(tier[..remaining].iter().map(|&(_, id)| (tier_id, id)));
		} else {
			pool.extend(tier.iter().map(|&(_, id)| (tier_id, id)));
		}
	}

	let mut matcher = Matcher::new(MatchConfig {
		profile: MatchProfile::Path,
		fuzzy_pinyin: fuzzy,
	});
	let mut scored: Vec<(u32, u32)> = Vec::with_capacity(pool.len().min(candidate_cap * 2));

	for (tier_id, id) in pool {
		let idx = id as usize;
		let name = index.name(idx);
		if tier_id == 0 {
			let fields = [MatchField {
				text: name,
				graph: None,
				weight: FIELD_WEIGHT_FULL,
			}];
			if let Some(matched) = matcher.match_fields(raw_query, &fields) {
				scored.push((matched.score, id));
				continue;
			}
			// If a non-ASCII filename passed `char_mask` but failed full pinyin match
			// alone, fall through to evaluate filename + relative parent directory.
		}

		if let Some(rel_dir) = index.rel_parent_dir(idx) {
			let fields = [
				MatchField {
					text: name,
					graph: None,
					weight: FIELD_WEIGHT_FULL,
				},
				MatchField {
					text: &rel_dir,
					graph: None,
					weight: FILE_DIR_FIELD_WEIGHT,
				},
			];
			if let Some(matched) = matcher.match_fields(raw_query, &fields) {
				scored.push((matched.score, id));
			}
		}
	}

	if scored.len() > candidate_cap {
		scored.select_nth_unstable_by(candidate_cap, |a, b| {
			b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1))
		});
		scored.truncate(candidate_cap);
	}
	scored.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

	materialize_records(index, &scored, home_dir, stat_cap)
}

fn materialize_records(
	index: &FileIndex,
	scored: &[(u32, u32)],
	home_dir: Option<&Path>,
	stat_cap: usize,
) -> Vec<IndexRecord> {
	let mut out = Vec::with_capacity(scored.len());
	for (rank, &(_, id)) in scored.iter().enumerate() {
		let idx = id as usize;
		let path = index.full_path(idx);
		let name = index.name(idx);
		if rank < stat_cap {
			out.push(path_to_record_with_home(&path, name, home_dir));
		} else {
			out.push(crate::files::path_to_record_without_stat(
				&path,
				name,
				home_dir,
				index.nodes[idx].is_dir(),
			));
		}
	}
	out
}

/// Classifies an ASCII lowercase needle against an ASCII haystack into quality tiers:
/// - `0`: exact case-insensitive match
/// - `1`: prefix match
/// - `2`: contiguous substring match
/// - `3`: scattered subsequence match
/// - `None`: no subsequence match
#[inline]
fn classify_ascii_match(lower_needle: &[u8], haystack: &[u8]) -> Option<u8> {
	if lower_needle.is_empty() {
		return Some(0);
	}
	if haystack.len() < lower_needle.len() {
		return None;
	}

	// Fast prefix / exact check.
	if haystack[..lower_needle.len()]
		.iter()
		.zip(lower_needle.iter())
		.all(|(&h, &n)| h.to_ascii_lowercase() == n)
	{
		return Some(if haystack.len() == lower_needle.len() {
			0
		} else {
			1
		});
	}

	// Contiguous substring check.
	let first = lower_needle[0];
	let last_start = haystack.len() - lower_needle.len();
	for start in 1..=last_start {
		if haystack[start].to_ascii_lowercase() == first
			&& haystack[start + 1..start + lower_needle.len()]
				.iter()
				.zip(lower_needle[1..].iter())
				.all(|(&h, &n)| h.to_ascii_lowercase() == n)
		{
			return Some(2);
		}
	}

	// Fallback subsequence check.
	if is_ascii_subseq_ci(lower_needle, haystack) {
		Some(3)
	} else {
		None
	}
}

#[inline]
fn is_ascii_subseq_ci(lower_needle: &[u8], haystack: &[u8]) -> bool {
	let mut it = haystack.iter();
	for &n in lower_needle {
		if !it.any(|&h| h.to_ascii_lowercase() == n) {
			return false;
		}
	}
	true
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn single_and_multi_term_and_pinyin_queries_rank_accurately() {
		let mut idx = FileIndex::new();
		let root = idx.push_root(Path::new("/Users/dev")).unwrap();
		let proj = idx.push_child(root, "Projects", true).unwrap();
		let ash = idx.push_child(proj, "ashley", true).unwrap();
		let crates = idx.push_child(ash, "crates", true).unwrap();
		let core = idx.push_child(crates, "ashley-core", true).unwrap();
		let _ = idx.push_child(core, "Cargo.toml", false).unwrap();
		let docs = idx.push_child(ash, "docs", true).unwrap();
		let _ = idx.push_child(docs, "本地文件.md", false).unwrap();

		let mut narrow = None;
		let pinyin_hits = search_index(
			&idx,
			"wenjian",
			FuzzyPinyin::default(),
			Some(Path::new("/Users/dev")),
			10,
			Some(&mut narrow),
		);
		assert_eq!(pinyin_hits.len(), 1);
		assert_eq!(pinyin_hits[0].title, "本地文件.md");

		// Progressive narrowing from `ash` -> `ashley`.
		let hits1 = search_index(
			&idx,
			"ash",
			FuzzyPinyin::default(),
			Some(Path::new("/Users/dev")),
			10,
			Some(&mut narrow),
		);
		assert!(hits1.iter().any(|r| r.title == "ashley"));
		assert!(narrow.is_some());

		let hits2 = search_index(
			&idx,
			"ashley",
			FuzzyPinyin::default(),
			Some(Path::new("/Users/dev")),
			10,
			Some(&mut narrow),
		);
		assert!(hits2.iter().any(|r| r.title == "ashley"));
		assert!(hits2.iter().any(|r| r.title == "ashley-core"));

		// Multi-term cross-field query combining parent dir + filename.
		let cross = search_index(
			&idx,
			"ashley cargo",
			FuzzyPinyin::default(),
			Some(Path::new("/Users/dev")),
			10,
			None,
		);
		assert!(cross.iter().any(|r| r.title == "Cargo.toml"));
	}
}
