//! Syllable graph construction for Han characters and polyphones.
//!
//! Each Han character maps to one or more candidate syllables with both full
//! pinyin and initial consonant forms. Matching traverses the graph on
//! syllable boundaries so common polyphones resolve naturally.
