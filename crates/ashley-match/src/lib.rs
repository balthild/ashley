//! Bilingual and polyphone-aware pinyin matching.
//!
//! This crate evaluates user queries against candidate names and aliases
//! without touching platform APIs or state. It owns syllable segmentation,
//! polyphone graphs, boundary-weighted scoring, and highlight span output.

#![forbid(unsafe_code)]

pub mod pinyin;
pub mod score;

pub use pinyin::{FuzzyPinyin, GraphNode, NodeKind, Syllable, TextGraph, syllables_for_char};
pub use score::{
	AliasMatch, FIELD_WEIGHT_FULL, FieldMatch, MatchConfig, MatchField, MatchProfile, MatchResult,
	Matcher, MultiFieldMatch,
};
