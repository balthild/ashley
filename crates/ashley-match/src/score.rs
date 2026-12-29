//! Query scoring, ranking signals, and matched character spans.
//!
//! Scores favour contiguous full-pinyin prefixes, consecutive initials, and
//! Latin word boundaries while penalising scattered cross-syllable skips.
//! Bilingual aliases compete by taking the best score across all names.

use std::ops::Range;

use nucleo_matcher::pattern::{Atom, AtomKind, CaseMatching, Normalization};
use nucleo_matcher::{Config as NucleoConfig, Matcher as NucleoMatcher, Utf32Str};

use crate::pinyin::{FuzzyPinyin, NodeKind, SyllableMatchKind, TextGraph, syllable_transitions};

/// Full weight scale (`1.0x`) for [`MatchField::weight`].
pub const FIELD_WEIGHT_FULL: u32 = 100;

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

/// One searchable field belonging to a multi-field candidate record.
#[derive(Debug, Clone, Copy)]
pub struct MatchField<'a> {
	/// Raw candidate text for this field.
	pub text: &'a str,
	/// Optional precompiled syllable graph for `text`.
	///
	/// When `None`, [`Matcher::match_fields`] compiles a temporary graph on demand.
	pub graph: Option<&'a TextGraph>,
	/// Relative score weight in percent (`100` = [`FIELD_WEIGHT_FULL`], `55` = `0.55x`).
	pub weight: u32,
}

/// Highlight spans and weighted score contributed by a single matched field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldMatch {
	/// Index into the input `fields` slice passed to [`Matcher::match_fields`].
	pub field_index: usize,
	/// Weighted score contributed by terms matched on this field.
	pub score: u32,
	/// Merged, non-overlapping UTF-8 byte ranges in this field's text.
	pub spans: Vec<Range<usize>>,
}

/// Result of matching a (possibly multi-term) query across multiple fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultiFieldMatch {
	/// Combined ranking score across all matched terms.
	pub score: u32,
	/// Winning field index when all query terms matched within one field, or `None`
	/// when terms were satisfied across multiple fields.
	pub single_field_index: Option<usize>,
	/// Highlight spans on field `0` when field `0` independently matched every query term.
	///
	/// Lets callers prefer primary-title highlights when a secondary alias outscores
	/// field `0` while highlighting the exact same text.
	pub primary_full_spans: Option<Vec<Range<usize>>>,
	/// Per-field highlight spans for every field participating in the winning match,
	/// ordered by `field_index`.
	pub fields: Vec<FieldMatch>,
}

struct CachedTerm {
	atom: Atom,
	normalized_pinyin: String,
}

struct CachedQuery {
	trimmed: String,
	terms: Vec<CachedTerm>,
}

#[derive(Debug, Clone)]
struct TermHit {
	score: i32,
	spans: Vec<Range<usize>>,
	used_pinyin: bool,
}

/// Reusable bilingual fuzzy matcher.
///
/// Holds reusable scratch buffers for `nucleo-matcher`, pinyin DP evaluation,
/// and the compiled atoms for the active query so callers can score thousands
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
	/// Whitespace-separated terms are evaluated with AND semantics in any order.
	/// Empty/whitespace queries return `Some(MatchResult { score: 0, spans: [] })`.
	pub fn match_text(&mut self, query: &str, candidate: &str) -> Option<MatchResult> {
		let graph = TextGraph::new(candidate);
		self.match_compiled(query, candidate, &graph)
	}

	/// Scores `query` against a single candidate string without allocating
	/// highlight spans on the single-term ASCII fast path.
	///
	/// Produces the exact same `Some(score)` / `None` result as
	/// [`Self::match_text`] and is designed for high-volume pre-ranking over
	/// persistent file indexes before final highlight computation.
	pub fn score_text(&mut self, query: &str, candidate: &str) -> Option<u32> {
		let trimmed = query.trim();
		if trimmed.is_empty() {
			return Some(0);
		}

		self.ensure_query_cached(trimmed);
		let cached = self
			.cached_query
			.as_ref()
			.expect("cached query initialized by ensure_query_cached");
		if cached.terms.len() == 1 && candidate.is_ascii() {
			let term = &cached.terms[0];
			let raw_score = term
				.atom
				.score(Utf32Str::Ascii(candidate.as_bytes()), &mut self.nucleo)?;
			let mut total_score = i32::from(raw_score);
			if eq_ignore_ascii_case_collapsed(candidate, cached.trimmed.as_str()) {
				total_score = total_score.saturating_add(BONUS_EXACT_MATCH as i32);
			}
			return (total_score > 0).then_some(total_score as u32);
		}

		self.match_text(query, candidate).map(|m| m.score)
	}

	/// Matches `query` against a candidate paired with its precompiled [`TextGraph`].
	///
	/// Whitespace-separated terms are evaluated with AND semantics in any order.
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
		let n_terms = self
			.cached_query
			.as_ref()
			.expect("cached query initialized by ensure_query_cached")
			.terms
			.len();

		if n_terms == 1 {
			let hit = self.score_cached_term(0, candidate, graph)?;
			let full_query = self
				.cached_query
				.as_ref()
				.expect("cached query initialized")
				.trimmed
				.as_str();
			return finalize_field_hits(candidate, graph, Some(full_query), &[hit]);
		}

		let mut hits = Vec::with_capacity(n_terms);
		for term_idx in 0..n_terms {
			let hit = self.score_cached_term(term_idx, candidate, graph)?;
			hits.push(hit);
		}
		let full_query = self
			.cached_query
			.as_ref()
			.expect("cached query initialized")
			.trimmed
			.as_str();
		finalize_field_hits(candidate, graph, Some(full_query), &hits)
	}

	/// Evaluates `query` against all aliases of an item and returns the highest single-alias score.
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

	/// Matches `query` across multiple weighted fields with cross-field AND semantics.
	///
	/// Every whitespace-separated query term must match at least one field. When a
	/// single full-weight field matches every term, it receives a cohesion bonus so
	/// single-field matches naturally outrank scattered cross-field matches.
	pub fn match_fields(
		&mut self,
		query: &str,
		fields: &[MatchField<'_>],
	) -> Option<MultiFieldMatch> {
		if fields.is_empty() {
			return None;
		}

		let trimmed = query.trim();
		if trimmed.is_empty() {
			return Some(MultiFieldMatch {
				score: 0,
				single_field_index: Some(0),
				primary_full_spans: None,
				fields: Vec::new(),
			});
		}

		self.ensure_query_cached(trimmed);
		let n_terms = self
			.cached_query
			.as_ref()
			.expect("cached query initialized by ensure_query_cached")
			.terms
			.len();
		let n_fields = fields.len();

		// Compile missing graphs once per field rather than once per term.
		let owned_graphs: Vec<Option<TextGraph>> = fields
			.iter()
			.map(|field| {
				if field.graph.is_some() {
					None
				} else {
					Some(TextGraph::new(field.text))
				}
			})
			.collect();

		let field_graph = |idx: usize| -> &TextGraph {
			fields[idx]
				.graph
				.unwrap_or_else(|| owned_graphs[idx].as_ref().expect("compiled graph"))
		};

		if n_terms == 1 {
			let mut best_idx: Option<usize> = None;
			let mut best_score = 0u32;
			let mut best_spans: Vec<Range<usize>> = Vec::new();
			let mut primary_full_spans: Option<Vec<Range<usize>>> = None;

			for (field_idx, field) in fields.iter().enumerate() {
				let graph = field_graph(field_idx);
				let Some(hit) = self.score_cached_term(0, field.text, graph) else {
					continue;
				};
				let full_query = self
					.cached_query
					.as_ref()
					.expect("cached query initialized")
					.trimmed
					.as_str();
				let Some(res) = finalize_field_hits(field.text, graph, Some(full_query), &[hit]) else {
					continue;
				};
				let weighted = scale_score(res.score, field.weight);
				if field_idx == 0 {
					primary_full_spans = Some(res.spans.clone());
				}
				if best_idx.is_none() || weighted > best_score {
					best_idx = Some(field_idx);
					best_score = weighted;
					best_spans = res.spans;
				}
			}

			let winning_idx = best_idx?;
			return Some(MultiFieldMatch {
				score: best_score,
				single_field_index: Some(winning_idx),
				primary_full_spans,
				fields: vec![FieldMatch {
					field_index: winning_idx,
					score: best_score,
					spans: best_spans,
				}],
			});
		}

		// Multi-term path: evaluate term by term and short-circuit on the first miss.
		let mut matrix: Vec<Option<TermHit>> = vec![None; n_terms * n_fields];
		for term_idx in 0..n_terms {
			let mut any_hit = false;
			for (field_idx, field) in fields.iter().enumerate() {
				let graph = field_graph(field_idx);
				if let Some(hit) = self.score_cached_term(term_idx, field.text, graph) {
					matrix[term_idx * n_fields + field_idx] = Some(hit);
					any_hit = true;
				}
			}
			if !any_hit {
				return None;
			}
		}

		let full_query = self
			.cached_query
			.as_ref()
			.expect("cached query initialized")
			.trimmed
			.as_str();

		// 1. Evaluate every field that independently matched all terms.
		let mut best_single: Option<(usize, u32, Vec<Range<usize>>)> = None;
		let mut primary_full_spans: Option<Vec<Range<usize>>> = None;

		for (field_idx, field) in fields.iter().enumerate() {
			let all_matched =
				(0..n_terms).all(|term_idx| matrix[term_idx * n_fields + field_idx].is_some());
			if !all_matched {
				continue;
			}

			let term_hits: Vec<&TermHit> = (0..n_terms)
				.map(|term_idx| {
					matrix[term_idx * n_fields + field_idx]
						.as_ref()
						.expect("verified matched")
				})
				.collect();
			let graph = field_graph(field_idx);
			let Some(res) = finalize_field_hit_refs(field.text, graph, Some(full_query), &term_hits)
			else {
				continue;
			};

			if field_idx == 0 {
				primary_full_spans = Some(res.spans.clone());
			}

			let mut weighted = scale_score(res.score, field.weight);
			if field.weight >= FIELD_WEIGHT_FULL {
				weighted = weighted.saturating_add(BONUS_SINGLE_FIELD);
			}

			if best_single
				.as_ref()
				.is_none_or(|(_, current_score, _)| weighted > *current_score)
			{
				best_single = Some((field_idx, weighted, res.spans));
			}
		}

		// 2. Evaluate the best cross-field assignment (each term picks its highest-scoring field).
		let mut assigned_by_field: Vec<Vec<&TermHit>> = vec![Vec::new(); n_fields];
		for term_idx in 0..n_terms {
			let mut best_field_for_term: Option<(usize, u32)> = None;
			for (field_idx, field) in fields.iter().enumerate() {
				let Some(hit) = matrix[term_idx * n_fields + field_idx].as_ref() else {
					continue;
				};
				let base = hit.score.max(0) as u32;
				let weighted = scale_score(base, field.weight);
				if best_field_for_term.is_none_or(|(_, current_score)| weighted > current_score) {
					best_field_for_term = Some((field_idx, weighted));
				}
			}
			if let Some((winning_field, _)) = best_field_for_term {
				let hit = matrix[term_idx * n_fields + winning_field]
					.as_ref()
					.expect("verified matched");
				assigned_by_field[winning_field].push(hit);
			}
		}

		let used_field_count = assigned_by_field.iter().filter(|v| !v.is_empty()).count();
		let mut cross_total = 0u32;
		let mut cross_fields = Vec::with_capacity(used_field_count);
		let mut cross_valid = used_field_count >= 2;

		if cross_valid {
			for (field_idx, assigned) in assigned_by_field.iter().enumerate() {
				if assigned.is_empty() {
					continue;
				}
				let field = &fields[field_idx];
				let graph = field_graph(field_idx);
				let Some(res) = finalize_field_hit_refs(field.text, graph, None, assigned) else {
					cross_valid = false;
					break;
				};
				let weighted = scale_score(res.score, field.weight);
				cross_total = cross_total.saturating_add(weighted);
				cross_fields.push(FieldMatch {
					field_index: field_idx,
					score: weighted,
					spans: res.spans,
				});
			}
		}

		if let Some((single_idx, single_score, single_spans)) = best_single
			&& (!cross_valid || single_score >= cross_total)
		{
			return Some(MultiFieldMatch {
				score: single_score,
				single_field_index: Some(single_idx),
				primary_full_spans,
				fields: vec![FieldMatch {
					field_index: single_idx,
					score: single_score,
					spans: single_spans,
				}],
			});
		}

		if cross_valid && cross_total > 0 {
			return Some(MultiFieldMatch {
				score: cross_total,
				single_field_index: None,
				primary_full_spans,
				fields: cross_fields,
			});
		}

		None
	}

	fn score_cached_term(
		&mut self,
		term_idx: usize,
		candidate: &str,
		graph: &TextGraph,
	) -> Option<TermHit> {
		let cached = self
			.cached_query
			.as_ref()
			.expect("cached query initialized by ensure_query_cached");
		let term = &cached.terms[term_idx];

		let latin = score_latin_atom(
			&term.atom,
			candidate,
			&mut self.nucleo,
			&mut self.utf32_buf,
			&mut self.indices_buf,
		);
		let pinyin = if graph.has_han() {
			score_pinyin_term(
				&term.normalized_pinyin,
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

	fn ensure_query_cached(&mut self, trimmed: &str) {
		if let Some(cached) = self.cached_query.as_mut() {
			if cached.trimmed == trimmed {
				return;
			}
			cached.trimmed.clear();
			cached.trimmed.push_str(trimmed);
			cached.terms = build_cached_terms(trimmed);
		} else {
			self.cached_query = Some(CachedQuery {
				trimmed: trimmed.to_owned(),
				terms: build_cached_terms(trimmed),
			});
		}
	}
}

fn build_cached_terms(trimmed: &str) -> Vec<CachedTerm> {
	trimmed
		.split_whitespace()
		.map(|term| CachedTerm {
			atom: Atom::new(
				term,
				CaseMatching::Smart,
				Normalization::Smart,
				AtomKind::Fuzzy,
				false,
			),
			normalized_pinyin: term.chars().flat_map(char::to_lowercase).collect(),
		})
		.collect()
}

fn scale_score(score: u32, weight: u32) -> u32 {
	if weight == FIELD_WEIGHT_FULL {
		return score;
	}
	((u64::from(score) * u64::from(weight)) / u64::from(FIELD_WEIGHT_FULL)) as u32
}

fn score_latin_atom(
	atom: &Atom,
	candidate: &str,
	nucleo: &mut NucleoMatcher,
	utf32_buf: &mut Vec<char>,
	indices_buf: &mut Vec<u32>,
) -> Option<TermHit> {
	utf32_buf.clear();
	indices_buf.clear();

	let haystack = Utf32Str::new(candidate, utf32_buf);
	let raw_score = atom.indices(haystack, nucleo, indices_buf)?;

	indices_buf.sort_unstable();
	indices_buf.dedup();
	let spans = char_indices_to_byte_spans(candidate, indices_buf);

	Some(TermHit {
		score: i32::from(raw_score),
		spans,
		used_pinyin: false,
	})
}

fn finalize_field_hits(
	candidate: &str,
	graph: &TextGraph,
	full_query: Option<&str>,
	hits: &[TermHit],
) -> Option<MatchResult> {
	let refs: Vec<&TermHit> = hits.iter().collect();
	finalize_field_hit_refs(candidate, graph, full_query, &refs)
}

fn finalize_field_hit_refs(
	candidate: &str,
	graph: &TextGraph,
	full_query: Option<&str>,
	hits: &[&TermHit],
) -> Option<MatchResult> {
	if hits.is_empty() {
		return None;
	}

	let mut total_score = 0i32;
	let mut any_pinyin = false;
	let mut raw_span_count = 0usize;
	for hit in hits {
		total_score = total_score.saturating_add(hit.score);
		any_pinyin |= hit.used_pinyin;
		raw_span_count += hit.spans.len();
	}

	let mut all_spans = Vec::with_capacity(raw_span_count);
	let mut raw_chars = 0usize;
	for hit in hits {
		for span in &hit.spans {
			if let Some(slice) = candidate.get(span.clone()) {
				raw_chars += slice.chars().count();
			}
			all_spans.push(span.clone());
		}
	}
	let merged_spans = merge_spans(all_spans);
	if merged_spans.is_empty() {
		return None;
	}

	if hits.len() >= 2 {
		// Reward multi-term hits that appear in query order without overlapping.
		let in_order =
			hits
				.windows(2)
				.all(|pair| match (pair[0].spans.last(), pair[1].spans.first()) {
					(Some(prev_end), Some(next_start)) => prev_end.end <= next_start.start,
					_ => false,
				});
		if in_order {
			total_score = total_score.saturating_add(BONUS_IN_ORDER);
		}

		// Penalize overlapping matches across different query terms so repeated or
		// overlapping tokens cannot inflate scores over distinct matches.
		let unique_chars: usize = merged_spans
			.iter()
			.filter_map(|span| candidate.get(span.clone()))
			.map(|slice| slice.chars().count())
			.sum();
		let overlap_chars = raw_chars.saturating_sub(unique_chars);
		if overlap_chars > 0 {
			let penalty = ((overlap_chars as i32) * PENALTY_OVERLAP_CHAR).min(MAX_OVERLAP_PENALTY);
			total_score = total_score.saturating_sub(penalty);
		}
	}

	if any_pinyin && graph.has_han() {
		let (matched_non_sep, total_non_sep) = count_covered_non_sep_nodes(graph, &merged_spans);
		if matched_non_sep == total_non_sep && total_non_sep > 0 {
			total_score = total_score.saturating_add(BONUS_FULL_COVERAGE);
		} else {
			let unmatched = total_non_sep.saturating_sub(matched_non_sep);
			total_score = total_score.saturating_sub((unmatched as i32).min(MAX_TRAILING_PENALTY));
		}
	}

	if !any_pinyin
		&& let Some(query) = full_query
		&& eq_ignore_ascii_case_collapsed(candidate, query)
	{
		total_score = total_score.saturating_add(BONUS_EXACT_MATCH as i32);
	}

	if total_score <= 0 {
		return None;
	}

	Some(MatchResult {
		score: total_score as u32,
		spans: merged_spans,
	})
}

fn count_covered_non_sep_nodes(graph: &TextGraph, merged_spans: &[Range<usize>]) -> (usize, usize) {
	let mut matched = 0usize;
	let mut total = 0usize;
	let mut span_idx = 0usize;

	for node in graph.nodes() {
		if node.is_separator {
			continue;
		}
		total += 1;
		while span_idx < merged_spans.len() && merged_spans[span_idx].end <= node.byte_start {
			span_idx += 1;
		}
		if let Some(span) = merged_spans.get(span_idx)
			&& node.byte_start >= span.start
			&& node.byte_end <= span.end
		{
			matched += 1;
		}
	}

	(matched, total)
}

fn eq_ignore_ascii_case_collapsed(candidate: &str, query: &str) -> bool {
	let mut c_words = candidate.split_whitespace();
	let mut q_words = query.split_whitespace();
	loop {
		match (c_words.next(), q_words.next()) {
			(Some(cw), Some(qw)) => {
				if !cw.eq_ignore_ascii_case(qw) {
					return false;
				}
			}
			(None, None) => return true,
			_ => return false,
		}
	}
}

fn merge_spans(mut spans: Vec<Range<usize>>) -> Vec<Range<usize>> {
	spans.retain(|r| r.start < r.end);
	if spans.len() <= 1 {
		return spans;
	}
	spans.sort_unstable_by(|a, b| a.start.cmp(&b.start).then_with(|| a.end.cmp(&b.end)));
	let mut merged: Vec<Range<usize>> = Vec::with_capacity(spans.len());
	for span in spans {
		if let Some(last) = merged.last_mut()
			&& span.start <= last.end
		{
			last.end = last.end.max(span.end);
		} else {
			merged.push(span);
		}
	}
	merged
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
const BONUS_IN_ORDER: i32 = 12;
const BONUS_SINGLE_FIELD: u32 = 16;
const PENALTY_OVERLAP_CHAR: i32 = 8;
const MAX_OVERLAP_PENALTY: i32 = 32;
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

/// Scores a single lowercase whitespace-free term against a Han or mixed
/// [`TextGraph`] using memoized DP over `(node_idx, query_byte, dp_state)`.
///
/// Whole-candidate coverage and trailing-character adjustments are applied later
/// in [`finalize_field_hit_refs`] across the merged spans of all matched terms.
fn score_pinyin_term(
	normalized: &str,
	graph: &TextGraph,
	fuzzy: &FuzzyPinyin,
	memo: &mut Vec<MemoEntry>,
) -> Option<TermHit> {
	if normalized.is_empty() {
		return None;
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

	while q_pos < q_len && node_i < n_nodes {
		let idx = (node_i * q_stride + q_pos) * NUM_DP_STATES + state;
		let entry = memo[idx];
		if entry.score == i32::MIN || entry.score == i32::MAX {
			return None;
		}

		if entry.matched_here {
			let node = &nodes[node_i];
			push_or_merge_span(&mut spans, node.byte_start..node.byte_end);
		}

		node_i += 1;
		q_pos = usize::from(entry.next_q);
		state = usize::from(entry.next_state);
	}

	if spans.is_empty() {
		return None;
	}

	Some(TermHit {
		score: best.score,
		spans,
		used_pinyin: true,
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
	q_pos: usize,
	state: usize,
	memo: &mut [MemoEntry],
) -> MemoEntry {
	let q_len = ctx.query.len();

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
			("sz vs", "VS Code 设置"),
			("visual 设置", "Visual Studio 设置"),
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

	#[test]
	fn multi_term_and_matches_out_of_order_and_across_long_gaps() {
		let mut matcher = Matcher::default();

		// Reversed order still matches both Latin and Han/pinyin candidates.
		let reversed_latin = matcher
			.match_text("code vs", "VS Code")
			.expect("reversed latin multi-term");
		assert_eq!(
			highlight_slices("VS Code", &reversed_latin.spans),
			vec!["VS", "Code"]
		);

		let in_order_latin = matcher
			.match_text("vs code", "VS Code")
			.expect("in-order latin multi-term");
		assert!(in_order_latin.score > reversed_latin.score);

		let reversed_mixed = matcher
			.match_text("sz vs", "VS Code 设置")
			.expect("reversed pinyin + latin");
		assert_eq!(
			highlight_slices("VS Code 设置", &reversed_mixed.spans),
			vec!["VS", "设置"]
		);

		let in_order_mixed = matcher
			.match_text("vs sz", "VS Code 设置")
			.expect("in-order mixed");
		assert!(in_order_mixed.score > reversed_mixed.score);

		// Long gaps across separate terms are allowed even beyond the single-term skip cap.
		let long_gap = matcher
			.match_text("visual 设置", "Visual Studio 设置")
			.expect("long gap across terms");
		assert_eq!(
			highlight_slices("Visual Studio 设置", &long_gap.spans),
			vec!["Visual", "设置"]
		);

		// All terms must match (AND semantics).
		assert!(matcher.match_text("vs missing", "VS Code 设置").is_none());
		assert!(matcher.match_text("wx missing", "微信").is_none());
	}

	#[test]
	fn treats_fzf_meta_characters_as_literal_fuzzy_text() {
		let mut matcher = Matcher::default();

		// `!` does not negate matches; it matches literal `!` characters.
		assert!(matcher.match_text("!important", "notes.md").is_none());
		let bang = matcher
			.match_text("!imp", "!important.md")
			.expect("literal bang match");
		assert_eq!(highlight_slices("!important.md", &bang.spans), vec!["!imp"]);

		// `'` and `^` and `$` are matched literally rather than parsed as fzf operators.
		assert!(matcher.match_text("^code", "VS Code").is_none());
		assert!(matcher.match_text("code$", "VS Code").is_none());
		assert!(matcher.match_text("'vs", "VS Code").is_none());
		assert!(matcher.match_text("o'reilly", "O'Reilly Book").is_some());
		assert!(matcher.match_text("$100", "price_$100.txt").is_some());
	}

	#[test]
	fn overlapping_multi_term_hits_merge_spans_and_penalize_overlap() {
		let mut matcher = Matcher::default();

		let overlapping = matcher
			.match_text("ab bc", "abc")
			.expect("overlapping multi-term");
		assert_eq!(highlight_slices("abc", &overlapping.spans), vec!["abc"]);

		let distinct = matcher
			.match_text("ab bc", "ab bc")
			.expect("distinct multi-term");
		assert!(distinct.score > overlapping.score);
	}

	#[test]
	fn multi_field_and_combines_fields_and_respects_weights() {
		let mut matcher = Matcher::default();

		let window_fields = [
			MatchField {
				text: "README.md — ashley",
				graph: None,
				weight: FIELD_WEIGHT_FULL,
			},
			MatchField {
				text: "Zed",
				graph: None,
				weight: FIELD_WEIGHT_FULL,
			},
		];

		let cross = matcher
			.match_fields("zed ashley", &window_fields)
			.expect("cross-field window match");
		assert_eq!(cross.single_field_index, None);
		assert_eq!(cross.fields.len(), 2);
		assert_eq!(cross.fields[0].field_index, 0);
		assert_eq!(
			highlight_slices("README.md — ashley", &cross.fields[0].spans),
			vec!["ashley"]
		);
		assert_eq!(cross.fields[1].field_index, 1);
		assert_eq!(highlight_slices("Zed", &cross.fields[1].spans), vec!["Zed"]);

		// Missing any term fails the whole record.
		assert!(
			matcher
				.match_fields("zed missing", &window_fields)
				.is_none()
		);

		// Weighted file search: filename match outranks directory-assisted match,
		// which in turn outranks a directory-only match.
		let filename_both = matcher
			.match_fields(
				"2026 report",
				&[
					MatchField {
						text: "2026_report.pdf",
						graph: None,
						weight: FIELD_WEIGHT_FULL,
					},
					MatchField {
						text: "Downloads",
						graph: None,
						weight: 55,
					},
				],
			)
			.expect("filename matches both terms");
		let filename_plus_dir = matcher
			.match_fields(
				"2026 report",
				&[
					MatchField {
						text: "report.pdf",
						graph: None,
						weight: FIELD_WEIGHT_FULL,
					},
					MatchField {
						text: "Documents/2026",
						graph: None,
						weight: 55,
					},
				],
			)
			.expect("filename + dir cross match");
		let dir_only = matcher
			.match_fields(
				"documents 2026",
				&[
					MatchField {
						text: "budget.xlsx",
						graph: None,
						weight: FIELD_WEIGHT_FULL,
					},
					MatchField {
						text: "Documents/2026",
						graph: None,
						weight: 55,
					},
				],
			)
			.expect("dir-only match");
		let dir_entry_itself = matcher
			.match_fields(
				"documents 2026",
				&[
					MatchField {
						text: "2026",
						graph: None,
						weight: FIELD_WEIGHT_FULL,
					},
					MatchField {
						text: "Documents",
						graph: None,
						weight: 55,
					},
				],
			)
			.expect("dir entry itself");

		assert!(filename_both.score > filename_plus_dir.score);
		assert!(dir_entry_itself.score > dir_only.score);
	}

	#[test]
	fn score_text_matches_match_text_identically() {
		for profile in [MatchProfile::Default, MatchProfile::Path] {
			let mut matcher = Matcher::new(MatchConfig {
				profile,
				..Default::default()
			});
			let queries = ["", "rs", "Cargo.toml", "ashley core", "wenjian", "xyz"];
			let candidates = [
				"main.rs",
				"rs",
				"Cargo.toml",
				"ashley-core",
				"本地文件.txt",
				"README.md",
			];
			for query in queries {
				for candidate in candidates {
					let fast = matcher.score_text(query, candidate);
					let full = matcher.match_text(query, candidate).map(|m| m.score);
					assert_eq!(
						fast, full,
						"mismatch for profile={profile:?} query={query:?} candidate={candidate:?}"
					);
				}
			}
		}
	}
}
