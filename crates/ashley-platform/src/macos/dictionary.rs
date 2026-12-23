//! macOS offline system dictionary provider via `DCSCopyTextDefinition`.
//!
//! Queries all system dictionaries enabled in macOS Dictionary.app at zero
//! runtime/storage cost and structures the returned prose into [`DictEntry`]
//! while preserving `raw_text` as a lossless fallback.

use core::ffi::c_void;
use core::ptr;

use ashley_dict::{
	DictEntry, DictionaryProvider, Example, LookupError, LookupRequest, PartOfSpeechGroup, Phonetic,
	Sense,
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
/// Handles real Apple Oxford English/Chinese dictionary conventions:
/// - `headword | BrE ..., AmE ... | ...` labeled phonetics
/// - `苹果 pínɡɡuǒ noun apple` unpiped pinyin + POS headers
/// - `A. intransitive verb ... B. transitive verb ...` multi-POS sections
/// - circled sense numbers (`①`..`⑳`) and `•` bullets
/// - `▸` inline usage examples
///
/// Always retains `raw_text` so native detail panes can fall back gracefully.
pub fn parse_dcs_definition(fallback_headword: &str, raw: &str) -> DictEntry {
	let cleaned = raw.trim();
	let mut headword = fallback_headword.trim().to_owned();
	let mut phonetics = Vec::new();
	let mut remainder = cleaned;

	if let Some((before, after_first)) = remainder.split_once('|')
		&& let Some((phonetic_block, rest)) = after_first.split_once('|')
	{
		let candidate_head = before.trim();
		if !candidate_head.is_empty() && candidate_head.chars().count() <= 64 {
			headword = candidate_head.to_owned();
		}
		parse_phonetic_block(phonetic_block, &mut phonetics);
		remainder = rest.trim();
	} else if let Some(rest_after_head) = strip_headword_prefix(remainder, &headword) {
		remainder = rest_after_head;
		// Chinese-English entries often carry unpiped pinyin before the POS marker
		// (for example, `苹果 pínɡɡuǒ noun apple`).
		if let Some((pinyin, after_pinyin)) = extract_leading_pinyin_before_pos(remainder) {
			phonetics.push(Phonetic::new(Some("Pinyin"), pinyin));
			remainder = after_pinyin;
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

fn parse_phonetic_block(block: &str, out: &mut Vec<Phonetic>) {
	for part in block.split(',') {
		let trimmed = part.trim();
		if trimmed.is_empty() {
			continue;
		}
		let known_labels = ["BrE", "AmE", "UK", "US", "Pinyin"];
		let mut matched_label = None;
		for label in known_labels {
			if let Some(rest) = trimmed.strip_prefix(label)
				&& rest.starts_with(char::is_whitespace)
			{
				let body = rest.trim();
				if !body.is_empty() {
					matched_label = Some((label, body));
				}
				break;
			}
		}

		if let Some((label, body)) = matched_label {
			out.push(Phonetic::new(Some(label), wrap_slashes(body)));
		} else {
			out.push(Phonetic::new(None::<&str>, wrap_slashes(trimmed)));
		}
	}
}

fn wrap_slashes(text: &str) -> String {
	if text.starts_with('/') && text.ends_with('/') {
		text.to_owned()
	} else {
		format!("/{text}/")
	}
}

fn strip_headword_prefix<'a>(text: &'a str, headword: &str) -> Option<&'a str> {
	let first_space = text.find(char::is_whitespace)?;
	let candidate = text[..first_space].trim();
	if candidate.eq_ignore_ascii_case(headword) {
		Some(text[first_space..].trim())
	} else {
		None
	}
}

fn extract_leading_pinyin_before_pos(text: &str) -> Option<(&str, &str)> {
	// If text already starts with a POS marker, there is no leading pinyin token.
	if match_pos_prefix(text).is_some() {
		return None;
	}
	let first_space = text.find(char::is_whitespace)?;
	let candidate = text[..first_space].trim();
	let rest = text[first_space..].trim();
	if !candidate.is_empty() && match_pos_prefix(rest).is_some() {
		Some((candidate, rest))
	} else {
		None
	}
}

// Ordered longest-first so compound labels match before single words.
const POS_MARKERS: &[&str] = &[
	"intransitive verb",
	"transitive verb",
	"phrasal verb",
	"auxiliary verb",
	"modal verb",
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

fn match_pos_prefix(text: &str) -> Option<(&'static str, &str)> {
	for &marker in POS_MARKERS {
		if let Some(rest) = text.strip_prefix(marker)
			&& (rest.is_empty() || rest.starts_with(char::is_whitespace))
		{
			return Some((marker, rest.trim()));
		}
	}
	None
}

/// Splits body text into `PartOfSpeechGroup` sections on `A. <pos>`, `B. <pos>`,
/// or a single leading `<pos>` marker, then parses circled senses and `▸` examples.
fn parse_pos_groups(body: &str) -> Vec<PartOfSpeechGroup> {
	let trimmed = body.trim();
	if trimmed.is_empty() {
		return Vec::new();
	}

	let sections = split_lettered_pos_sections(trimmed);
	let mut groups = Vec::new();

	for (pos_label, content) in sections {
		let senses = parse_senses(content);
		if !senses.is_empty() {
			groups.push(PartOfSpeechGroup::new(pos_label, senses));
		}
	}

	groups
}

fn split_lettered_pos_sections(text: &str) -> Vec<(String, &str)> {
	let bytes = text.as_bytes();
	let mut markers: Vec<(usize, String, usize)> = Vec::new();

	for (idx, ch) in text.char_indices() {
		// Look for `A. <pos>`, `B. <pos>`, ... at start or after whitespace.
		if ch.is_ascii_uppercase()
			&& (idx == 0 || bytes[idx - 1].is_ascii_whitespace())
			&& idx + 3 < text.len()
			&& bytes[idx + 1] == b'.'
			&& bytes[idx + 2] == b' '
		{
			let after_letter = &text[idx + 3..];
			if let Some((pos, _)) = match_pos_prefix(after_letter) {
				let content_start = idx + 3 + pos.len();
				markers.push((idx, pos.to_owned(), content_start));
			}
		}
	}

	if !markers.is_empty() {
		let mut out = Vec::with_capacity(markers.len());
		for i in 0..markers.len() {
			let (_, ref pos, content_start) = markers[i];
			let content_end = markers.get(i + 1).map_or(text.len(), |m| m.0);
			let slice = text[content_start..content_end].trim();
			out.push((pos.clone(), slice));
		}
		return out;
	}

	// Single leading POS marker (for example, `noun ...`).
	if let Some((pos, rest)) = match_pos_prefix(text) {
		return vec![(pos.to_owned(), rest)];
	}

	vec![(String::new(), text)]
}

fn parse_senses(content: &str) -> Vec<Sense> {
	let trimmed = content.trim();
	if trimmed.is_empty() {
		return Vec::new();
	}

	// Prefer circled sense markers (`①`..`⑳`) when present, else `•`, else single sense.
	let chunks: Vec<&str> = if trimmed.chars().any(is_circled_number) {
		split_on_circled_numbers(trimmed)
	} else if trimmed.contains('•') {
		trimmed
			.split('•')
			.map(str::trim)
			.filter(|s| !s.is_empty())
			.collect()
	} else {
		vec![trimmed]
	};

	chunks.into_iter().filter_map(parse_single_sense).collect()
}

fn is_circled_number(ch: char) -> bool {
	('\u{2460}'..='\u{2473}').contains(&ch)
}

fn split_on_circled_numbers(text: &str) -> Vec<&str> {
	let mut starts: Vec<(usize, usize)> = Vec::new();
	for (idx, ch) in text.char_indices() {
		if is_circled_number(ch) {
			starts.push((idx, idx + ch.len_utf8()));
		}
	}

	let mut out = Vec::with_capacity(starts.len());
	for i in 0..starts.len() {
		let content_start = starts[i].1;
		let content_end = starts.get(i + 1).map_or(text.len(), |s| s.0);
		let slice = text[content_start..content_end].trim();
		if !slice.is_empty() {
			out.push(slice);
		}
	}
	out
}

fn parse_single_sense(chunk: &str) -> Option<Sense> {
	let mut parts = chunk.split('▸').map(str::trim).filter(|s| !s.is_empty());
	let definition = parts.next()?.to_owned();
	let examples: Vec<Example> = parts.map(Example::new).collect();
	Some(Sense {
		definition,
		examples,
		synonyms: Vec::new(),
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn parses_real_apple_oxford_english_chinese_entries() {
		let apple_raw = "apple | BrE ˈapl, AmE ˈæp(ə)l | noun (fruit) 苹果 píngguǒ; (tree) 苹果树 píngguǒ shù▸ the apple of sb's eye figurative 掌上明珠▸ there's a bad apple in every bunch 哪儿都有害群之马";
		let apple = parse_dcs_definition("apple", apple_raw);
		assert_eq!(apple.headword, "apple");
		assert_eq!(apple.phonetics.len(), 2);
		assert_eq!(apple.phonetics[0].label.as_deref(), Some("BrE"));
		assert_eq!(apple.phonetics[0].text, "/ˈapl/");
		assert_eq!(apple.phonetics[1].label.as_deref(), Some("AmE"));
		assert_eq!(apple.groups.len(), 1);
		assert_eq!(apple.groups[0].part_of_speech, "noun");
		assert_eq!(apple.groups[0].senses.len(), 1);
		assert_eq!(apple.groups[0].senses[0].examples.len(), 2);

		let serendipity_raw = "serendipity | BrE ˌsɛrənˈdɪpɪti, AmE ˌsɛrənˈdɪpədi | noun formal ① uncountable (luck) 机缘凑巧 jīyuán còuqiǎo ② countable (unplanned event) 巧事 qiǎo shì";
		let ser = parse_dcs_definition("serendipity", serendipity_raw);
		assert_eq!(ser.groups.len(), 1);
		assert_eq!(ser.groups[0].part_of_speech, "noun");
		assert_eq!(ser.groups[0].senses.len(), 2);
		assert!(ser.groups[0].senses[0].definition.contains("机缘凑巧"));
		assert!(ser.groups[0].senses[1].definition.contains("巧事"));
	}

	#[test]
	fn parses_chinese_headword_and_multi_pos_sections() {
		let zh = parse_dcs_definition("苹果", "苹果 pínɡɡuǒ noun apple");
		assert_eq!(zh.headword, "苹果");
		assert_eq!(zh.phonetics.len(), 1);
		assert_eq!(zh.phonetics[0].label.as_deref(), Some("Pinyin"));
		assert_eq!(zh.phonetics[0].text, "pínɡɡuǒ");
		assert_eq!(zh.groups[0].part_of_speech, "noun");
		assert_eq!(zh.groups[0].senses[0].definition, "apple");

		let multi = parse_dcs_definition(
			"run",
			"run | BrE rʌn, AmE rən | A. intransitive verb ① (move quickly) 跑 pǎo▸ run and catch him! 赶紧去追他！ ② (as sport) 跑步 pǎobù B. transitive verb ① (manage) 经营 jīngyíng",
		);
		assert_eq!(multi.groups.len(), 2);
		assert_eq!(multi.groups[0].part_of_speech, "intransitive verb");
		assert_eq!(multi.groups[0].senses.len(), 2);
		assert_eq!(multi.groups[0].senses[0].examples.len(), 1);
		assert_eq!(multi.groups[1].part_of_speech, "transitive verb");
		assert_eq!(multi.groups[1].senses.len(), 1);
	}

	#[test]
	fn queries_live_macos_system_dictionary() {
		let provider = MacSystemDictionary;
		let results = provider
			.lookup(&LookupRequest::new("apple"))
			.expect("system dictionary call should not error");
		if let Some(entry) = results.first() {
			assert!(!entry.is_empty());
			assert!(entry.summary().is_some());
		}
	}
}
