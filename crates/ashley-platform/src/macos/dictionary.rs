//! macOS offline system dictionary provider.
//!
//! Combines private `DictionaryServices` prefix/exact search
//! (`DCSCopyActiveDictionaries` + `DCSCopyRecordsForSearchString`, resolved via
//! `dlsym` with fallback to public `DCSCopyTextDefinition`) and AppKit's public
//! `NSSpellChecker` (`completions` + `guesses`) to return ranked exact matches,
//! frequency-ordered completions, bilingual prefix/phrase matches, and spelling
//! suggestions while structuring definitions into [`DictEntry`] with `raw_text`
//! preserved as a lossless fallback.

use std::collections::HashSet;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::{self, NonNull};
use std::sync::OnceLock;

use ashley_dict::{
	DictEntry, DictionaryProvider, Example, LookupError, LookupRequest, PartOfSpeechGroup, Phonetic,
	Sense,
};
use objc2_core_foundation::{CFArray, CFDictionary, CFRange, CFRetained, CFString, CFType};
use objc2_core_services::DCSCopyTextDefinition;

// MARK: Public provider

/// Offline dictionary provider backed by macOS Dictionary Services and `NSSpellChecker`.
#[derive(Debug, Default, Clone, Copy)]
pub struct MacSystemDictionary;

impl MacSystemDictionary {
	/// Queries the macOS system dictionary directly for a single word or phrase
	/// via the public `DCSCopyTextDefinition` API.
	pub fn lookup_raw(word: &str) -> Option<String> {
		let trimmed = word.trim();
		if trimmed.is_empty() {
			return None;
		}
		let cf_query = CFString::from_str(trimmed);
		let utf16_len = cf_query.length();
		if utf16_len <= 0 {
			return None;
		}
		let range = CFRange {
			location: 0,
			length: utf16_len,
		};
		// SAFETY: passing `None` searches all active system dictionaries and `range`
		// is bounded by `cf_query.length()` UTF-16 code units.
		let definition = unsafe { DCSCopyTextDefinition(None, &cf_query, range) }?;
		Some(definition.to_string())
	}

	/// Pre-warms active offline dictionary indices and the AppleSpell XPC
	/// connection so the first interactive lookup avoids cold-start latency.
	pub fn warm_up() {
		if let Some(dcs) = PrivateDcs::get() {
			let active_dicts = dcs.active_offline_dictionaries();
			let probe_latin = CFString::from_str("a");
			let probe_cjk = CFString::from_str("苹");
			for dict in &active_dicts {
				let _ = dcs.search_records(dict, &probe_latin, DCS_SEARCH_PREFIX, 1);
				let _ = dcs.search_records(dict, &probe_cjk, DCS_SEARCH_PREFIX, 1);
			}
		}
		let _ = spell_completions("a");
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
		let limit = request.limit;
		if query.is_empty() || limit == 0 {
			return Ok(Vec::new());
		}

		let dcs = PrivateDcs::get();
		let active_dicts = dcs
			.map(PrivateDcs::active_offline_dictionaries)
			.unwrap_or_default();

		let mut entries = Vec::with_capacity(limit.min(32));
		let mut seen_keys = HashSet::new();

		// Stage 0: Exact match for the user's query itself always ranks first.
		let has_exact = if let Some(entry) = lookup_exact_word(dcs, &active_dicts, query) {
			push_unique_entry(&mut entries, &mut seen_keys, entry, limit);
			true
		} else {
			false
		};

		if entries.len() >= limit {
			return Ok(entries);
		}

		let use_spell_checker = should_query_spell_checker(query);

		// Stage 1: Frequency-ranked Latin prefix completions from `NSSpellChecker`,
		// placed ahead of alphabetical dictionary trie order so common words surface first.
		if use_spell_checker {
			let max_candidates = limit.saturating_mul(2).clamp(16, 36);
			for candidate in spell_completions(query).into_iter().take(max_candidates) {
				if candidate.eq_ignore_ascii_case(query) || is_unrequested_possessive(&candidate, query) {
					continue;
				}
				if seen_keys.contains(&normalize_headword_key(&candidate)) {
					continue;
				}
				if let Some(entry) = lookup_exact_word(dcs, &active_dicts, &candidate)
					&& push_unique_entry(&mut entries, &mut seen_keys, entry, limit)
				{
					return Ok(entries);
				}
			}
		}

		// Stage 2: Native dictionary trie prefix matches across active offline
		// dictionaries (covers Chinese prefixes, multi-word phrases, and fallback
		// English prefixes beyond `NSSpellChecker`).
		if let Some(dcs) = dcs
			&& !active_dicts.is_empty()
		{
			collect_dcs_prefix_entries(
				dcs,
				&active_dicts,
				query,
				limit,
				&mut entries,
				&mut seen_keys,
			);
			if entries.len() >= limit {
				return Ok(entries);
			}
		}

		// Stage 3: Spelling / near-miss suggestions when the query had no exact match.
		if !has_exact && use_spell_checker {
			let max_candidates = limit.clamp(12, 24);
			for guess in spell_guesses(query).into_iter().take(max_candidates) {
				if is_unrequested_possessive(&guess, query)
					|| seen_keys.contains(&normalize_headword_key(&guess))
				{
					continue;
				}
				if let Some(entry) = lookup_exact_word(dcs, &active_dicts, &guess)
					&& push_unique_entry(&mut entries, &mut seen_keys, entry, limit)
				{
					return Ok(entries);
				}
			}
		}

		Ok(entries)
	}
}

fn normalize_headword_key(text: &str) -> String {
	text.trim().to_lowercase()
}

fn is_unrequested_possessive(candidate: &str, query: &str) -> bool {
	if query.contains('\'') || query.contains('’') {
		return false;
	}
	candidate.ends_with("'s")
		|| candidate.ends_with("’s")
		|| candidate.ends_with("'S")
		|| candidate.ends_with("’S")
}

/// Appends `entry` if it is non-empty and its canonical headword has not yet been
/// emitted. Returns `true` once `entries` reaches `limit`.
fn push_unique_entry(
	entries: &mut Vec<DictEntry>,
	seen_keys: &mut HashSet<String>,
	entry: DictEntry,
	limit: usize,
) -> bool {
	if entry.is_empty() || entry.headword.trim().is_empty() {
		return entries.len() >= limit;
	}
	let key = normalize_headword_key(&entry.headword);
	if seen_keys.insert(key) {
		entries.push(entry);
	}
	entries.len() >= limit
}

fn lookup_exact_word(
	dcs: Option<&PrivateDcs>,
	active_dicts: &[CFRetained<CFType>],
	word: &str,
) -> Option<DictEntry> {
	if let Some(dcs) = dcs
		&& !active_dicts.is_empty()
	{
		if let Some(entry) = dcs.lookup_exact_in_dicts(active_dicts, word) {
			return Some(entry);
		}
		return None;
	}

	let raw = MacSystemDictionary::lookup_raw(word)?;
	if raw.trim().is_empty() {
		return None;
	}
	Some(parse_dcs_definition(word, &raw))
}

fn collect_dcs_prefix_entries(
	dcs: &PrivateDcs,
	active_dicts: &[CFRetained<CFType>],
	query: &str,
	limit: usize,
	entries: &mut Vec<DictEntry>,
	seen_keys: &mut HashSet<String>,
) {
	let cf_query = CFString::from_str(query);
	for dict in active_dicts {
		let remaining = limit.saturating_sub(entries.len());
		if remaining == 0 {
			break;
		}
		// Dictionary indices store one record per inflected form (for example
		// `applaud` / `applauded` / `applauding` / `applauds`), so oversample
		// before deduplicating by canonical headword.
		let max_records = remaining.saturating_mul(3).clamp(16, 96) as i64;
		let Some(records) = dcs.search_records(dict, &cf_query, DCS_SEARCH_PREFIX, max_records) else {
			continue;
		};
		for idx in 0..records.count() {
			let Some(record) = cf_array_cf_type(&records, idx) else {
				continue;
			};
			let Some(headword) = dcs.record_canonical_headword(&record) else {
				continue;
			};
			if seen_keys.contains(&normalize_headword_key(&headword)) {
				continue;
			}
			let Some(raw) = dcs.record_plain_text(&record) else {
				continue;
			};
			if raw.trim().is_empty() {
				continue;
			}
			let entry = parse_dcs_definition(&headword, &raw);
			if push_unique_entry(entries, seen_keys, entry, limit) {
				return;
			}
		}
	}
}

// MARK: Private DictionaryServices bridge

// Darwin `<dlfcn.h>` flag for lazy symbol binding.
const RTLD_LAZY: c_int = 0x1;

// Private `DCSCopyRecordsForSearchString` search method codes verified against
// `DictionaryServices.framework` (`DCSIDXDictionary::searchByString`).
const DCS_SEARCH_EXACT: i64 = 0;
const DCS_SEARCH_PREFIX: i64 = 1;

// Private `DCSRecordCopyData` output style code returning plain text.
const DCS_RECORD_STYLE_PLAIN_TEXT: i64 = 3;

unsafe extern "C" {
	fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
	fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

type DcsGetActiveDictionariesFn = unsafe extern "C" fn() -> Option<NonNull<CFArray>>;
type DcsCopyActiveDictionariesFn =
	unsafe extern "C" fn(filter_options: Option<&CFDictionary>) -> Option<NonNull<CFArray>>;
type DcsDictionaryIsNetworkServiceFn = unsafe extern "C" fn(dictionary: &CFType) -> u8;
type DcsCopyRecordsForSearchStringFn = unsafe extern "C" fn(
	dictionary: &CFType,
	search_string: &CFString,
	method: i64,
	max_record_count: i64,
) -> Option<NonNull<CFArray>>;
type DcsRecordGetStringFn = unsafe extern "C" fn(record: &CFType) -> Option<NonNull<CFString>>;
type DcsRecordCopyDataFn =
	unsafe extern "C" fn(record: &CFType, style: i64) -> Option<NonNull<CFString>>;

/// Dynamically resolved private `DictionaryServices` entry points.
///
/// Resolved via `dlsym` rather than direct linking so a future macOS change
/// degrades cleanly to public `DCSCopyTextDefinition` instead of failing at launch.
struct PrivateDcs {
	get_active_dictionaries: Option<DcsGetActiveDictionariesFn>,
	copy_active_dictionaries: Option<DcsCopyActiveDictionariesFn>,
	is_network_service: Option<DcsDictionaryIsNetworkServiceFn>,
	copy_records_for_search_string: DcsCopyRecordsForSearchStringFn,
	record_get_raw_headword: Option<DcsRecordGetStringFn>,
	record_get_title: Option<DcsRecordGetStringFn>,
	record_get_headword: DcsRecordGetStringFn,
	record_copy_data: DcsRecordCopyDataFn,
}

impl PrivateDcs {
	fn get() -> Option<&'static Self> {
		static INSTANCE: OnceLock<Option<PrivateDcs>> = OnceLock::new();
		INSTANCE.get_or_init(Self::load).as_ref()
	}

	fn load() -> Option<Self> {
		// SAFETY: System framework path is a static NUL-terminated string; the
		// handle stays open for the lifetime of the process.
		let handle = unsafe {
			dlopen(
				c"/System/Library/Frameworks/CoreServices.framework/CoreServices".as_ptr(),
				RTLD_LAZY,
			)
		};
		if handle.is_null() {
			return None;
		}

		// SAFETY: Each symbol signature matches the exported `DictionaryServices`
		// ABI (`CoreServices.framework/Frameworks/DictionaryServices.framework`).
		unsafe {
			let get_active_dictionaries = resolve_symbol(handle, c"DCSGetActiveDictionaries");
			let copy_active_dictionaries = resolve_symbol(handle, c"DCSCopyActiveDictionaries");
			if get_active_dictionaries.is_none() && copy_active_dictionaries.is_none() {
				return None;
			}
			Some(Self {
				get_active_dictionaries,
				copy_active_dictionaries,
				is_network_service: resolve_symbol(handle, c"DCSDictionaryIsNetworkService"),
				copy_records_for_search_string: resolve_symbol(handle, c"DCSCopyRecordsForSearchString")?,
				record_get_raw_headword: resolve_symbol(handle, c"DCSRecordGetRawHeadword"),
				record_get_title: resolve_symbol(handle, c"DCSRecordGetTitle"),
				record_get_headword: resolve_symbol(handle, c"DCSRecordGetHeadword")?,
				record_copy_data: resolve_symbol(handle, c"DCSRecordCopyData")?,
			})
		}
	}

	/// Returns active offline dictionaries in Dictionary.app's configured priority order.
	fn active_offline_dictionaries(&self) -> Vec<CFRetained<CFType>> {
		// Prefer `DCSGetActiveDictionaries()` (cached by DictionaryServices, ~0.01ms)
		// and retain each element; fall back to `DCSCopyActiveDictionaries(NULL)`.
		if let Some(get_active) = self.get_active_dictionaries {
			// SAFETY: `DCSGetActiveDictionaries` follows the CF Get rule (borrowed `CFArray`).
			if let Some(raw) = unsafe { get_active() } {
				let array = unsafe { raw.as_ref() };
				return self.collect_offline_dicts(array);
			}
		}

		if let Some(copy_active) = self.copy_active_dictionaries {
			// SAFETY: `DCSCopyActiveDictionaries(NULL)` follows the CF Copy rule.
			if let Some(array) = unsafe { copy_active(None).map(|raw| CFRetained::from_raw(raw)) } {
				return self.collect_offline_dicts(&array);
			}
		}

		Vec::new()
	}

	fn collect_offline_dicts(&self, array: &CFArray) -> Vec<CFRetained<CFType>> {
		let mut dicts = Vec::with_capacity(array.count().max(0) as usize);
		for idx in 0..array.count() {
			let Some(dict) = cf_array_cf_type(array, idx) else {
				continue;
			};
			if let Some(is_network) = self.is_network_service {
				// SAFETY: `dict` is a valid `DCSDictionaryRef` owned by `CFRetained`.
				if unsafe { is_network(&dict) } != 0 {
					continue;
				}
			}
			dicts.push(dict);
		}
		dicts
	}

	fn search_records(
		&self,
		dict: &CFType,
		query: &CFString,
		method: i64,
		max_count: i64,
	) -> Option<CFRetained<CFArray>> {
		if max_count <= 0 {
			return None;
		}
		// SAFETY: `dict` is a non-null `DCSDictionaryRef` (passing null crashes inside
		// `DCSDictionary::primaryLocale`), and the returned `CFArray` follows the Copy rule.
		unsafe {
			(self.copy_records_for_search_string)(dict, query, method, max_count)
				.map(|raw| CFRetained::from_raw(raw))
		}
	}

	fn record_canonical_headword(&self, record: &CFType) -> Option<String> {
		// Prefer `DCSRecordGetRawHeadword` because `DCSRecordGetHeadword` appends
		// pinyin to Chinese entries (for example `"苹果  píngguǒ"`), whereas
		// `RawHeadword` yields clean `"苹果"` across both English and Chinese dicts.
		let getters: [Option<DcsRecordGetStringFn>; 3] = [
			self.record_get_raw_headword,
			self.record_get_title,
			Some(self.record_get_headword),
		];
		for getter in getters.into_iter().flatten() {
			// SAFETY: `DCSRecordGet*` follows the CF Get rule (borrowed `CFString`).
			if let Some(ptr) = unsafe { getter(record) } {
				let text = unsafe { ptr.as_ref() }.to_string();
				let trimmed = text.trim();
				if !trimmed.is_empty() {
					return Some(trimmed.to_owned());
				}
			}
		}
		None
	}

	fn record_plain_text(&self, record: &CFType) -> Option<String> {
		// SAFETY: `DCSRecordCopyData` follows the CF Copy rule.
		let cf_str = unsafe {
			(self.record_copy_data)(record, DCS_RECORD_STYLE_PLAIN_TEXT)
				.map(|raw| CFRetained::from_raw(raw))
		}?;
		Some(cf_str.to_string())
	}

	fn lookup_exact_in_dicts(
		&self,
		active_dicts: &[CFRetained<CFType>],
		word: &str,
	) -> Option<DictEntry> {
		let cf_query = CFString::from_str(word);
		for dict in active_dicts {
			let Some(records) = self.search_records(dict, &cf_query, DCS_SEARCH_EXACT, 2) else {
				continue;
			};
			for idx in 0..records.count() {
				let Some(record) = cf_array_cf_type(&records, idx) else {
					continue;
				};
				let Some(raw) = self.record_plain_text(&record) else {
					continue;
				};
				if raw.trim().is_empty() {
					continue;
				}
				let headword = self
					.record_canonical_headword(&record)
					.unwrap_or_else(|| word.trim().to_owned());
				return Some(parse_dcs_definition(&headword, &raw));
			}
		}
		None
	}
}

/// Resolves a C symbol from `handle` and transmutes it to function pointer `F`.
///
/// # Safety
/// Caller must ensure `F` matches the exact C ABI of `symbol`.
unsafe fn resolve_symbol<F: Copy>(handle: *mut c_void, symbol: &CStr) -> Option<F> {
	// SAFETY: `handle` is valid and `symbol` is NUL-terminated.
	let ptr = unsafe { dlsym(handle, symbol.as_ptr()) };
	if ptr.is_null() {
		return None;
	}
	debug_assert_eq!(std::mem::size_of::<F>(), std::mem::size_of::<*mut c_void>());
	// SAFETY: Caller guarantees `F` is a function pointer matching `symbol`.
	Some(unsafe { std::mem::transmute_copy::<*mut c_void, F>(&ptr) })
}

fn cf_array_cf_type(array: &CFArray, idx: isize) -> Option<CFRetained<CFType>> {
	if idx < 0 || idx >= array.count() {
		return None;
	}
	// SAFETY: `idx` is checked against `0..array.count()` above and the array holds CFType objects.
	let raw = unsafe { array.value_at_index(idx) };
	let ptr = NonNull::new(raw.cast::<CFType>().cast_mut())?;
	// SAFETY: `ptr` is a valid CFType pointer borrowed from `array`.
	Some(unsafe { CFRetained::retain(ptr) })
}

// MARK: NSSpellChecker bridge

#[repr(C)]
#[derive(Clone, Copy)]
struct NSRange {
	location: usize,
	length: usize,
}

#[link(name = "objc", kind = "dylib")]
unsafe extern "C" {
	fn objc_getClass(name: *const c_char) -> *const c_void;
	fn sel_registerName(name: *const c_char) -> *const c_void;
	fn objc_msgSend();
	fn objc_autoreleasePoolPush() -> *mut c_void;
	fn objc_autoreleasePoolPop(pool: *mut c_void);
}

struct AutoreleasePool(*mut c_void);

impl AutoreleasePool {
	fn new() -> Self {
		// SAFETY: Pushing a thread-local Objective-C autorelease pool has no preconditions.
		Self(unsafe { objc_autoreleasePoolPush() })
	}
}

impl Drop for AutoreleasePool {
	fn drop(&mut self) {
		// SAFETY: `self.0` was returned by the matching `objc_autoreleasePoolPush`.
		unsafe { objc_autoreleasePoolPop(self.0) };
	}
}

struct SpellCheckerSelectors {
	shared: *const c_void,
	completions: *const c_void,
	guesses: *const c_void,
}

// SAFETY: Objective-C `SEL` pointers are immutable process-global identifiers.
unsafe impl Send for SpellCheckerSelectors {}
unsafe impl Sync for SpellCheckerSelectors {}

/// Ensures `AppKit` is loaded and returns `NSSpellChecker` selectors.
fn spell_checker_selectors() -> Option<&'static SpellCheckerSelectors> {
	static SELECTORS: OnceLock<Option<SpellCheckerSelectors>> = OnceLock::new();
	SELECTORS
		.get_or_init(|| {
			// Load AppKit dynamically so headless Rust tests (`cargo test`) have
			// `NSSpellChecker` registered even without linking `AppKit` directly.
			let appkit = unsafe {
				dlopen(
					c"/System/Library/Frameworks/AppKit.framework/AppKit".as_ptr(),
					RTLD_LAZY,
				)
			};
			if appkit.is_null() {
				return None;
			}
			// SAFETY: All selector strings are static NUL-terminated ASCII names.
			unsafe {
				let shared = sel_registerName(c"sharedSpellChecker".as_ptr());
				let completions = sel_registerName(
					c"completionsForPartialWordRange:inString:language:inSpellDocumentWithTag:".as_ptr(),
				);
				let guesses = sel_registerName(
					c"guessesForWordRange:inString:language:inSpellDocumentWithTag:".as_ptr(),
				);
				if shared.is_null() || completions.is_null() || guesses.is_null() {
					return None;
				}
				Some(SpellCheckerSelectors {
					shared,
					completions,
					guesses,
				})
			}
		})
		.as_ref()
}

/// Returns `true` for single-token queries containing ASCII letters where
/// `NSSpellChecker` can supply frequency-ranked completions or spelling guesses.
fn should_query_spell_checker(query: &str) -> bool {
	!query.chars().any(char::is_whitespace) && query.chars().any(|c| c.is_ascii_alphabetic())
}

fn spell_completions(query: &str) -> Vec<String> {
	let Some(sels) = spell_checker_selectors() else {
		return Vec::new();
	};
	query_spell_checker(query, sels.shared, sels.completions)
}

fn spell_guesses(query: &str) -> Vec<String> {
	let Some(sels) = spell_checker_selectors() else {
		return Vec::new();
	};
	query_spell_checker(query, sels.shared, sels.guesses)
}

fn query_spell_checker(
	query: &str,
	shared_sel: *const c_void,
	query_sel: *const c_void,
) -> Vec<String> {
	let cf_query = CFString::from_str(query);
	let utf16_len = cf_query.length();
	if utf16_len <= 0 {
		return Vec::new();
	}

	let _pool = AutoreleasePool::new();

	// SAFETY: `objc_getClass` and `objc_msgSend` are called with exact C ABIs
	// for `+[NSSpellChecker sharedSpellChecker]` and
	// `-[NSSpellChecker (completions|guesses)For...Range:inString:language:inSpellDocumentWithTag:]`.
	// `CFString` and `NSString`, as well as `CFArray` and `NSArray`, are toll-free bridged.
	unsafe {
		let cls = objc_getClass(c"NSSpellChecker".as_ptr());
		if cls.is_null() {
			return Vec::new();
		}

		type SharedFn = unsafe extern "C" fn(*const c_void, *const c_void) -> *const c_void;
		let send_shared: SharedFn = std::mem::transmute(objc_msgSend as *const c_void);
		let checker = send_shared(cls, shared_sel);
		if checker.is_null() {
			return Vec::new();
		}

		type QueryFn = unsafe extern "C" fn(
			*const c_void,
			*const c_void,
			NSRange,
			*const c_void,
			*const c_void,
			isize,
		) -> *const c_void;
		let send_query: QueryFn = std::mem::transmute(objc_msgSend as *const c_void);

		let range = NSRange {
			location: 0,
			length: utf16_len as usize,
		};
		let cf_query_ptr = ptr::from_ref::<CFString>(&cf_query).cast::<c_void>();
		let raw_array = send_query(checker, query_sel, range, cf_query_ptr, ptr::null(), 0);
		let Some(array_ptr) = NonNull::new(raw_array.cast::<CFArray>().cast_mut()) else {
			return Vec::new();
		};
		let array = array_ptr.as_ref();
		cf_array_strings(array)
	}
}

fn cf_array_strings(array: &CFArray) -> Vec<String> {
	let count = array.count();
	let mut out = Vec::with_capacity(count.max(0) as usize);
	for idx in 0..count {
		let Some(item) = cf_array_cf_type(array, idx) else {
			continue;
		};
		if let Ok(cf_str) = item.downcast::<CFString>() {
			let text = cf_str.to_string();
			let trimmed = text.trim();
			if !trimmed.is_empty() {
				out.push(trimmed.to_owned());
			}
		}
	}
	out
}

// MARK: Entry assembly and parsing

/// Best-effort structured parser over plain text returned by `DCSCopyTextDefinition`
/// or `DCSRecordCopyData`.
///
/// Handles real Apple Oxford English/Chinese dictionary conventions:
/// - `headword | BrE ..., AmE ... | ...` labeled phonetics
/// - `headword syl·la·bi·fied | ... | ...` NOAD syllabified headwords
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
		&& !contains_lettered_pos_marker(before)
	{
		let candidate_head = clean_parsed_headword(before.trim());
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

/// Cleans dictionary header artifacts from a parsed headword:
/// - NOAD middot syllabification echoed after the headword
///   (for example `"apple butter ap·ple but·ter"` -> `"apple butter"`)
/// - trailing homograph numbers (for example `"pale 1"` -> `"pale"`)
fn clean_parsed_headword(candidate: &str) -> &str {
	let without_syllabified = if let Some(dot_idx) = candidate.find('·') {
		if let Some(ws_idx) = candidate[..dot_idx].rfind(char::is_whitespace) {
			let prefix = candidate[..ws_idx].trim();
			if !prefix.is_empty() {
				prefix
			} else {
				candidate
			}
		} else {
			candidate
		}
	} else {
		candidate
	};

	if let Some(ws_idx) = without_syllabified.rfind(char::is_whitespace) {
		let suffix = without_syllabified[ws_idx..].trim();
		let prefix = without_syllabified[..ws_idx].trim();
		if !prefix.is_empty() && !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()) {
			return prefix;
		}
	}

	without_syllabified
}

/// Returns `true` when `text` already contains a lettered POS header such as
/// `A. adjective`, indicating a later `| ... |` block belongs to a heteronym
/// section rather than the entry's top-level headword header.
fn contains_lettered_pos_marker(text: &str) -> bool {
	let bytes = text.as_bytes();
	for (idx, ch) in text.char_indices() {
		if ch.is_ascii_uppercase()
			&& (idx == 0 || bytes[idx - 1].is_ascii_whitespace())
			&& idx + 3 < text.len()
			&& bytes[idx + 1] == b'.'
			&& bytes[idx + 2] == b' '
			&& match_pos_prefix(&text[idx + 3..]).is_some()
		{
			return true;
		}
	}
	false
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
	// Reject lettered POS section labels (`A.`, `B.`, ...) so they are not mistaken for pinyin.
	if !candidate.is_empty() && !candidate.ends_with('.') && match_pos_prefix(rest).is_some() {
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

// MARK: Tests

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
	fn strips_noad_syllabified_and_homograph_headwords() {
		let noad_raw = "apple ap·ple | ˈap(ə)l | noun the round fruit of a tree of the rose family";
		let entry = parse_dcs_definition("apple", noad_raw);
		assert_eq!(entry.headword, "apple");
		assert_eq!(entry.phonetics.len(), 1);
		assert_eq!(entry.phonetics[0].text, "/ˈap(ə)l/");
		assert_eq!(entry.groups[0].part_of_speech, "noun");

		let multi_word =
			"apple butter ap·ple but·ter | ˈap(ə)l ˌbədər | noun North American English a paste";
		let entry = parse_dcs_definition("apple butter", multi_word);
		assert_eq!(entry.headword, "apple butter");

		let homograph = "pale 1 | BrE peɪl, AmE peɪl | A. adjective ① (white) 苍白的";
		let entry = parse_dcs_definition("pale", homograph);
		assert_eq!(entry.headword, "pale");

		let heteronym = "appropriate A. adjective | BrE əˈprəʊprɪət, AmE əˈproʊpriət | ① (suitable) 适当的 B. transitive verb | BrE əˈprəʊprɪeɪt | ① 挪用";
		let entry = parse_dcs_definition("appropriate", heteronym);
		assert_eq!(entry.headword, "appropriate");
		assert_eq!(entry.groups.len(), 2);
		assert_eq!(entry.groups[0].part_of_speech, "adjective");
		assert_eq!(entry.groups[1].part_of_speech, "transitive verb");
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
	fn spell_checker_filter_handles_latin_phrases_and_cjk() {
		assert!(should_query_spell_checker("appl"));
		assert!(should_query_spell_checker("serendpty"));
		assert!(should_query_spell_checker("café"));
		assert!(!should_query_spell_checker("apple pie"));
		assert!(!should_query_spell_checker("苹果"));
		assert!(!should_query_spell_checker("12345"));

		assert!(is_unrequested_possessive("apple's", "apple"));
		assert!(is_unrequested_possessive("apple’s", "apple"));
		assert!(!is_unrequested_possessive("apple's", "apple's"));
		assert!(!is_unrequested_possessive("apples", "apple"));
	}

	#[test]
	fn push_unique_entry_deduplicates_case_insensitively_and_caps_limit() {
		let mut entries = Vec::new();
		let mut seen = HashSet::new();

		assert!(!push_unique_entry(
			&mut entries,
			&mut seen,
			DictEntry::plain("apple", "A fruit.", None::<&str>),
			2,
		));
		assert!(!push_unique_entry(
			&mut entries,
			&mut seen,
			DictEntry::plain("Apple", "Duplicate casing.", None::<&str>),
			2,
		));
		assert!(push_unique_entry(
			&mut entries,
			&mut seen,
			DictEntry::plain("apply", "To put to use.", None::<&str>),
			2,
		));

		let words: Vec<&str> = entries.iter().map(|e| e.headword.as_str()).collect();
		assert_eq!(words, vec!["apple", "apply"]);
	}

	#[test]
	fn queries_live_macos_system_dictionary() {
		let provider = MacSystemDictionary;
		let results = provider
			.lookup(&LookupRequest::new("apple"))
			.expect("system dictionary call should not error");
		if let Some(entry) = results.first() {
			assert_eq!(entry.headword.to_lowercase(), "apple");
			assert!(!entry.is_empty());
			assert!(entry.summary().is_some());

			// Verify multi-candidate uniqueness when dictionaries are accessible
			// (for example outside restricted sandboxes).
			let unique_heads: HashSet<String> = results
				.iter()
				.map(|e| normalize_headword_key(&e.headword))
				.collect();
			assert_eq!(unique_heads.len(), results.len());
		}
	}

	#[test]
	fn queries_live_macos_prefix_and_spelling_suggestions() {
		let provider = MacSystemDictionary;
		// When running inside a restricted sandbox where system dictionary assets
		// are inaccessible, `lookup("apple")` returns empty; skip live assertions there.
		if provider
			.lookup(&LookupRequest::with_limit("apple", 1))
			.expect("lookup should succeed")
			.is_empty()
		{
			return;
		}

		// Partial English prefix should return multiple unique entries including `apple`.
		let partial = provider
			.lookup(&LookupRequest::with_limit("appl", 10))
			.expect("partial lookup should succeed");
		assert!(
			partial.len() > 1,
			"expected multiple candidates for prefix 'appl', got {}",
			partial.len()
		);
		assert!(
			partial
				.iter()
				.any(|e| e.headword.eq_ignore_ascii_case("apple")),
			"expected 'apple' among 'appl' matches: {:?}",
			partial.iter().map(|e| &e.headword).collect::<Vec<_>>()
		);

		// Typo with no exact match should surface spelling suggestions (`receive`).
		let typo = provider
			.lookup(&LookupRequest::with_limit("recieve", 5))
			.expect("typo lookup should succeed");
		assert!(
			typo
				.iter()
				.any(|e| e.headword.eq_ignore_ascii_case("receive")),
			"expected 'receive' among 'recieve' guesses: {:?}",
			typo.iter().map(|e| &e.headword).collect::<Vec<_>>()
		);

		// Chinese prefix should return multiple Chinese entries when a Chinese
		// dictionary is enabled.
		let zh_exact = provider
			.lookup(&LookupRequest::with_limit("苹果", 1))
			.expect("zh lookup should succeed");
		if !zh_exact.is_empty() {
			let zh_prefix = provider
				.lookup(&LookupRequest::with_limit("苹", 10))
				.expect("zh prefix lookup should succeed");
			assert!(
				zh_prefix.iter().any(|e| e.headword == "苹果"),
				"expected '苹果' among '苹' matches: {:?}",
				zh_prefix.iter().map(|e| &e.headword).collect::<Vec<_>>()
			);
		}
	}
}
