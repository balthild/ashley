//! Compact 32-bit character-presence masks for fast prefiltering over large
//! filename indexes while preserving full pinyin and [`FuzzyPinyin`] recall.

use crate::pinyin::{FuzzyPinyin, syllables_for_char};

const ALL_ASCII_LETTERS_MASK: u32 = (1u32 << 26) - 1;
const BIT_F: u32 = 1u32 << (b'f' - b'a');
const BIT_G: u32 = 1u32 << (b'g' - b'a');
const BIT_H: u32 = 1u32 << (b'h' - b'a');
const BIT_L: u32 = 1u32 << (b'l' - b'a');
const BIT_N: u32 = 1u32 << (b'n' - b'a');

#[inline]
fn ascii_char_bit(b: u8) -> u32 {
	match b {
		b'a'..=b'z' => 1u32 << (b - b'a'),
		b'A'..=b'Z' => 1u32 << (b - b'A'),
		b'0'..=b'9' => 1u32 << (26 + ((b - b'0') % 6)),
		_ => 0,
	}
}

/// Computes a 32-bit lowercase ASCII letter and folded-digit presence mask for `text`.
///
/// Han characters contribute the ASCII letters of all their deduplicated pinyin
/// readings from [`syllables_for_char`]. Non-ASCII alphabetic characters without
/// Han readings (for example, accented Latin letters folded by `nucleo-matcher`)
/// set all 26 ASCII letter bits so prefiltering never causes false negatives.
pub fn char_mask_for_text(text: &str) -> u32 {
	let mut mask = 0u32;
	if text.is_ascii() {
		for &b in text.as_bytes() {
			mask |= ascii_char_bit(b);
		}
		return mask;
	}

	for ch in text.chars() {
		if ch.is_ascii() {
			mask |= ascii_char_bit(ch as u8);
		} else {
			let syllables = syllables_for_char(ch);
			if !syllables.is_empty() {
				for syl in syllables {
					for &b in syl.full.as_bytes() {
						mask |= ascii_char_bit(b);
					}
				}
			} else if ch.is_alphabetic() {
				// Preserve recall for diacritic-folded Latin characters (e.g. `é` -> `e`).
				mask |= ALL_ASCII_LETTERS_MASK;
			}
		}
	}
	mask
}

/// Precompiled bitmask filter for a single query token, accounting for active
/// [`FuzzyPinyin`] rules so valid fuzzy-pinyin hits are never dropped.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct QueryMask {
	/// Bits that must all be set on pure-ASCII candidates.
	pub ascii_required: u32,
	/// Bits that must all be set on non-ASCII candidates.
	pub non_ascii_required: u32,
	/// Non-zero bit pairs where at least one bit in each pair must be set on
	/// non-ASCII candidates (used for symmetric fuzzy pairs like `l`/`n` and `f`/`h`).
	pub non_ascii_any_of: [u32; 2],
}

impl QueryMask {
	/// Builds a [`QueryMask`] for a single query token under `fuzzy`.
	pub fn from_token(token: &str, fuzzy: FuzzyPinyin) -> Self {
		let mut ascii_required = 0u32;
		let mut non_ascii_required = 0u32;
		let mut need_ln = false;
		let mut need_fh = false;

		let h_optional = fuzzy.zh_z || fuzzy.ch_c || fuzzy.sh_s;
		let g_optional = fuzzy.an_ang || fuzzy.en_eng || fuzzy.in_ing;

		for ch in token.chars() {
			if !ch.is_ascii() {
				continue;
			}
			let lower = (ch as u8).to_ascii_lowercase();
			let bit = ascii_char_bit(lower);
			if bit == 0 {
				continue;
			}
			ascii_required |= bit;

			match lower {
				b'h' if h_optional => {}
				b'g' if g_optional => {}
				b'l' | b'n' if fuzzy.l_n => need_ln = true,
				b'f' if fuzzy.f_h => need_fh = true,
				b'h' if fuzzy.f_h => need_fh = true,
				_ => non_ascii_required |= bit,
			}
		}

		// If `h` is optional due to retroflex fuzzy rules and `f_h` is also active,
		// `need_fh` was only set by `f` (never by optional `h`), which still holds
		// because a literal `f` in the query requires either `f` or `h` in the target.
		let _ = (BIT_F, BIT_G, BIT_H);
		let mut non_ascii_any_of = [0u32; 2];
		let mut slot = 0usize;
		if need_ln {
			non_ascii_any_of[slot] = BIT_L | BIT_N;
			slot += 1;
		}
		if need_fh {
			non_ascii_any_of[slot] = BIT_F | BIT_H;
		}

		Self {
			ascii_required,
			non_ascii_required,
			non_ascii_any_of,
		}
	}

	/// Returns `true` if a candidate with `candidate_mask` and `candidate_is_ascii`
	/// could possibly match this query token.
	#[inline]
	pub fn matches(self, candidate_mask: u32, candidate_is_ascii: bool) -> bool {
		if candidate_is_ascii {
			return (candidate_mask & self.ascii_required) == self.ascii_required;
		}
		if (candidate_mask & self.non_ascii_required) != self.non_ascii_required {
			return false;
		}
		for pair in self.non_ascii_any_of {
			if pair != 0 && (candidate_mask & pair) == 0 {
				return false;
			}
		}
		true
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::{MatchConfig, Matcher};

	#[test]
	fn ascii_mask_matches_case_insensitively() {
		let mask = char_mask_for_text("Cargo.toml");
		let qm = QueryMask::from_token("ctml", FuzzyPinyin::default());
		assert!(qm.matches(mask, true));
		let miss = QueryMask::from_token("xyz", FuzzyPinyin::default());
		assert!(!miss.matches(mask, true));
	}

	#[test]
	fn han_mask_preserves_polyphone_and_uv_variants() {
		let mask = char_mask_for_text("绿色重庆.txt");
		assert!(QueryMask::from_token("lv", FuzzyPinyin::default()).matches(mask, false));
		assert!(QueryMask::from_token("lu", FuzzyPinyin::default()).matches(mask, false));
		assert!(QueryMask::from_token("cq", FuzzyPinyin::default()).matches(mask, false));
		assert!(QueryMask::from_token("zq", FuzzyPinyin::default()).matches(mask, false));
		assert!(!QueryMask::from_token("wp", FuzzyPinyin::default()).matches(mask, false));
	}

	#[test]
	fn fuzzy_pinyin_never_causes_false_negatives() {
		let cases = [
			(
				"整理",
				"zl",
				FuzzyPinyin {
					zh_z: true,
					..Default::default()
				},
			),
			(
				"资料",
				"zhl",
				FuzzyPinyin {
					zh_z: true,
					..Default::default()
				},
			),
			(
				"牛奶",
				"ln",
				FuzzyPinyin {
					l_n: true,
					..Default::default()
				},
			),
			(
				"湖南",
				"fn",
				FuzzyPinyin {
					f_h: true,
					..Default::default()
				},
			),
			(
				"安全",
				"angq",
				FuzzyPinyin {
					an_ang: true,
					..Default::default()
				},
			),
			(
				"上海",
				"shf",
				FuzzyPinyin {
					sh_s: true,
					f_h: true,
					..Default::default()
				},
			),
			("Café.txt", "cafe", FuzzyPinyin::default()),
		];

		for (candidate, query, fuzzy) in cases {
			let mut matcher = Matcher::new(MatchConfig {
				fuzzy_pinyin: fuzzy,
				..Default::default()
			});
			assert!(
				matcher.match_text(query, candidate).is_some(),
				"expected matcher hit for query={query:?} candidate={candidate:?}"
			);
			let mask = char_mask_for_text(candidate);
			let qm = QueryMask::from_token(query, fuzzy);
			assert!(
				qm.matches(mask, candidate.is_ascii()),
				"QueryMask false negative for query={query:?} candidate={candidate:?}"
			);
		}
	}
}
