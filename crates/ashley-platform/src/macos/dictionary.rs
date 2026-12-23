//! macOS offline system dictionary provider via `DCSCopyTextDefinition`.
//!
//! Queries all system dictionaries enabled in macOS Dictionary.app at zero
//! runtime/storage cost and structures the returned prose into [`DictEntry`]
//! while preserving `raw_text` as a lossless fallback.

use core::ffi::c_void;
use core::ptr;

use ashley_dict::{
	DictEntry, DictionaryProvider, LookupError, LookupRequest, PartOfSpeechGroup, Phonetic, Sense,
};

use crate::macos::cf::{
	CFRange, CFRef, CFTypeRef, cf_string_from_str, cf_string_len, cf_string_to_rust,
};

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
	fn DCSCopyTextDefinition(
		dictionary: *const c_void,
		text_string: CFTypeRef,
		range: CFRange,
	) -> CFTypeRef;
}

/// Offline dictionary provider backed by macOS Dictionary Services (`CoreServices`).
#[derive(Debug, Default, Clone, Copy)]
pub struct MacSystemDictionary;

impl MacSystemDictionary {
	/// Queries the macOS system dictionary directly for a single word or phrase.
	pub fn lookup_raw(word: &str) -> Option<String> {
		let trimmed = word.trim();
		if trimmed.is_empty() {
			return None;
		}
		let cf_query = cf_string_from_str(trimmed)?;
		// SAFETY: `cf_query` is a valid owned `CFStringRef`.
		let utf16_len = unsafe { cf_string_len(cf_query.as_ptr()) };
		if utf16_len <= 0 {
			return None;
		}
		let range = CFRange {
			location: 0,
			length: utf16_len,
		};
		// SAFETY: passing null for `dictionary` searches all active system dictionaries;
		// the returned `CFStringRef` follows the Copy rule and is owned by `CFRef`.
		let raw = unsafe { DCSCopyTextDefinition(ptr::null(), cf_query.as_ptr(), range) };
		let owned = unsafe { CFRef::from_owned(raw) }?;
		unsafe { cf_string_to_rust(owned.as_ptr()) }
	}
}

impl DictionaryProvider for MacSystemDictionary {
	fn id(&self) -> &str {
		"system"
	}

	fn display_name(&self) -> &str {
		"macOS System Dictionary"
	}

	fn lookup(&self, request: &LookupRequest) -> Result<Vec<DictEntry>, LookupError> {
		let query = request.query.trim();
		if query.is_empty() || request.limit == 0 {
			return Ok(Vec::new());
		}

		let Some(raw) = Self::lookup_raw(query) else {
			return Ok(Vec::new());
		};
		if raw.trim().is_empty() {
			return Ok(Vec::new());
		}

		Ok(vec![parse_dcs_definition(query, &raw)])
	}
}

/// Best-effort structured parser over plain text returned by `DCSCopyTextDefinition`.
///
/// Always retains `raw_text` so native detail panes can fall back gracefully
/// whenever an uncommon dictionary format diverges from Oxford/Apple conventions.
pub fn parse_dcs_definition(fallback_headword: &str, raw: &str) -> DictEntry {
	let cleaned = raw.trim();
	let mut headword = fallback_headword.trim().to_owned();
	let mut phonetics = Vec::new();
	let mut remainder = cleaned;

	// Apple Oxford/Chinese dictionaries typically begin with:
	// `headword | ˈphonetic | noun 1 ...` or `headword /phonetic/ ...`.
	if let Some((before, after_first)) = remainder.split_once('|')
		&& let Some((phonetic, rest)) = after_first.split_once('|')
	{
		let candidate_head = before.trim();
		if !candidate_head.is_empty() && candidate_head.chars().count() <= 64 {
			headword = candidate_head.to_owned();
		}
		let trimmed_phonetic = phonetic.trim();
		if !trimmed_phonetic.is_empty() {
			phonetics.push(Phonetic::new(None::<&str>, format!("/{trimmed_phonetic}/")));
		}
		remainder = rest.trim();
	} else if let Some(first_space) = remainder.find(char::is_whitespace) {
		let candidate_head = remainder[..first_space].trim();
		if candidate_head.eq_ignore_ascii_case(&headword) {
			remainder = remainder[first_space..].trim();
		}
	}

	let groups = parse_pos_groups(remainder);

	DictEntry {
		headword,
		phonetics,
		groups,
		source: Some("macOS Dictionary".into()),
		raw_text: Some(cleaned.to_owned()),
	}
}

const POS_MARKERS: &[&str] = &[
	"noun",
	"verb",
	"adjective",
	"adverb",
	"preposition",
	"conjunction",
	"interjection",
	"pronoun",
	"exclamation",
	"determiner",
	"名词",
	"动词",
	"形容词",
	"副词",
];

fn parse_pos_groups(body: &str) -> Vec<PartOfSpeechGroup> {
	let trimmed = body.trim();
	if trimmed.is_empty() {
		return Vec::new();
	}

	// Detect an optional leading part-of-speech token.
	let mut pos_label = String::new();
	let mut content = trimmed;
	for &marker in POS_MARKERS {
		if let Some(rest) = content.strip_prefix(marker)
			&& (rest.is_empty() || rest.starts_with(char::is_whitespace))
		{
			pos_label = marker.to_owned();
			content = rest.trim();
			break;
		}
	}

	// Split bullet-separated senses (`•`) when present; otherwise keep as one sense.
	let senses: Vec<Sense> = if content.contains('•') {
		content
			.split('•')
			.map(str::trim)
			.filter(|s| !s.is_empty())
			.map(Sense::new)
			.collect()
	} else if !content.is_empty() {
		vec![Sense::new(content)]
	} else {
		Vec::new()
	};

	if senses.is_empty() {
		Vec::new()
	} else {
		vec![PartOfSpeechGroup::new(pos_label, senses)]
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn parses_oxford_style_dcs_text() {
		let raw = "apple | ˈapəl | noun 1 the round fruit of a tree • a tree bearing apples";
		let entry = parse_dcs_definition("apple", raw);
		assert_eq!(entry.headword, "apple");
		assert_eq!(entry.phonetics.len(), 1);
		assert_eq!(entry.phonetics[0].text, "/ˈapəl/");
		assert_eq!(entry.groups.len(), 1);
		assert_eq!(entry.groups[0].part_of_speech, "noun");
		assert_eq!(entry.groups[0].senses.len(), 2);
		assert!(entry.raw_text.is_some());
	}

	#[test]
	fn queries_live_macos_system_dictionary() {
		let provider = MacSystemDictionary;
		let results = provider
			.lookup(&LookupRequest::new("apple"))
			.expect("system dictionary call should not error");
		// On macOS with at least one system dictionary enabled, "apple" returns a definition.
		// If a headless CI image has no dictionaries installed, allow empty without panicking.
		if let Some(entry) = results.first() {
			assert!(!entry.is_empty());
			assert!(entry.summary().is_some());
		}
	}
}
