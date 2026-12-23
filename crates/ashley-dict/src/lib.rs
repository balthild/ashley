//! Dictionary entry model and lookup provider abstraction.
//!
//! Platform shells render structured entries directly rather than scraping
//! raw text. System dictionaries (such as macOS Dictionary Services) and
//! offline cross-platform databases sit behind the same provider interface.

#![forbid(unsafe_code)]

pub mod entry;
pub mod provider;

pub use entry::{DictEntry, Example, PartOfSpeechGroup, Phonetic, Sense};
pub use provider::{
	CompositeDictionaryProvider, DEFAULT_LOOKUP_LIMIT, DictionaryProvider, InMemoryDictionary,
	LookupError, LookupRequest,
};
