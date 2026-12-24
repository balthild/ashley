//! Structured dictionary entry representation.
//!
//! Entries carry headwords, phonetics, parts of speech, ordered senses, and
//! optional source metadata so detail panes stay uniform across providers.

use serde::{Deserialize, Serialize};

/// A phonetic transcription associated with a dictionary headword.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Phonetic {
	/// Optional regional or notation label (for example, `"UK"`, `"US"`, `"Pinyin"`).
	pub label: Option<String>,
	/// The transcription text itself (for example, `"/ˈæʃ.li/"`).
	pub text: String,
}

impl Phonetic {
	/// Creates a phonetic transcription with an optional label.
	pub fn new(label: Option<impl Into<String>>, text: impl Into<String>) -> Self {
		Self {
			label: label.map(Into::into),
			text: text.into(),
		}
	}
}

/// An illustrative sentence or phrase for a dictionary sense.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Example {
	/// The example sentence in the headword's language.
	pub text: String,
	/// Optional translation of the example sentence.
	pub translation: Option<String>,
}

impl Example {
	/// Creates an example without a translation.
	pub fn new(text: impl Into<String>) -> Self {
		Self {
			text: text.into(),
			translation: None,
		}
	}

	/// Creates an example paired with a translation.
	pub fn with_translation(text: impl Into<String>, translation: impl Into<String>) -> Self {
		Self {
			text: text.into(),
			translation: Some(translation.into()),
		}
	}
}

/// A single numbered definition under a part of speech.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sense {
	/// Primary definition text.
	pub definition: String,
	/// Usage examples illustrating this sense.
	pub examples: Vec<Example>,
	/// Synonyms or related terms for this sense.
	pub synonyms: Vec<String>,
}

impl Sense {
	/// Creates a sense with only a definition.
	pub fn new(definition: impl Into<String>) -> Self {
		Self {
			definition: definition.into(),
			examples: Vec::new(),
			synonyms: Vec::new(),
		}
	}
}

/// A group of senses sharing one grammatical part of speech.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartOfSpeechGroup {
	/// Part of speech label (for example, `"noun"`, `"verb"`), or empty when ungrouped.
	pub part_of_speech: String,
	/// Ordered senses belonging to this part of speech.
	pub senses: Vec<Sense>,
}

impl PartOfSpeechGroup {
	/// Creates a part-of-speech group from a label and ordered senses.
	pub fn new(part_of_speech: impl Into<String>, senses: Vec<Sense>) -> Self {
		Self {
			part_of_speech: part_of_speech.into(),
			senses,
		}
	}
}

/// A structured dictionary entry rendered by detail panes across platforms.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DictEntry {
	/// Canonical headword of the entry.
	pub headword: String,
	/// Phonetic transcriptions (pronunciation guides, pinyin, IPA).
	pub phonetics: Vec<Phonetic>,
	/// Definitions grouped by part of speech.
	pub groups: Vec<PartOfSpeechGroup>,
	/// Human-readable source dictionary name, when known.
	pub source: Option<String>,
	/// Optional raw plain-text fallback when the provider returns unstructured prose.
	pub raw_text: Option<String>,
}

impl DictEntry {
	/// Creates a minimal entry from unstructured plain text (such as OS dictionary output).
	pub fn plain(
		headword: impl Into<String>,
		raw_text: impl Into<String>,
		source: Option<impl Into<String>>,
	) -> Self {
		Self {
			headword: headword.into(),
			phonetics: Vec::new(),
			groups: Vec::new(),
			source: source.map(Into::into),
			raw_text: Some(raw_text.into()),
		}
	}

	/// Returns `true` when the entry carries neither structured senses nor fallback text.
	pub fn is_empty(&self) -> bool {
		let has_senses = self.groups.iter().any(|group| !group.senses.is_empty());
		let has_raw = self
			.raw_text
			.as_deref()
			.is_some_and(|text| !text.trim().is_empty());
		!has_senses && !has_raw
	}

	/// Returns a concise single-line summary suitable for result list subtitles.
	pub fn summary(&self) -> Option<&str> {
		for group in &self.groups {
			for sense in &group.senses {
				let trimmed = sense.definition.trim();
				if !trimmed.is_empty() {
					return Some(trimmed);
				}
			}
		}

		self
			.raw_text
			.as_deref()
			.and_then(|text| text.lines().map(str::trim).find(|line| !line.is_empty()))
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn summary_prefers_first_structured_sense() {
		let entry = DictEntry {
			headword: "serendipity".into(),
			phonetics: vec![Phonetic::new(Some("US"), "/ˌsɛr.ənˈdɪp.ə.ti/")],
			groups: vec![PartOfSpeechGroup::new(
				"noun",
				vec![Sense::new(
					"The occurrence of finding valuable things unexpectedly.",
				)],
			)],
			source: Some("TestDict".into()),
			raw_text: Some("fallback line".into()),
		};

		assert!(!entry.is_empty());
		assert_eq!(
			entry.summary(),
			Some("The occurrence of finding valuable things unexpectedly.")
		);
	}

	#[test]
	fn plain_entry_falls_back_to_first_non_empty_line() {
		let entry = DictEntry::plain("apple", "\n  A round fruit.\nSecond line.", None::<&str>);
		assert!(!entry.is_empty());
		assert_eq!(entry.summary(), Some("A round fruit."));

		let blank = DictEntry::plain("empty", "   \n\t ", None::<&str>);
		assert!(blank.is_empty());
		assert_eq!(blank.summary(), None);
	}
}
