//! Bilingual macOS `.app` bundle scanner.
//!
//! Reads `Contents/Info.plist`, modern `Contents/Resources/InfoPlist.loctable`
//! tables (used by macOS system apps such as Finder and Calculator), and legacy
//! `.lproj/InfoPlist.strings` files (binary/XML plists or UTF-16/UTF-8 strings).
//! The primary `title` follows the system's preferred languages (`CFLocale`),
//! the `subtitle` carries the English name only when it differs from `title`,
//! and all distinct English/Chinese names remain searchable as aliases.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;

use ashley_core::{IndexRecord, ItemKind, ItemPayload};
use objc2_core_foundation::{CFLocale, CFRetained, CFString, CFType};
use plist::Value;

/// Preferred locales inspected for bilingual application and settings names.
pub(crate) const LOCALES: &[&str] = &[
	"en", "en_US", "Base", "zh_CN", "zh-Hans", "zh_TW", "zh-Hant", "zh_HK",
];

/// English locale keys ordered by priority when resolving an app's English display name.
const ENGLISH_LOCALES: &[&str] = &[
	"en", "en_US", "en-US", "English", "en_GB", "en-GB", "en_AU", "en-AU", "Base",
];

/// Chinese locale keys collected so bilingual search aliases stay complete across variants.
const CHINESE_LOCALES: &[&str] = &[
	"zh-Hans",
	"zh_CN",
	"zh-CN",
	"zh-Hans-CN",
	"zh_Hans",
	"zh",
	"Chinese",
	"zh-Hant",
	"zh_TW",
	"zh-TW",
	"zh-Hant-TW",
	"zh_HK",
	"zh-HK",
	"zh-Hant-HK",
	"zh_Hant",
];

#[derive(Debug, Clone, Default)]
struct LocalizedEntry {
	display_name: Option<String>,
	bundle_name: Option<String>,
}

impl LocalizedEntry {
	fn preferred_name(&self) -> Option<&str> {
		self.display_name.as_deref().or(self.bundle_name.as_deref())
	}

	fn merge_missing(&mut self, display_name: Option<String>, bundle_name: Option<String>) {
		if self.display_name.is_none() {
			self.display_name = display_name;
		}
		if self.bundle_name.is_none() {
			self.bundle_name = bundle_name;
		}
	}
}

/// Standard macOS application directories scanned by [`discover_apps`].
pub fn default_app_roots() -> Vec<PathBuf> {
	let mut roots = vec![
		PathBuf::from("/Applications"),
		PathBuf::from("/System/Applications"),
		PathBuf::from("/System/Applications/Utilities"),
	];
	if let Ok(home) = std::env::var("HOME") {
		let user_apps = PathBuf::from(home).join("Applications");
		if user_apps.is_dir() {
			roots.push(user_apps);
		}
	}
	roots
}

/// Discovers installed macOS `.app` bundles from [`default_app_roots`] plus
/// core system apps (such as Finder).
pub fn discover_apps() -> Vec<IndexRecord> {
	let preferred_languages = system_preferred_languages();
	let mut records = discover_apps_in_for_languages(&default_app_roots(), &preferred_languages);

	let finder = Path::new("/System/Library/CoreServices/Finder.app");
	if finder.is_dir()
		&& let Some(record) = inspect_app_bundle_for_languages(finder, &preferred_languages)
		&& !records.iter().any(|existing| existing.id == record.id)
	{
		records.push(record);
	}

	records.sort_by(|a, b| a.title.cmp(&b.title).then_with(|| a.id.cmp(&b.id)));
	records
}

/// Discovers `.app` bundles under the given root directories (up to depth 2).
pub fn discover_apps_in(roots: &[PathBuf]) -> Vec<IndexRecord> {
	let preferred_languages = system_preferred_languages();
	discover_apps_in_for_languages(roots, &preferred_languages)
}

fn discover_apps_in_for_languages(
	roots: &[PathBuf],
	preferred_languages: &[String],
) -> Vec<IndexRecord> {
	let mut records = Vec::new();
	let mut seen_ids: HashSet<String> = HashSet::new();
	let mut seen_paths: HashSet<PathBuf> = HashSet::new();

	for root in roots {
		scan_dir(
			root,
			0,
			preferred_languages,
			&mut records,
			&mut seen_ids,
			&mut seen_paths,
		);
	}

	records
}

fn scan_dir(
	dir: &Path,
	depth: usize,
	preferred_languages: &[String],
	out: &mut Vec<IndexRecord>,
	seen_ids: &mut HashSet<String>,
	seen_paths: &mut HashSet<PathBuf>,
) {
	if depth > 2 {
		return;
	}
	let Ok(entries) = fs::read_dir(dir) else {
		return;
	};

	for entry in entries.flatten() {
		let path = entry.path();
		let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
			continue;
		};
		// Skip hidden dot-prefixed entries such as `.Karabiner-VirtualHIDDevice-Manager.app`.
		if name.starts_with('.') {
			continue;
		}
		if !path.is_dir() {
			continue;
		}

		if name.ends_with(".app") {
			let canonical = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
			if !seen_paths.insert(canonical) {
				continue;
			}
			if let Some(record) = inspect_app_bundle_for_languages(&path, preferred_languages)
				&& seen_ids.insert(record.id.clone())
			{
				out.push(record);
			}
		} else if depth < 2 {
			// Recurse into vendor subfolders (for example `/Applications/Adobe Photoshop 2024`).
			scan_dir(
				&path,
				depth + 1,
				preferred_languages,
				out,
				seen_ids,
				seen_paths,
			);
		}
	}
}

/// Inspects a single `.app` bundle directory and produces a bilingual [`IndexRecord`].
///
/// Returns `None` for pure background helpers (`LSBackgroundOnly = true`) or
/// directories lacking a valid `Contents/Info.plist`.
pub fn inspect_app_bundle(bundle_path: &Path) -> Option<IndexRecord> {
	let preferred_languages = system_preferred_languages();
	inspect_app_bundle_for_languages(bundle_path, &preferred_languages)
}

fn inspect_app_bundle_for_languages(
	bundle_path: &Path,
	preferred_languages: &[String],
) -> Option<IndexRecord> {
	let contents_dir = bundle_path.join("Contents");
	let info_plist_path = contents_dir.join("Info.plist");
	let info = Value::from_file(&info_plist_path).ok()?;
	let dict = info.as_dictionary()?;

	if is_truthy_plist_flag(dict.get("LSBackgroundOnly")) {
		return None;
	}

	let stem = bundle_path
		.file_stem()
		.and_then(|s| s.to_str())
		.map(str::trim)
		.filter(|s| !s.is_empty())
		.map(str::to_owned)?;

	let bundle_id = dict
		.get("CFBundleIdentifier")
		.and_then(Value::as_string)
		.map(str::trim)
		.filter(|s| !s.is_empty())
		.map(str::to_owned);

	let info_display_name = plist_string(dict, "CFBundleDisplayName");
	let info_name = plist_string(dict, "CFBundleName");
	let dev_region = plist_string(dict, "CFBundleDevelopmentRegion");
	let info_default = info_display_name
		.as_deref()
		.or(info_name.as_deref())
		.unwrap_or(&stem);

	let resources_dir = contents_dir.join("Resources");
	let query_locales = build_query_locales(preferred_languages);
	let localized_entries = collect_localized_entries(&resources_dir, &query_locales);

	// Resolve the English display name from explicit English localizations first,
	// falling back to `Info.plist` metadata and the `.app` stem.
	let english_name = resolve_english_name(&localized_entries)
		.map(str::to_owned)
		.unwrap_or_else(|| info_default.to_owned());

	// Primary display title follows the system's preferred languages, respecting
	// `CFBundleDevelopmentRegion` when a bundle omits its base language from `loctable`.
	let title = resolve_preferred_title(
		preferred_languages,
		dev_region.as_deref(),
		info_default,
		&localized_entries,
	)
	.unwrap_or_else(|| english_name.clone());

	let subtitle = (!english_name.eq_ignore_ascii_case(&title)).then_some(english_name.clone());

	let mut aliases: Vec<String> = Vec::new();
	let mut push_alias = |candidate: &str| {
		let trimmed = candidate.trim();
		if trimmed.is_empty() {
			return;
		}
		if trimmed.eq_ignore_ascii_case(&title) {
			return;
		}
		if !aliases.iter().any(|a| a.eq_ignore_ascii_case(trimmed)) {
			aliases.push(trimmed.to_owned());
		}
	};

	push_alias(&english_name);
	if let Some(name) = &info_display_name {
		push_alias(name);
	}
	if let Some(name) = &info_name {
		push_alias(name);
	}
	push_alias(&stem);
	for locale in &query_locales {
		if let Some(entry) = localized_entries.get(&normalize_locale_key(locale)) {
			if let Some(name) = &entry.display_name {
				push_alias(name);
			}
			if let Some(name) = &entry.bundle_name {
				push_alias(name);
			}
		}
	}

	let path_string = bundle_path.to_string_lossy().into_owned();
	let id = match &bundle_id {
		Some(bid) => format!("app:{bid}"),
		None => format!("app:{path_string}"),
	};

	Some(IndexRecord {
		id,
		kind: ItemKind::App,
		title,
		subtitle,
		aliases,
		icon_key: format!("app:{path_string}"),
		payload: ItemPayload::App {
			bundle_id,
			path: path_string,
		},
	})
}

/// Reads the user's ordered system preferred languages via `CFLocaleCopyPreferredLanguages`.
fn system_preferred_languages() -> Vec<String> {
	let Some(langs) = CFLocale::preferred_languages() else {
		return Vec::new();
	};
	let count = langs.count();
	let mut out = Vec::with_capacity(usize::try_from(count).unwrap_or(0));
	for idx in 0..count {
		// SAFETY: `idx` is bounded by `0..langs.count()` and the array holds `CFString` values.
		let raw = unsafe { langs.value_at_index(idx) };
		let Some(ptr) = NonNull::new(raw.cast::<CFType>().cast_mut()) else {
			continue;
		};
		let retained = unsafe { CFRetained::retain(ptr) };
		if let Ok(cf_str) = retained.downcast::<CFString>() {
			let lang = cf_str.to_string();
			if !lang.is_empty() {
				out.push(lang);
			}
		}
	}
	out
}

fn resolve_preferred_title(
	preferred_languages: &[String],
	dev_region: Option<&str>,
	info_default: &str,
	localized_entries: &HashMap<String, LocalizedEntry>,
) -> Option<String> {
	let dev_region_norm = normalize_dev_region(dev_region);

	for lang in preferred_languages {
		for candidate in locale_candidates_for_language(lang) {
			if let Some(name) = localized_entries
				.get(&normalize_locale_key(&candidate))
				.and_then(LocalizedEntry::preferred_name)
			{
				return Some(name.to_owned());
			}
		}

		// Many Apple bundles omit their `CFBundleDevelopmentRegion` (usually `en`) from
		// `InfoPlist.loctable` because `Info.plist` already holds the base-language name.
		if language_matches_dev_region(lang, &dev_region_norm) {
			return Some(info_default.to_owned());
		}
	}

	None
}

fn resolve_english_name(localized_entries: &HashMap<String, LocalizedEntry>) -> Option<&str> {
	for &locale in ENGLISH_LOCALES {
		if let Some(name) = localized_entries
			.get(&normalize_locale_key(locale))
			.and_then(LocalizedEntry::preferred_name)
		{
			return Some(name);
		}
	}
	None
}

fn build_query_locales(preferred_languages: &[String]) -> Vec<String> {
	let mut locales = Vec::new();
	let mut seen = HashSet::new();
	let mut push = |loc: String| {
		if seen.insert(loc.clone()) {
			locales.push(loc);
		}
	};

	for lang in preferred_languages {
		for candidate in locale_candidates_for_language(lang) {
			push(candidate);
		}
	}
	for &loc in ENGLISH_LOCALES {
		push(loc.to_owned());
	}
	for &loc in CHINESE_LOCALES {
		push(loc.to_owned());
	}

	locales
}

/// Normalizes a locale identifier to lowercase with `-` separators for map lookups.
fn normalize_locale_key(locale: &str) -> String {
	locale.trim().replace('_', "-").to_ascii_lowercase()
}

/// Expands a BCP-47 language tag (such as `zh-Hans-US` or `en-US`) into ordered
/// macOS bundle locale candidates from most specific to most general.
fn locale_candidates_for_language(lang: &str) -> Vec<String> {
	let trimmed = lang.trim();
	if trimmed.is_empty() {
		return Vec::new();
	}

	let mut out = Vec::new();
	let mut push = |candidate: String| {
		if !candidate.is_empty() && !out.iter().any(|existing| existing == &candidate) {
			out.push(candidate);
		}
	};

	let dash_form = trimmed.replace('_', "-");
	let under_form = trimmed.replace('-', "_");
	push(dash_form.clone());
	push(under_form);

	let parts: Vec<&str> = dash_form.split('-').filter(|s| !s.is_empty()).collect();
	let Some(primary_raw) = parts.first() else {
		return out;
	};
	let primary = primary_raw.to_ascii_lowercase();

	let mut script: Option<String> = None;
	let mut region: Option<String> = None;
	for &part in parts.iter().skip(1) {
		if script.is_none() && part.len() == 4 && part.chars().all(|c| c.is_ascii_alphabetic()) {
			script = Some(part.to_ascii_lowercase());
		} else if region.is_none()
			&& ((part.len() == 2 && part.chars().all(|c| c.is_ascii_alphabetic()))
				|| (part.len() == 3 && part.chars().all(|c| c.is_ascii_digit())))
		{
			region = Some(part.to_ascii_uppercase());
		}
	}

	match primary.as_str() {
		"zh" | "chinese" => {
			let is_hant = matches!(script.as_deref(), Some("hant"))
				|| (script.is_none() && matches!(region.as_deref(), Some("TW" | "HK" | "MO")));
			let is_hans = matches!(script.as_deref(), Some("hans"))
				|| (script.is_none() && matches!(region.as_deref(), Some("CN" | "SG")));

			if is_hant {
				if matches!(region.as_deref(), Some("HK" | "MO")) {
					for loc in [
						"zh-Hant-HK",
						"zh_HK",
						"zh-HK",
						"zh-Hant",
						"zh_Hant",
						"zh_TW",
						"zh-TW",
						"zh-Hant-TW",
					] {
						push(loc.to_owned());
					}
				} else {
					for loc in [
						"zh-Hant-TW",
						"zh_TW",
						"zh-TW",
						"zh-Hant",
						"zh_Hant",
						"zh_HK",
						"zh-HK",
						"zh-Hant-HK",
					] {
						push(loc.to_owned());
					}
				}
			} else if is_hans {
				for loc in [
					"zh-Hans-CN",
					"zh_Hans_CN",
					"zh-Hans",
					"zh_Hans",
					"zh_CN",
					"zh-CN",
					"zh",
					"Chinese",
				] {
					push(loc.to_owned());
				}
			} else {
				for loc in ["zh", "zh-Hans", "zh_CN", "zh-CN", "zh-Hant", "zh_TW"] {
					push(loc.to_owned());
				}
			}
		}
		"en" | "english" => {
			if let Some(reg) = &region {
				push(format!("en-{reg}"));
				push(format!("en_{reg}"));
			}
			for loc in ["en", "en_US", "en-US", "English", "Base"] {
				push(loc.to_owned());
			}
		}
		_ => {
			if let Some(scr) = &script {
				let mut title_scr = scr.clone();
				if let Some(first) = title_scr.get_mut(0..1) {
					first.make_ascii_uppercase();
				}
				if let Some(reg) = &region {
					push(format!("{primary}-{title_scr}-{reg}"));
					push(format!("{primary}_{title_scr}_{reg}"));
				}
				push(format!("{primary}-{title_scr}"));
				push(format!("{primary}_{title_scr}"));
			}
			if let Some(reg) = &region {
				push(format!("{primary}-{reg}"));
				push(format!("{primary}_{reg}"));
			}
			push(primary);
		}
	}

	out
}

fn normalize_dev_region(dev_region: Option<&str>) -> String {
	match dev_region.map(str::trim).filter(|s| !s.is_empty()) {
		Some(region) => normalize_locale_key(region),
		// macOS defaults omitted `CFBundleDevelopmentRegion` to English.
		None => "en".to_owned(),
	}
}

fn language_matches_dev_region(lang: &str, dev_region_norm: &str) -> bool {
	if dev_region_norm == "english" {
		return locale_candidates_for_language(lang)
			.iter()
			.any(|c| matches!(normalize_locale_key(c).as_str(), "en" | "english"));
	}
	if dev_region_norm == "chinese" {
		return locale_candidates_for_language(lang)
			.iter()
			.any(|c| matches!(normalize_locale_key(c).as_str(), "zh" | "zh-hans" | "zh-cn"));
	}
	locale_candidates_for_language(lang)
		.iter()
		.any(|c| normalize_locale_key(c) == dev_region_norm)
}

fn collect_localized_entries(
	resources_dir: &Path,
	query_locales: &[String],
) -> HashMap<String, LocalizedEntry> {
	let mut out: HashMap<String, LocalizedEntry> = HashMap::new();
	let wanted_keys: HashSet<String> = query_locales
		.iter()
		.map(|loc| normalize_locale_key(loc))
		.collect();

	// 1. Modern macOS `InfoPlist.loctable` (binary plist keyed by locale).
	let loctable_path = resources_dir.join("InfoPlist.loctable");
	if loctable_path.is_file()
		&& let Ok(Value::Dictionary(root)) = Value::from_file(&loctable_path)
	{
		for (locale, value) in &root {
			if locale == "LocProvenance" {
				continue;
			}
			let key = normalize_locale_key(locale);
			if !wanted_keys.contains(&key) {
				continue;
			}
			if let Value::Dictionary(entry) = value {
				let display_name = plist_string(entry, "CFBundleDisplayName");
				let bundle_name = plist_string(entry, "CFBundleName");
				if display_name.is_some() || bundle_name.is_some() {
					out
						.entry(key)
						.or_default()
						.merge_missing(display_name, bundle_name);
				}
			}
		}
	}

	// 2. Classic `<locale>.lproj/InfoPlist.strings` (binary/XML plist or `.strings` text).
	for locale in query_locales {
		let key = normalize_locale_key(locale);
		if let Some(existing) = out.get(&key)
			&& existing.display_name.is_some()
			&& existing.bundle_name.is_some()
		{
			continue;
		}
		let strings_path = resources_dir
			.join(format!("{locale}.lproj"))
			.join("InfoPlist.strings");
		if !strings_path.is_file() {
			continue;
		}

		let (display_name, bundle_name) =
			if let Ok(Value::Dictionary(entry)) = Value::from_file(&strings_path) {
				(
					plist_string(&entry, "CFBundleDisplayName"),
					plist_string(&entry, "CFBundleName"),
				)
			} else if let Ok(bytes) = fs::read(&strings_path) {
				let text = decode_strings_bytes(&bytes);
				let mut display_name = None;
				let mut bundle_name = None;
				for (k, value) in parse_strings_text(&text) {
					let trimmed = value.trim();
					if trimmed.is_empty() {
						continue;
					}
					if k == "CFBundleDisplayName" && display_name.is_none() {
						display_name = Some(trimmed.to_owned());
					} else if k == "CFBundleName" && bundle_name.is_none() {
						bundle_name = Some(trimmed.to_owned());
					}
				}
				(display_name, bundle_name)
			} else {
				(None, None)
			};

		if display_name.is_some() || bundle_name.is_some() {
			out
				.entry(key)
				.or_default()
				.merge_missing(display_name, bundle_name);
		}
	}

	out
}

pub(crate) fn plist_string(dict: &plist::Dictionary, key: &str) -> Option<String> {
	dict
		.get(key)
		.and_then(Value::as_string)
		.map(str::trim)
		.filter(|s| !s.is_empty())
		.map(str::to_owned)
}

pub(crate) fn is_truthy_plist_flag(value: Option<&Value>) -> bool {
	match value {
		Some(Value::Boolean(b)) => *b,
		Some(Value::String(s)) => matches!(s.trim(), "1" | "true" | "TRUE" | "YES"),
		Some(Value::Integer(i)) => i.as_signed().is_some_and(|n| n != 0),
		_ => false,
	}
}

/// Decodes UTF-16LE, UTF-16BE, or UTF-8 `.strings` file bytes into a Rust `String`.
pub(crate) fn decode_strings_bytes(bytes: &[u8]) -> String {
	if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
		let units: Vec<u16> = bytes[2..]
			.as_chunks::<2>()
			.0
			.iter()
			.map(|&c| u16::from_le_bytes(c))
			.collect();
		return String::from_utf16_lossy(&units);
	}
	if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
		let units: Vec<u16> = bytes[2..]
			.as_chunks::<2>()
			.0
			.iter()
			.map(|&c| u16::from_be_bytes(c))
			.collect();
		return String::from_utf16_lossy(&units);
	}
	if let Some(stripped) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
		return String::from_utf8_lossy(stripped).into_owned();
	}
	String::from_utf8_lossy(bytes).into_owned()
}

/// Parses classic Apple `.strings` `"key" = "value";` entries while skipping comments.
pub(crate) fn parse_strings_text(text: &str) -> Vec<(String, String)> {
	let mut pairs = Vec::new();
	let chars: Vec<char> = text.chars().collect();
	let mut i = 0usize;

	while i < chars.len() {
		skip_ws_and_comments(&chars, &mut i);
		if i >= chars.len() {
			break;
		}
		let Some(key) = parse_token_or_quoted(&chars, &mut i) else {
			i += 1;
			continue;
		};
		skip_ws_and_comments(&chars, &mut i);
		if i >= chars.len() || chars[i] != '=' {
			continue;
		}
		i += 1;
		skip_ws_and_comments(&chars, &mut i);
		let Some(value) = parse_token_or_quoted(&chars, &mut i) else {
			continue;
		};
		skip_ws_and_comments(&chars, &mut i);
		if i < chars.len() && chars[i] == ';' {
			i += 1;
		}
		pairs.push((key, value));
	}

	pairs
}

fn skip_ws_and_comments(chars: &[char], i: &mut usize) {
	while *i < chars.len() {
		if chars[*i].is_whitespace() {
			*i += 1;
		} else if *i + 1 < chars.len() && chars[*i] == '/' && chars[*i + 1] == '/' {
			*i += 2;
			while *i < chars.len() && chars[*i] != '\n' {
				*i += 1;
			}
		} else if *i + 1 < chars.len() && chars[*i] == '/' && chars[*i + 1] == '*' {
			*i += 2;
			while *i + 1 < chars.len() && !(chars[*i] == '*' && chars[*i + 1] == '/') {
				*i += 1;
			}
			*i = (*i + 2).min(chars.len());
		} else {
			break;
		}
	}
}

fn parse_token_or_quoted(chars: &[char], i: &mut usize) -> Option<String> {
	if *i >= chars.len() {
		return None;
	}
	if chars[*i] == '"' {
		*i += 1;
		let mut out = String::new();
		while *i < chars.len() {
			let ch = chars[*i];
			*i += 1;
			if ch == '"' {
				return Some(out);
			}
			if ch == '\\' && *i < chars.len() {
				let esc = chars[*i];
				*i += 1;
				match esc {
					'n' => out.push('\n'),
					't' => out.push('\t'),
					'r' => out.push('\r'),
					'"' => out.push('"'),
					'\\' => out.push('\\'),
					other => out.push(other),
				}
			} else {
				out.push(ch);
			}
		}
		Some(out)
	} else {
		let start = *i;
		while *i < chars.len() && !chars[*i].is_whitespace() && chars[*i] != '=' && chars[*i] != ';' {
			*i += 1;
		}
		if *i > start {
			Some(chars[start..*i].iter().collect())
		} else {
			None
		}
	}
}

#[cfg(test)]
mod tests {
	use std::time::{SystemTime, UNIX_EPOCH};

	use super::*;

	fn make_temp_bundle(
		name: &str,
		info_plist_xml: &str,
		lprojs: &[(&str, &str)],
	) -> (PathBuf, PathBuf) {
		let nonce = SystemTime::now()
			.duration_since(UNIX_EPOCH)
			.expect("system clock after epoch")
			.as_nanos();
		let root = std::env::temp_dir().join(format!(
			"ashley_app_test_{}_{}_{}",
			std::process::id(),
			nonce,
			name
		));
		let bundle = root.join(format!("{name}.app"));
		let contents = bundle.join("Contents");
		let resources = contents.join("Resources");
		fs::create_dir_all(&resources).expect("create temp bundle resources");
		fs::write(contents.join("Info.plist"), info_plist_xml).expect("write Info.plist");
		for (locale, strings) in lprojs {
			let lproj = resources.join(format!("{locale}.lproj"));
			fs::create_dir_all(&lproj).expect("create lproj");
			fs::write(lproj.join("InfoPlist.strings"), strings).expect("write InfoPlist.strings");
		}
		(root, bundle)
	}

	#[test]
	fn parses_utf16_and_utf8_strings_files() {
		let sample = r#"
			/* App display name */
			"CFBundleDisplayName" = "微信";
			// Short name
			CFBundleName = "WeChat";
		"#;
		let pairs = parse_strings_text(sample);
		assert_eq!(
			pairs,
			vec![
				("CFBundleDisplayName".into(), "微信".into()),
				("CFBundleName".into(), "WeChat".into()),
			]
		);

		// Verify UTF-16LE decoding with BOM.
		let mut utf16 = vec![0xFF, 0xFE];
		for unit in "\"CFBundleDisplayName\" = \"访达\";".encode_utf16() {
			utf16.extend_from_slice(&unit.to_le_bytes());
		}
		let decoded = decode_strings_bytes(&utf16);
		let decoded_pairs = parse_strings_text(&decoded);
		assert_eq!(
			decoded_pairs,
			vec![("CFBundleDisplayName".into(), "访达".into())]
		);
	}

	#[test]
	fn inspects_real_system_bundles_with_localized_titles_and_english_subtitles() {
		let zh_hans = vec!["zh-Hans-US".to_owned(), "en-US".to_owned()];
		let zh_hant = vec!["zh-Hant-TW".to_owned(), "en-US".to_owned()];
		let en_first = vec!["en-US".to_owned(), "zh-Hans-US".to_owned()];

		let calc = Path::new("/System/Applications/Calculator.app");
		if calc.is_dir() {
			let zh_record =
				inspect_app_bundle_for_languages(calc, &zh_hans).expect("Calculator.app should parse");
			assert_eq!(zh_record.title, "计算器");
			assert_eq!(zh_record.subtitle.as_deref(), Some("Calculator"));
			assert!(
				zh_record.aliases.iter().any(|a| a == "Calculator"),
				"expected English alias Calculator in {:?}",
				zh_record.aliases
			);

			let tw_record =
				inspect_app_bundle_for_languages(calc, &zh_hant).expect("Calculator.app should parse");
			assert_eq!(tw_record.title, "計算機");
			assert_eq!(tw_record.subtitle.as_deref(), Some("Calculator"));

			// When English is preferred first, Calculator omits `en` from its loctable
			// and must resolve via `CFBundleDevelopmentRegion` rather than falling through to zh.
			let en_record =
				inspect_app_bundle_for_languages(calc, &en_first).expect("Calculator.app should parse");
			assert_eq!(en_record.title, "Calculator");
			assert_eq!(en_record.subtitle, None);
			assert!(
				en_record.aliases.iter().any(|a| a == "计算器"),
				"expected Chinese alias 计算器 in {:?}",
				en_record.aliases
			);
		}

		let finder = Path::new("/System/Library/CoreServices/Finder.app");
		if finder.is_dir() {
			let zh_record =
				inspect_app_bundle_for_languages(finder, &zh_hans).expect("Finder.app should parse");
			assert_eq!(zh_record.title, "访达");
			assert_eq!(zh_record.subtitle.as_deref(), Some("Finder"));
			assert!(
				zh_record.aliases.iter().any(|a| a == "Finder"),
				"expected English alias Finder in {:?}",
				zh_record.aliases
			);

			let en_record =
				inspect_app_bundle_for_languages(finder, &en_first).expect("Finder.app should parse");
			assert_eq!(en_record.title, "Finder");
			assert_eq!(en_record.subtitle, None);
			assert!(
				en_record.aliases.iter().any(|a| a == "访达"),
				"expected Chinese alias 访达 in {:?}",
				en_record.aliases
			);
		}
	}

	#[test]
	fn omits_subtitle_when_localized_name_matches_english_name() {
		let info = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
	<key>CFBundleIdentifier</key><string>com.example.ghostty</string>
	<key>CFBundleDisplayName</key><string>Ghostty</string>
	<key>CFBundleName</key><string>Ghostty</string>
	<key>CFBundleDevelopmentRegion</key><string>en</string>
</dict></plist>"#;
		let (root, bundle) = make_temp_bundle("Ghostty", info, &[]);
		let zh_hans = vec!["zh-Hans-US".to_owned(), "en-US".to_owned()];

		let record = inspect_app_bundle_for_languages(&bundle, &zh_hans).expect("Ghostty should parse");
		assert_eq!(record.title, "Ghostty");
		assert_eq!(record.subtitle, None);

		let _ = fs::remove_dir_all(root);
	}

	#[test]
	fn prefers_explicit_english_localization_for_subtitle_when_info_plist_is_chinese() {
		let info = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
	<key>CFBundleIdentifier</key><string>com.example.wuthering</string>
	<key>CFBundleName</key><string>鸣潮</string>
	<key>CFBundleDevelopmentRegion</key><string>English</string>
</dict></plist>"#;
		let (root, bundle) = make_temp_bundle(
			"鸣潮",
			info,
			&[
				("en", "\"CFBundleDisplayName\" = \"Wuthering Waves\";"),
				("zh-Hans", "\"CFBundleDisplayName\" = \"鸣潮\";"),
				("zh-Hant", "\"CFBundleDisplayName\" = \"鳴潮\";"),
			],
		);

		let zh_hans = vec!["zh-Hans-US".to_owned(), "en-US".to_owned()];
		let zh_record =
			inspect_app_bundle_for_languages(&bundle, &zh_hans).expect("bundle should parse");
		assert_eq!(zh_record.title, "鸣潮");
		assert_eq!(zh_record.subtitle.as_deref(), Some("Wuthering Waves"));
		assert!(zh_record.aliases.iter().any(|a| a == "Wuthering Waves"));
		assert!(zh_record.aliases.iter().any(|a| a == "鳴潮"));

		let en_first = vec!["en-US".to_owned(), "zh-Hans-US".to_owned()];
		let en_record =
			inspect_app_bundle_for_languages(&bundle, &en_first).expect("bundle should parse");
		assert_eq!(en_record.title, "Wuthering Waves");
		assert_eq!(en_record.subtitle, None);
		assert!(en_record.aliases.iter().any(|a| a == "鸣潮"));

		let _ = fs::remove_dir_all(root);
	}
}
