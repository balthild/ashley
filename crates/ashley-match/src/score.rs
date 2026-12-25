//! Query scoring, ranking signals, and matched character spans.
//!
//! Scores favour contiguous full-pinyin prefixes, consecutive initials, and
//! Latin word boundaries while penalising scattered cross-syllable skips.
//! Bilingual aliases compete by taking the best score across all names.

use std::ops::Range;

use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config as NucleoConfig, Matcher as NucleoMatcher, Utf32Str};

use crate::pinyin::{FuzzyPinyin, NodeKind, SyllableMatchKind, TextGraph, syllable_transitions};

/// Target domain tuning for Latin fuzzy matching.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MatchProfile {
	/// Application names, window titles, and commands (prefix-biased).
	#[default]
	Default,
	/// File system paths (boosts path-separator boundaries).
	Path,
}

/// Configuration for [`Matcher`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MatchConfig {
	/// Target scoring profile.
	pub profile: MatchProfile,
	/// Optional fuzzy-sound equivalences for pinyin matching.
	pub fuzzy_pinyin: FuzzyPinyin,
}

/// Result of matching a query against a single candidate string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchResult {
	/// Higher scores rank earlier. Comparable across pinyin and Latin aliases.
	pub score: u32,
	/// Merged, non-overlapping UTF-8 byte ranges in the matched candidate string.
	pub spans: Vec<Range<usize>>,
}

/// Result of matching a query against a candidate's primary name and aliases.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AliasMatch {
	/// Index of the winning alias (`0` is the primary display label).
	pub alias_index: usize,
	/// Winning score.
	pub score: u32,
	/// Highlight spans in UTF-8 byte offsets of the winning alias string.
	pub spans: Vec<Range<usize>>,
}

struct CachedQuery {
	trimmed: String,
	pattern: Pattern,
	normalized_pinyin: String,
}

/// Reusable bilingual fuzzy matcher.
///
/// Holds reusable scratch buffers for `nucleo-matcher`, pinyin DP evaluation,
/// and the compiled pattern for the active query so callers can score thousands
/// of index records without per-item query reparsing or DP allocations.
pub struct Matcher {
	config: MatchConfig,
	nucleo: NucleoMatcher,
	utf32_buf: Vec<char>,
	indices_buf: Vec<u32>,
	dp_memo: Vec<MemoEntry>,
	cached_query: Option<CachedQuery>,
}

impl Default for Matcher {
	fn default() -> Self {
		Self::new(MatchConfig::default())
	}
}

impl Matcher {
	/// Creates a new matcher with the given configuration.
	pub fn new(config: MatchConfig) -> Self {
		let mut nucleo_config = NucleoConfig::DEFAULT;
		nucleo_config.prefer_prefix = true;
		if config.profile == MatchProfile::Path {
			nucleo_config = nucleo_config.match_paths();
		}
		Self {
			config,
			nucleo: NucleoMatcher::new(nucleo_config),
			utf32_buf: Vec::new(),
			indices_buf: Vec::new(),
			dp_memo: Vec::new(),
			cached_query: None,
		}
	}

	/// Matches `query` against a single candidate string.
	///
	/// Empty/whitespace queries return `Some(MatchResult { score: 0, spans: [] })`.
	pub fn match_text(&mut self, query: &str, candidate: &str) -> Option<MatchResult> {
		let graph = TextGraph::new(candidate);
		self.match_compiled(query, candidate, &graph)
	}

	/// Matches `query` against a candidate paired with its precompiled [`TextGraph`].
	pub fn match_compiled(
		&mut self,
		query: &str,
		candidate: &str,
		graph: &TextGraph,
	) -> Option<MatchResult> {
		let trimmed = query.trim();
		if trimmed.is_empty() {
			return Some(MatchResult {
				score: 0,
				spans: Vec::new(),
			});
		}

		self.ensure_query_cached(trimmed);
		let cached = self
			.cached_query
			.as_ref()
			.expect("cached query initialized by ensure_query_cached");

		let latin = score_latin(
			&cached.pattern,
			&cached.trimmed,
			candidate,
			&mut self.nucleo,
			&mut self.utf32_buf,
			&mut self.indices_buf,
		);
		let pinyin = if graph.has_han() {
			score_pinyin_graph(
				&cached.normalized_pinyin,
				graph,
				&self.config.fuzzy_pinyin,
				&mut self.dp_memo,
			)
		} else {
			None
		};

		match (latin, pinyin) {
			(Some(a), Some(b)) => Some(if b.score >= a.score { b } else { a }),
			(Some(a), None) => Some(a),
			(None, Some(b)) => Some(b),
			(None, None) => None,
		}
	}

	/// Evaluates `query` against all aliases of an item and returns the highest score.
	///
	/// Ties prefer the earlier alias (so primary display names win over secondary aliases).
	pub fn match_aliases<S: AsRef<str>>(&mut self, query: &str, aliases: &[S]) -> Option<AliasMatch> {
		let mut best: Option<AliasMatch> = None;

		for (alias_index, alias) in aliases.iter().enumerate() {
			let text = alias.as_ref();
			if let Some(matched) = self.match_text(query, text) {
				let is_better = best
					.as_ref()
					.is_none_or(|current| matched.score > current.score);
				if is_better {
					best = Some(AliasMatch {
						alias_index,
						score: matched.score,
						spans: matched.spans,
					});
				}
			}
		}

		best
	}

	fn ensure_query_cached(&mut self, trimmed: &str) {
		if let Some(cached) = self.cached_query.as_mut() {
			if cached.trimmed == trimmed {
				return;
			}
			cached.trimmed.clear();
			cached.trimmed.push_str(trimmed);
			cached.pattern = Pattern::parse(trimmed, CaseMatching::Smart, Normalization::Smart);
			cached.normalized_pinyin = normalize_query(trimmed);
		} else {
			self.cached_query = Some(CachedQuery {
				trimmed: trimmed.to_owned(),
				pattern: Pattern::parse(trimmed, CaseMatching::Smart, Normalization::Smart),
				normalized_pinyin: normalize_query(trimmed),
			});
		}
	}
}

fn score_latin(
	pattern: &Pattern,
	query: &str,
	candidate: &str,
	nucleo: &mut NucleoMatcher,
	utf32_buf: &mut Vec<char>,
	indices_buf: &mut Vec<u32>,
) -> Option<MatchResult> {
	utf32_buf.clear();
	indices_buf.clear();

	let haystack = Utf32Str::new(candidate, utf32_buf);
	let raw_score = pattern.indices(haystack, nucleo, indices_buf)?;

	// Reward exact case-insensitive matches and tight coverage so short exact
	// names outrank longer candidates containing the same prefix.
	let mut score = raw_score;
	if candidate.eq_ignore_ascii_case(query) {
		score = score.saturating_add(BONUS_EXACT_MATCH);
	}

	indices_buf.sort_unstable();
	indices_buf.dedup();
	let spans = char_indices_to_byte_spans(candidate, indices_buf);

	Some(MatchResult { score, spans })
}

// MARK: Scoring constants (calibrated to nucleo-matcher's SCORE_MATCH = 16 scale)

const SCORE_MATCH: i32 = 16;
const BONUS_START_PREFIX: i32 = 30;
const BONUS_START_BOUNDARY: i32 = 14;
const PENALTY_LEAD_SKIP: i32 = 4;
const MAX_LEAD_PENALTY: i32 = 24;

const BONUS_EXACT_RAW: i32 = 12;
const BONUS_EXACT_HAN: i32 = 6;
const BONUS_FULL_SYLLABLE: i32 = 14;
const BONUS_DIGRAPH_INITIAL: i32 = 10;
const BONUS_PREFIX_SYLLABLE: i32 = 8;
const BONUS_INITIAL: i32 = 6;
const PENALTY_FUZZY_STEP: i32 = 4;

const BONUS_CONSECUTIVE: i32 = 10;
const PENALTY_SEPARATOR_SKIP: i32 = 2;
const PENALTY_GAP_START: i32 = 14;
const PENALTY_GAP_EXTENSION: i32 = 8;

const BONUS_FULL_COVERAGE: i32 = 12;
const BONUS_EXACT_MATCH: u32 = 24;
const MAX_TRAILING_PENALTY: i32 = 8;
const MAX_CONSECUTIVE_INTERNAL_SKIPS: usize = 4;

// DP states encoded as `0..NUM_DP_STATES`:
// - 0: no character matched yet (leading skip)
// - 1: previous node matched (next match is consecutive)
// - 2: in gap after separator/query-space (0 non-separator skips)
// - 3..=6: in gap with 1..=MAX_CONSECUTIVE_INTERNAL_SKIPS consecutive non-separator skips
const STATE_UNSTARTED: usize = 0;
const STATE_CONSECUTIVE: usize = 1;
const STATE_GAP_BASE: usize = 2;
const NUM_DP_STATES: usize = STATE_GAP_BASE + MAX_CONSECUTIVE_INTERNAL_SKIPS + 1;

/// Compact 8-byte DP cell storing the best score and backpointer for
/// `(node_idx, query_byte, state)`. Every non-terminal transition advances
/// `node_idx` by exactly 1, so only `next_q` needs to be stored.
#[derive(Debug, Clone, Copy)]
struct MemoEntry {
	/// Best score reachable from this state to the end of the query, or `i32::MIN` if impossible.
	score: i32,
	/// Next query byte offset chosen by the optimal transition.
	next_q: u16,
	/// Next DP state chosen by the optimal transition.
	next_state: u8,
	/// Whether the current node was matched by the optimal transition.
	matched_here: bool,
}

const _: () = assert!(std::mem::size_of::<MemoEntry>() == 8);

impl MemoEntry {
	const UNCOMPUTED: Self = Self {
		score: i32::MAX,
		next_q: 0,
		next_state: 0,
		matched_here: false,
	};

	const IMPOSSIBLE: Self = Self {
		score: i32::MIN,
		next_q: 0,
		next_state: 0,
		matched_here: false,
	};
}

/// Scores a pre-normalized `query` against a Han or mixed [`TextGraph`] using
/// memoized DP over `(node_idx, query_byte, dp_state)` with a reusable scratch table.
fn score_pinyin_graph(
	normalized: &str,
	graph: &TextGraph,
	fuzzy: &FuzzyPinyin,
	memo: &mut Vec<MemoEntry>,
) -> Option<MatchResult> {
	if normalized.is_empty() {
		return Some(MatchResult {
			score: 0,
			spans: Vec::new(),
		});
	}

	let nodes = graph.nodes();
	if nodes.is_empty() {
		return None;
	}

	let q_bytes = normalized.as_bytes();
	let q_len = q_bytes.len();
	if q_len > usize::from(u16::MAX) {
		return None;
	}
	let n_nodes = nodes.len();
	let q_stride = q_len + 1;
	let table_len = (n_nodes + 1)
		.checked_mul(q_stride)?
		.checked_mul(NUM_DP_STATES)?;
	memo.clear();
	memo.resize(table_len, MemoEntry::UNCOMPUTED);

	let ctx = DpContext {
		nodes,
		query: normalized,
		fuzzy,
		q_stride,
	};

	let best = solve_dp(&ctx, 0, 0, STATE_UNSTARTED, memo);
	if best.score <= 0 {
		return None;
	}

	// Reconstruct matched node byte spans directly from stored backpointers.
	let mut spans = Vec::new();
	let mut node_i = 0usize;
	let mut q_pos = 0usize;
	let mut state = STATE_UNSTARTED;
	let mut matched_count = 0usize;
	let total_non_sep = nodes.iter().filter(|n| !n.is_separator).count();

	while q_pos < q_len && node_i < n_nodes {
		let mut crossed_space = false;
		while q_pos < q_len && q_bytes[q_pos] == b' ' {
			q_pos += 1;
			crossed_space = true;
		}
		if crossed_space && state == STATE_CONSECUTIVE {
			state = STATE_GAP_BASE;
		}
		if q_pos == q_len {
			break;
		}

		let idx = (node_i * q_stride + q_pos) * NUM_DP_STATES + state;
		let entry = memo[idx];
		if entry.score == i32::MIN || entry.score == i32::MAX {
			return None;
		}

		if entry.matched_here {
			let node = &nodes[node_i];
			push_or_merge_span(&mut spans, node.byte_start..node.byte_end);
			matched_count += 1;
		}

		node_i += 1;
		q_pos = usize::from(entry.next_q);
		state = usize::from(entry.next_state);
	}

	if spans.is_empty() {
		return None;
	}

	let mut final_score = best.score;
	if matched_count == total_non_sep && total_non_sep > 0 {
		final_score += BONUS_FULL_COVERAGE;
	} else {
		let unmatched = total_non_sep.saturating_sub(matched_count);
		final_score -= (unmatched as i32).min(MAX_TRAILING_PENALTY);
	}

	if final_score <= 0 {
		return None;
	}

	Some(MatchResult {
		score: final_score as u32,
		spans,
	})
}

struct DpContext<'a> {
	nodes: &'a [crate::pinyin::GraphNode],
	query: &'a str,
	fuzzy: &'a FuzzyPinyin,
	q_stride: usize,
}

fn solve_dp(
	ctx: &DpContext<'_>,
	node_i: usize,
	mut q_pos: usize,
	mut state: usize,
	memo: &mut [MemoEntry],
) -> MemoEntry {
	let q_bytes = ctx.query.as_bytes();
	let q_len = q_bytes.len();

	// Whitespace in the query acts as an explicit word-jump token separator.
	let mut crossed_query_space = false;
	while q_pos < q_len && q_bytes[q_pos] == b' ' {
		q_pos += 1;
		crossed_query_space = true;
	}
	if crossed_query_space && state == STATE_CONSECUTIVE {
		state = STATE_GAP_BASE;
	}

	if q_pos == q_len {
		return MemoEntry {
			score: 0,
			next_q: q_pos as u16,
			next_state: state as u8,
			matched_here: false,
		};
	}

	if node_i == ctx.nodes.len() {
		return MemoEntry::IMPOSSIBLE;
	}

	let memo_idx = (node_i * ctx.q_stride + q_pos) * NUM_DP_STATES + state;
	if memo[memo_idx].score != i32::MAX {
		return memo[memo_idx];
	}

	let node = &ctx.nodes[node_i];
	let mut best = MemoEntry::IMPOSSIBLE;

	// Option A: skip this candidate node.
	let (allow_skip, next_skip_state, skip_penalty) = if state == STATE_UNSTARTED {
		(true, STATE_UNSTARTED, 0)
	} else if node.is_separator {
		(true, STATE_GAP_BASE, PENALTY_SEPARATOR_SKIP)
	} else if state == STATE_CONSECUTIVE {
		(
			true,
			STATE_GAP_BASE + 1,
			PENALTY_GAP_START + PENALTY_GAP_EXTENSION,
		)
	} else {
		let current_skips = state - STATE_GAP_BASE;
		if current_skips < MAX_CONSECUTIVE_INTERNAL_SKIPS {
			let penalty = if current_skips == 0 {
				PENALTY_GAP_START + PENALTY_GAP_EXTENSION
			} else {
				PENALTY_GAP_EXTENSION
			};
			(true, state + 1, penalty)
		} else {
			(false, state, 0)
		}
	};

	if allow_skip {
		let tail = solve_dp(ctx, node_i + 1, q_pos, next_skip_state, memo);
		if tail.score != i32::MIN {
			let candidate_score = tail.score - skip_penalty;
			if candidate_score > best.score {
				best = MemoEntry {
					score: candidate_score,
					next_q: q_pos as u16,
					next_state: next_skip_state as u8,
					matched_here: false,
				};
			}
		}
	}

	// Option B: match this candidate node against the query at `q_pos`.
	let remaining = &ctx.query[q_pos..];
	let position_bonus = if state == STATE_UNSTARTED {
		if node_i == 0 {
			BONUS_START_PREFIX
		} else if node.is_boundary {
			BONUS_START_BOUNDARY - ((node_i as i32) * PENALTY_LEAD_SKIP / 2).min(MAX_LEAD_PENALTY)
		} else {
			-((node_i as i32) * PENALTY_LEAD_SKIP).min(MAX_LEAD_PENALTY)
		}
	} else if state == STATE_CONSECUTIVE {
		BONUS_CONSECUTIVE
	} else if node.is_boundary {
		BONUS_START_BOUNDARY / 2
	} else {
		0
	};

	// B1: Exact raw character match (works for direct Han input and literal Latin/digits).
	if let Some(q_char) = remaining.chars().next()
		&& q_char == node.lower
	{
		let consumed = q_char.len_utf8();
		let char_bonus = if matches!(node.kind, NodeKind::Han(_)) {
			BONUS_EXACT_RAW + BONUS_EXACT_HAN
		} else {
			BONUS_EXACT_RAW
		};
		let step_score = SCORE_MATCH + char_bonus + position_bonus;
		let tail = solve_dp(ctx, node_i + 1, q_pos + consumed, STATE_CONSECUTIVE, memo);
		if tail.score != i32::MIN {
			let total = step_score + tail.score;
			if total > best.score {
				best = MemoEntry {
					score: total,
					next_q: (q_pos + consumed) as u16,
					next_state: STATE_CONSECUTIVE as u8,
					matched_here: true,
				};
			}
		}
	}

	// B2: Pinyin syllable transitions on Han nodes for ASCII alphabetic query prefixes.
	if let NodeKind::Han(syllables) = &node.kind {
		let token_len = ascii_alpha_prefix_len(remaining);
		if token_len > 0 {
			for &syllable in syllables {
				for step in syllable_transitions(syllable, remaining, token_len, ctx.fuzzy) {
					let kind_bonus = match step.kind {
						SyllableMatchKind::Full => BONUS_FULL_SYLLABLE,
						SyllableMatchKind::DigraphInitial => BONUS_DIGRAPH_INITIAL,
						SyllableMatchKind::Prefix => BONUS_PREFIX_SYLLABLE,
						SyllableMatchKind::Initial => BONUS_INITIAL,
					};
					let fuzzy_penalty = if step.used_fuzzy {
						PENALTY_FUZZY_STEP
					} else {
						0
					};
					let step_score = (step.consumed_bytes as i32) * SCORE_MATCH + kind_bonus + position_bonus
						- fuzzy_penalty;

					let tail = solve_dp(
						ctx,
						node_i + 1,
						q_pos + step.consumed_bytes,
						STATE_CONSECUTIVE,
						memo,
					);
					if tail.score != i32::MIN {
						let total = step_score + tail.score;
						if total > best.score {
							best = MemoEntry {
								score: total,
								next_q: (q_pos + step.consumed_bytes) as u16,
								next_state: STATE_CONSECUTIVE as u8,
								matched_here: true,
							};
						}
					}
				}
			}
		}
	}

	memo[memo_idx] = best;
	best
}

fn normalize_query(query: &str) -> String {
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

fn ascii_alpha_prefix_len(text: &str) -> usize {
	text
		.bytes()
		.take_while(|byte| byte.is_ascii_alphabetic())
		.count()
}

fn push_or_merge_span(spans: &mut Vec<Range<usize>>, next: Range<usize>) {
	if let Some(last) = spans.last_mut()
		&& last.end == next.start
	{
		last.end = next.end;
		return;
	}
	spans.push(next);
}

fn char_indices_to_byte_spans(text: &str, char_indices: &[u32]) -> Vec<Range<usize>> {
	if char_indices.is_empty() {
		return Vec::new();
	}

	let mut spans = Vec::new();
	let mut cursor = 0usize;
	for (char_idx, (byte_start, ch)) in text.char_indices().enumerate() {
		if cursor >= char_indices.len() {
			break;
		}
		if char_idx as u32 == char_indices[cursor] {
			push_or_merge_span(&mut spans, byte_start..byte_start + ch.len_utf8());
			cursor += 1;
		}
	}
	spans
}

#[cfg(test)]
mod tests {
	use super::*;

	fn highlight_slices<'a>(text: &'a str, spans: &[Range<usize>]) -> Vec<&'a str> {
		spans.iter().map(|r| &text[r.clone()]).collect()
	}

	#[test]
	fn matches_full_pinyin_prefixes_and_initials() {
		let mut matcher = Matcher::default();

		let full = matcher.match_text("weixin", "微信").expect("full pinyin");
		assert_eq!(highlight_slices("微信", &full.spans), vec!["微信"]);

		let partial = matcher.match_text("weixi", "微信").expect("tail prefix");
		assert_eq!(highlight_slices("微信", &partial.spans), vec!["微信"]);

		let initials = matcher.match_text("wx", "微信").expect("initials");
		assert_eq!(highlight_slices("微信", &initials.spans), vec!["微信"]);

		let digraph = matcher.match_text("zhg", "中国").expect("digraph initial");
		assert_eq!(highlight_slices("中国", &digraph.spans), vec!["中国"]);
	}

	#[test]
	fn resolves_common_polyphones_naturally() {
		let mut matcher = Matcher::default();

		assert!(matcher.match_text("chongqing", "重庆").is_some());
		assert!(matcher.match_text("chongqi", "重启").is_some());
		assert!(matcher.match_text("zhongxin", "重心").is_some());
		assert!(matcher.match_text("yinhang", "银行").is_some());
		assert!(matcher.match_text("yinyue", "音乐").is_some());
		assert!(matcher.match_text("kuaile", "快乐").is_some());
		assert!(matcher.match_text("tiaoshi", "调试").is_some());
		assert!(matcher.match_text("shoucang", "收藏").is_some());
		assert!(matcher.match_text("lvse", "绿色").is_some());
		assert!(matcher.match_text("luse", "绿色").is_some());
	}

	#[test]
	fn rejects_mid_syllable_and_bogus_splits() {
		let mut matcher = Matcher::default();

		// Mid-syllable substring must not match.
		assert!(matcher.match_text("ong", "中国").is_none());
		// Mid-token broken syllable split must not match.
		assert!(matcher.match_text("wex", "微信").is_none());
	}

	#[test]
	fn penalizes_scattered_skips_and_prefers_contiguous_prefixes() {
		let mut matcher = Matcher::default();

		let exact_initials = matcher.match_text("wx", "微信").unwrap();
		let longer_prefix = matcher.match_text("wx", "微信读书").unwrap();
		let mid_string = matcher.match_text("wx", "企业微信").unwrap();
		let one_gap = matcher.match_text("wx", "无敌信息").unwrap();

		assert_eq!(
			highlight_slices("无敌信息", &one_gap.spans),
			vec!["无", "信"]
		);
		assert!(exact_initials.score > longer_prefix.score);
		assert!(longer_prefix.score > one_gap.score);
		assert!(exact_initials.score > mid_string.score);

		// Deeply scattered skip beyond the consecutive-skip cap is rejected.
		assert!(matcher.match_text("wx", "文件管理器辅助配置修复").is_none());
	}

	#[test]
	fn supports_mixed_latin_and_han_queries() {
		let mut matcher = Matcher::default();

		let mixed_han = matcher.match_text("微x", "微信").expect("han + pinyin");
		assert_eq!(highlight_slices("微信", &mixed_han.spans), vec!["微信"]);

		let mixed_app = matcher
			.match_text("vs sz", "VS Code 设置")
			.expect("latin + pinyin");
		assert_eq!(
			highlight_slices("VS Code 设置", &mixed_app.spans),
			vec!["VS", "设置"]
		);

		let direct_han = matcher.match_text("设置", "系统设置").expect("direct han");
		assert_eq!(
			highlight_slices("系统设置", &direct_han.spans),
			vec!["设置"]
		);
	}

	#[test]
	fn bilingual_aliases_compete_on_unified_scale() {
		let mut matcher = Matcher::default();
		let aliases = ["微信", "WeChat"];

		let by_en = matcher.match_aliases("wechat", &aliases).unwrap();
		assert_eq!(by_en.alias_index, 1);
		assert_eq!(highlight_slices("WeChat", &by_en.spans), vec!["WeChat"]);

		let by_zh = matcher.match_aliases("weixin", &aliases).unwrap();
		assert_eq!(by_zh.alias_index, 0);
		assert_eq!(highlight_slices("微信", &by_zh.spans), vec!["微信"]);

		// Exact Latin vs exact Pinyin scores sit in the same ballpark.
		let diff = by_en.score.abs_diff(by_zh.score);
		assert!(diff < 40, "en={} zh={}", by_en.score, by_zh.score);
	}

	#[test]
	fn optional_fuzzy_pinyin_matches_when_enabled() {
		let mut strict = Matcher::default();
		assert!(strict.match_text("zongguo", "中国").is_none());

		let mut fuzzy = Matcher::new(MatchConfig {
			profile: MatchProfile::Default,
			fuzzy_pinyin: FuzzyPinyin {
				zh_z: true,
				..FuzzyPinyin::default()
			},
		});
		let fuzzy_hit = fuzzy.match_text("zongguo", "中国").expect("fuzzy zh<->z");
		let exact_hit = fuzzy.match_text("zhongguo", "中国").expect("exact");
		assert!(exact_hit.score > fuzzy_hit.score);
	}

	#[test]
	fn latin_matcher_favors_word_boundaries() {
		let mut matcher = Matcher::default();
		let acronym = matcher.match_text("vsc", "Visual Studio Code").unwrap();
		let scattered = matcher.match_text("vsc", "aversion_score").unwrap();
		assert!(acronym.score > scattered.score);
	}

	#[test]
	fn reusing_matcher_across_queries_and_dp_tables_matches_fresh_matcher() {
		let mut shared = Matcher::default();
		let cases = [
			("wx", "微信"),
			("wx", "企业微信"),
			("weixin", "微信读书"),
			("weixi", "微信"),
			("vsc", "Visual Studio Code"),
			("vsc", "VS Code 设置"),
			("sz", "系统设置"),
			("chongqing", "重庆"),
		];
		for (query, candidate) in cases {
			let mut fresh = Matcher::default();
			assert_eq!(
				shared.match_text(query, candidate),
				fresh.match_text(query, candidate),
				"mismatch for query={query:?} candidate={candidate:?}"
			);
		}
	}
}
