//! Query scoring, ranking signals, and matched character spans.
//!
//! Scores favour contiguous full-pinyin prefixes, consecutive initials, and
//! Latin word boundaries while penalising scattered cross-syllable skips.
//! Bilingual aliases compete by taking the best score across all names.
