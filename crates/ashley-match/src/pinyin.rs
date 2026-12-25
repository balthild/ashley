//! Syllable graph construction for Han characters and polyphones.
//!
//! Inspired by PinIn's element graph, each candidate character is decomposed
//! once into a node without expanding polyphones into a Cartesian product of
//! flat strings. Han characters carry deduplicated `(full, initial, final)`
//! syllables from `pinyin` plus high-frequency overrides, allowing syllable-
//! boundary and optional fuzzy-sound matching at query time.

use pinyin::ToPinyinMulti;

/// Optional Mandarin fuzzy-sound (模糊音) equivalences.
///
/// All flags default to `false` so exact syllable boundaries stay sharp unless
/// the user explicitly opts in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FuzzyPinyin {
	/// Treat `zh` and `z` initials as equivalent.
	pub zh_z: bool,
	/// Treat `ch` and `c` initials as equivalent.
	pub ch_c: bool,
	/// Treat `sh` and `s` initials as equivalent.
	pub sh_s: bool,
	/// Treat `l` and `n` initials as equivalent.
	pub l_n: bool,
	/// Treat `f` and `h` initials as equivalent.
	pub f_h: bool,
	/// Treat `an` and `ang` finals as equivalent.
	pub an_ang: bool,
	/// Treat `en` and `eng` finals as equivalent.
	pub en_eng: bool,
	/// Treat `in` and `ing` finals as equivalent.
	pub in_ing: bool,
}

/// High-frequency app, command, and UI polyphone overrides.
///
/// Entries guarantee that common modern readings are always present and ordered
/// with the most frequent reading first, supplementing the `pinyin` crate table.
const POLYPHONE_OVERRIDES: &[(char, &[&str])] = &[
	('重', &["chong", "zhong"]),
	('行', &["xing", "hang"]),
	('乐', &["yue", "le"]),
	('调', &["tiao", "diao"]),
	('长', &["chang", "zhang"]),
	('藏', &["cang", "zang"]),
	('数', &["shu", "shuo"]),
	('传', &["chuan", "zhuan"]),
	('参', &["can", "shen", "cen"]),
	('处', &["chu"]),
	('弹', &["tan", "dan"]),
	('倒', &["dao"]),
	('得', &["de", "dei"]),
	('度', &["du", "duo"]),
	('发', &["fa"]),
	('更', &["geng"]),
	('还', &["hai", "huan"]),
	('和', &["he", "huo", "hu"]),
	('会', &["hui", "kuai"]),
	('间', &["jian"]),
	('降', &["jiang", "xiang"]),
	('教', &["jiao"]),
	('觉', &["jue", "jiao"]),
	('解', &["jie", "xie"]),
	('卷', &["juan"]),
	('空', &["kong"]),
	('绿', &["lv", "lu"]),
	('女', &["nv", "nu"]),
	('略', &["lve", "lue"]),
	('虐', &["nve", "nue"]),
	('率', &["lv", "shuai"]),
	('秘', &["mi", "bi"]),
	('模', &["mo", "mu"]),
	('屏', &["ping", "bing"]),
	('切', &["qie"]),
	('曲', &["qu"]),
	('圈', &["quan", "juan"]),
	('扫', &["sao"]),
	('省', &["sheng", "xing"]),
	('识', &["shi", "zhi"]),
	('提', &["ti", "di"]),
	('为', &["wei"]),
	('系', &["xi", "ji"]),
	('相', &["xiang"]),
	('校', &["xiao", "jiao"]),
	('应', &["ying"]),
	('载', &["zai"]),
	('着', &["zhe", "zhuo", "zhao"]),
	('折', &["zhe", "she"]),
	('只', &["zhi"]),
	('中', &["zhong"]),
	('种', &["zhong"]),
	('转', &["zhuan"]),
];

/// A single plain ASCII pinyin syllable split into consonant initial and final.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Syllable {
	/// Complete lowercase ASCII syllable (for example, `"zhong"`, `"an"`, `"lv"`).
	pub full: &'static str,
	/// Leading consonant initial (`"zh"`, `"ch"`, `"sh"`, single consonant, or `""`).
	pub initial: &'static str,
	/// Remaining final after [`Self::initial`].
	pub final_part: &'static str,
}

impl Syllable {
	/// Constructs a [`Syllable`] from a lowercase plain ASCII pinyin string.
	pub fn from_plain(full: &'static str) -> Self {
		let initial = extract_initial(full);
		let final_part = &full[initial.len()..];
		Self {
			full,
			initial,
			final_part,
		}
	}

	/// First ASCII byte of the syllable, used for single-letter initial matching.
	#[inline]
	pub fn first_byte(self) -> Option<u8> {
		self.full.as_bytes().first().copied()
	}
}

/// Extracts the pinyin consonant initial (`zh`/`ch`/`sh`, single consonant, or empty).
fn extract_initial(plain: &'static str) -> &'static str {
	let bytes = plain.as_bytes();
	if bytes.len() >= 2 && bytes[1] == b'h' && matches!(bytes[0], b'z' | b'c' | b's') {
		return &plain[..2];
	}
	match bytes.first().copied() {
		Some(
			b'b' | b'p' | b'm' | b'f' | b'd' | b't' | b'n' | b'l' | b'g' | b'k' | b'h' | b'j' | b'q'
			| b'x' | b'r' | b'z' | b'c' | b's' | b'y' | b'w',
		) => &plain[..1],
		_ => "",
	}
}

/// Returns all deduplicated pinyin syllables for a single character.
///
/// Non-Han characters return an empty vector.
pub fn syllables_for_char(ch: char) -> Vec<Syllable> {
	let mut plains: Vec<&'static str> = Vec::new();

	if let Some((_, overrides)) = POLYPHONE_OVERRIDES.iter().find(|&&(c, _)| c == ch) {
		for &p in *overrides {
			push_unique(&mut plains, p);
		}
	}

	if let Some(multi) = ch.to_pinyin_multi() {
		for reading in multi {
			let plain = reading.plain();
			push_unique(&mut plains, plain);
			// The `pinyin` crate emits `lu`/`nu`/`lue`/`nue` for ü-series
			// syllables; also accept `v` spellings commonly typed on QWERTY.
			if let Some(alt) = u_to_v_variant(plain) {
				push_unique(&mut plains, alt);
			}
		}
	}

	plains.into_iter().map(Syllable::from_plain).collect()
}

fn push_unique(target: &mut Vec<&'static str>, value: &'static str) {
	if !target.contains(&value) {
		target.push(value);
	}
}

fn u_to_v_variant(plain: &'static str) -> Option<&'static str> {
	match plain {
		"lu" => Some("lv"),
		"nu" => Some("nv"),
		"lue" => Some("lve"),
		"nue" => Some("nve"),
		"lv" => Some("lu"),
		"nv" => Some("nu"),
		"lve" => Some("lue"),
		"nve" => Some("nue"),
		_ => None,
	}
}

/// Kind of character represented by a [`GraphNode`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeKind {
	/// Han character with one or more candidate syllables.
	Han(Vec<Syllable>),
	/// Non-Han character matched literally (ASCII letters, digits, punctuation, spaces).
	Literal,
}

/// A single character node in a compiled [`TextGraph`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphNode {
	/// Start UTF-8 byte offset in the original text.
	pub byte_start: usize,
	/// End UTF-8 byte offset (exclusive) in the original text.
	pub byte_end: usize,
	/// Original character.
	pub raw: char,
	/// Lowercased character for case-insensitive literal comparison.
	pub lower: char,
	/// Whether this node starts a word boundary (start of text, after separator, CamelCase).
	pub is_boundary: bool,
	/// Whether this node is whitespace or a lightweight word separator.
	pub is_separator: bool,
	/// Node kind (Han with polyphone syllables, or literal).
	pub kind: NodeKind,
}

/// Compiled syllable graph for a candidate string.
#[derive(Debug, Clone)]
pub struct TextGraph {
	nodes: Vec<GraphNode>,
	has_han: bool,
}

impl TextGraph {
	/// Compiles a candidate string into a syllable graph.
	///
	/// Candidates without any Han characters skip node allocation and keep
	/// [`Self::nodes`] empty, since the pinyin DP scorer only runs when
	/// [`Self::has_han`] is `true`.
	pub fn new(text: &str) -> Self {
		if text.is_ascii() || !text.chars().any(char_has_han_pinyin) {
			return Self {
				nodes: Vec::new(),
				has_han: false,
			};
		}

		let mut nodes = Vec::with_capacity(text.chars().count());
		let mut prev_char: Option<char> = None;

		for (byte_start, ch) in text.char_indices() {
			let byte_end = byte_start + ch.len_utf8();
			let lower = ch.to_lowercase().next().unwrap_or(ch);
			let is_separator = ch.is_whitespace() || matches!(ch, '-' | '_' | '/' | '\\' | '.' | ':');
			let syllables = if ch.is_ascii() {
				Vec::new()
			} else {
				syllables_for_char(ch)
			};

			let is_han = !syllables.is_empty();

			let is_boundary = match prev_char {
				None => true,
				Some(prev) => {
					prev.is_whitespace()
						|| matches!(prev, '-' | '_' | '/' | '\\' | '.' | ':' | '(' | '[')
						|| (prev.is_lowercase() && ch.is_uppercase())
						|| (prev.is_ascii_alphabetic() && ch.is_ascii_digit())
						|| (prev.is_ascii_digit() && ch.is_ascii_alphabetic())
						|| (prev.is_ascii_alphanumeric() && is_han)
						|| (!prev.is_ascii() && ch.is_ascii_alphanumeric())
				}
			};

			let kind = if is_han {
				NodeKind::Han(syllables)
			} else {
				NodeKind::Literal
			};

			nodes.push(GraphNode {
				byte_start,
				byte_end,
				raw: ch,
				lower,
				is_boundary,
				is_separator,
				kind,
			});
			prev_char = Some(ch);
		}

		Self {
			nodes,
			has_han: true,
		}
	}

	/// Returns the compiled character nodes in order, or an empty slice when
	/// [`Self::has_han`] is `false`.
	pub fn nodes(&self) -> &[GraphNode] {
		&self.nodes
	}

	/// Returns `true` if the candidate contains at least one Han character with pinyin data.
	pub fn has_han(&self) -> bool {
		self.has_han
	}
}

fn char_has_han_pinyin(ch: char) -> bool {
	!ch.is_ascii()
		&& (ch.to_pinyin_multi().is_some() || POLYPHONE_OVERRIDES.iter().any(|&(c, _)| c == ch))
}

/// How a single syllable matched a prefix of the remaining ASCII query.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyllableMatchKind {
	/// Matched the entire syllable (for example, `"zhong"` for `中`).
	Full,
	/// Matched a two-letter consonant initial (`"zh"`, `"ch"`, or `"sh"`).
	DigraphInitial,
	/// Matched a single-letter initial (for example, `"z"` for `中`).
	Initial,
	/// Matched a multi-letter prefix of the syllable at a query token boundary.
	Prefix,
}

/// A valid transition consuming `consumed_bytes` of the query slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyllableStep {
	/// Number of ASCII bytes consumed from the current query position.
	pub consumed_bytes: usize,
	/// Classification of how the syllable matched.
	pub kind: SyllableMatchKind,
	/// Whether fuzzy-sound equivalence was required for this match.
	pub used_fuzzy: bool,
}

/// Computes all valid PinIn-style transitions of `syllable` at the start of `remaining`.
///
/// `token_len` is the length in bytes of the contiguous ASCII alphabetic run at
/// the start of `remaining`. Strict prefixes (`>= 2` bytes, `< full.len()`) are
/// only emitted when they consume the entire remaining token, preventing bogus
/// mid-syllable splits such as `wex` matching `微信`.
pub fn syllable_transitions(
	syllable: Syllable,
	remaining: &str,
	token_len: usize,
	fuzzy: &FuzzyPinyin,
) -> Vec<SyllableStep> {
	let mut steps = Vec::new();
	if token_len == 0 {
		return steps;
	}

	let token = &remaining[..token_len];

	// 1. Exact full syllable, digraph initial, single initial, or tail prefix.
	collect_variant_steps(syllable.full, syllable.initial, token, false, &mut steps);

	// 2. Optional fuzzy-sound variants (zh<->z, ch<->c, sh<->s, l<->n, f<->h, an<->ang, ...).
	if has_any_fuzzy(fuzzy) {
		for variant in fuzzy_variants(syllable, fuzzy) {
			let variant_initial = extract_initial_str(&variant);
			collect_variant_steps(&variant, variant_initial, token, true, &mut steps);
		}
	}

	steps
}

fn collect_variant_steps(
	full: &str,
	initial: &str,
	token: &str,
	used_fuzzy: bool,
	out: &mut Vec<SyllableStep>,
) {
	if token.starts_with(full) {
		push_best_step(
			out,
			SyllableStep {
				consumed_bytes: full.len(),
				kind: SyllableMatchKind::Full,
				used_fuzzy,
			},
		);
	}

	if initial.len() == 2 && token.starts_with(initial) {
		push_best_step(
			out,
			SyllableStep {
				consumed_bytes: 2,
				kind: SyllableMatchKind::DigraphInitial,
				used_fuzzy,
			},
		);
	}

	if let Some(first) = full.as_bytes().first()
		&& token.as_bytes().first() == Some(first)
	{
		push_best_step(
			out,
			SyllableStep {
				consumed_bytes: 1,
				kind: SyllableMatchKind::Initial,
				used_fuzzy,
			},
		);
	}

	// Allow a partial syllable prefix only when it consumes the whole token
	// (end of query or right before a whitespace/non-ASCII boundary).
	if token.len() >= 2 && token.len() < full.len() && full.starts_with(token) {
		push_best_step(
			out,
			SyllableStep {
				consumed_bytes: token.len(),
				kind: SyllableMatchKind::Prefix,
				used_fuzzy,
			},
		);
	}
}

fn push_best_step(out: &mut Vec<SyllableStep>, candidate: SyllableStep) {
	if let Some(existing) = out
		.iter_mut()
		.find(|step| step.consumed_bytes == candidate.consumed_bytes)
	{
		if step_priority(candidate) > step_priority(*existing) {
			*existing = candidate;
		}
	} else {
		out.push(candidate);
	}
}

fn step_priority(step: SyllableStep) -> (u8, u8) {
	let kind_rank = match step.kind {
		SyllableMatchKind::Full => 4,
		SyllableMatchKind::DigraphInitial => 3,
		SyllableMatchKind::Prefix => 2,
		SyllableMatchKind::Initial => 1,
	};
	let exact_rank = u8::from(!step.used_fuzzy);
	(kind_rank, exact_rank)
}

fn has_any_fuzzy(fuzzy: &FuzzyPinyin) -> bool {
	fuzzy.zh_z
		|| fuzzy.ch_c
		|| fuzzy.sh_s
		|| fuzzy.l_n
		|| fuzzy.f_h
		|| fuzzy.an_ang
		|| fuzzy.en_eng
		|| fuzzy.in_ing
}

fn extract_initial_str(plain: &str) -> &str {
	let bytes = plain.as_bytes();
	if bytes.len() >= 2 && bytes[1] == b'h' && matches!(bytes[0], b'z' | b'c' | b's') {
		return &plain[..2];
	}
	match bytes.first().copied() {
		Some(
			b'b' | b'p' | b'm' | b'f' | b'd' | b't' | b'n' | b'l' | b'g' | b'k' | b'h' | b'j' | b'q'
			| b'x' | b'r' | b'z' | b'c' | b's' | b'y' | b'w',
		) => &plain[..1],
		_ => "",
	}
}

fn fuzzy_variants(syllable: Syllable, fuzzy: &FuzzyPinyin) -> Vec<String> {
	let mut initials = vec![syllable.initial];
	match syllable.initial {
		"zh" if fuzzy.zh_z => initials.push("z"),
		"z" if fuzzy.zh_z => initials.push("zh"),
		"ch" if fuzzy.ch_c => initials.push("c"),
		"c" if fuzzy.ch_c => initials.push("ch"),
		"sh" if fuzzy.sh_s => initials.push("s"),
		"s" if fuzzy.sh_s => initials.push("sh"),
		"l" if fuzzy.l_n => initials.push("n"),
		"n" if fuzzy.l_n => initials.push("l"),
		"f" if fuzzy.f_h => initials.push("h"),
		"h" if fuzzy.f_h => initials.push("f"),
		_ => {}
	}

	let mut finals = vec![syllable.final_part];
	if fuzzy.an_ang {
		if let Some(prefix) = syllable.final_part.strip_suffix("ang") {
			let _ = prefix;
			finals.push(swap_final_suffix(syllable.final_part, "ang", "an"));
		} else if syllable.final_part.ends_with("an") {
			finals.push(swap_final_suffix(syllable.final_part, "an", "ang"));
		}
	}
	if fuzzy.en_eng {
		if syllable.final_part.ends_with("eng") {
			finals.push(swap_final_suffix(syllable.final_part, "eng", "en"));
		} else if syllable.final_part.ends_with("en") {
			finals.push(swap_final_suffix(syllable.final_part, "en", "eng"));
		}
	}
	if fuzzy.in_ing {
		if syllable.final_part.ends_with("ing") {
			finals.push(swap_final_suffix(syllable.final_part, "ing", "in"));
		} else if syllable.final_part.ends_with("in") {
			finals.push(swap_final_suffix(syllable.final_part, "in", "ing"));
		}
	}

	let mut variants = Vec::new();
	for &init in &initials {
		for &fin in &finals {
			if init == syllable.initial && fin == syllable.final_part {
				continue;
			}
			let mut buf = String::with_capacity(init.len() + fin.len());
			buf.push_str(init);
			buf.push_str(fin);
			variants.push(buf);
		}
	}
	variants
}

fn swap_final_suffix(final_part: &str, from: &str, to: &str) -> &'static str {
	// Enumerate valid Mandarin finals that participate in nasal fuzzy pairs so
	// we avoid heap allocations inside the inner loop.
	match (final_part, from, to) {
		("an", "an", "ang") => "ang",
		("ang", "ang", "an") => "an",
		("ian", "an", "ang") => "iang",
		("iang", "ang", "an") => "ian",
		("uan", "an", "ang") => "uang",
		("uang", "ang", "an") => "uan",
		("en", "en", "eng") => "eng",
		("eng", "eng", "en") => "en",
		("in", "in", "ing") => "ing",
		("ing", "ing", "in") => "in",
		_ => "",
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn polyphone_syllables_include_common_readings() {
		let chong: Vec<&str> = syllables_for_char('重').iter().map(|s| s.full).collect();
		assert!(chong.contains(&"chong"));
		assert!(chong.contains(&"zhong"));

		let xing: Vec<&str> = syllables_for_char('行').iter().map(|s| s.full).collect();
		assert!(xing.contains(&"xing"));
		assert!(xing.contains(&"hang"));

		let yue: Vec<&str> = syllables_for_char('乐').iter().map(|s| s.full).collect();
		assert!(yue.contains(&"yue"));
		assert!(yue.contains(&"le"));

		let lv: Vec<&str> = syllables_for_char('绿').iter().map(|s| s.full).collect();
		assert!(lv.contains(&"lv"));
		assert!(lv.contains(&"lu"));
	}

	#[test]
	fn graph_marks_boundaries_for_mixed_text() {
		let graph = TextGraph::new("VS Code 设置");
		assert!(graph.has_han());
		let boundaries: Vec<char> = graph
			.nodes()
			.iter()
			.filter(|n| n.is_boundary)
			.map(|n| n.raw)
			.collect();
		assert_eq!(boundaries, vec!['V', 'C', '设']);
	}

	#[test]
	fn graph_skips_node_allocation_when_no_han_characters_present() {
		for text in ["", "Visual Studio Code", "Terminal — zsh", "Café 100 €"] {
			let graph = TextGraph::new(text);
			assert!(!graph.has_han());
			assert!(graph.nodes().is_empty());
		}
	}

	#[test]
	fn transitions_forbid_mid_syllable_and_mid_token_splits() {
		let zhong = Syllable::from_plain("zhong");
		let exact = FuzzyPinyin::default();

		// Mid-syllable substring "ong" cannot match "zhong".
		assert!(syllable_transitions(zhong, "ong", 3, &exact).is_empty());

		// "zhg" produces digraph initial `zh` (2) and single initial `z` (1), not prefix.
		let steps = syllable_transitions(zhong, "zhg", 3, &exact);
		assert!(
			steps
				.iter()
				.any(|s| s.consumed_bytes == 2 && s.kind == SyllableMatchKind::DigraphInitial)
		);
		assert!(
			steps
				.iter()
				.any(|s| s.consumed_bytes == 1 && s.kind == SyllableMatchKind::Initial)
		);

		// "zho" at token end produces a 3-byte prefix match.
		let prefix_steps = syllable_transitions(zhong, "zho", 3, &exact);
		assert!(
			prefix_steps
				.iter()
				.any(|s| s.consumed_bytes == 3 && s.kind == SyllableMatchKind::Prefix)
		);
	}
}
