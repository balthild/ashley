//! Bilingual macOS `.app` bundle scanner.
//!
//! Reads `Contents/Info.plist`, modern `Contents/Resources/InfoPlist.loctable`
//! tables (used by macOS system apps such as Finder and Calculator), and legacy
//! `.lproj/InfoPlist.strings` files (binary/XML plists or UTF-16/UTF-8 strings)
//! so both English and localised Chinese names live as aliases on one record.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use ashley_core::{IndexRecord, ItemKind, ItemPayload};
use plist::Value;

/// Preferred locales inspected for bilingual application and settings names.
pub(crate) const LOCALES: &[&str] = &[
	"en", "en_US", "Base", "zh_CN", "zh-Hans", "zh_TW", "zh-Hant", "zh_HK",
];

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
	let mut records = discover_apps_in(&default_app_roots());

	let finder = Path::new("/System/Library/CoreServices/Finder.app");
	if finder.is_dir()
		&& let Some(record) = inspect_app_bundle(finder)
		&& !records.iter().any(|existing| existing.id == record.id)
	{
		records.push(record);
	}

	records.sort_by(|a, b| a.title.cmp(&b.title).then_with(|| a.id.cmp(&b.id)));
	records
}

/// Discovers `.app` bundles under the given root directories (up to depth 2).
pub fn discover_apps_in(roots: &[PathBuf]) -> Vec<IndexRecord> {
	let mut records = Vec::new();
	let mut seen_ids: HashSet<String> = HashSet::new();
	let mut seen_paths: HashSet<PathBuf> = HashSet::new();

	for root in roots {
		scan_dir(root, 0, &mut records, &mut seen_ids, &mut seen_paths);
	}

	records
}

fn scan_dir(
	dir: &Path,
	depth: usize,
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
			if let Some(record) = inspect_app_bundle(&path)
				&& seen_ids.insert(record.id.clone())
			{
				out.push(record);
			}
		} else if depth < 2 {
			// Recurse into vendor subfolders (for example `/Applications/Adobe Photoshop 2024`).
			scan_dir(&path, depth + 1, out, seen_ids, seen_paths);
		}
	}
}

/// Inspects a single `.app` bundle directory and produces a bilingual [`IndexRecord`].
///
/// Returns `None` for pure background helpers (`LSBackgroundOnly = true`) or
/// directories lacking a valid `Contents/Info.plist`.
pub fn inspect_app_bundle(bundle_path: &Path) -> Option<IndexRecord> {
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

	let resources_dir = contents_dir.join("Resources");
	let mut localized_names = collect_localized_names(&resources_dir);

	// Primary display title prefers CFBundleDisplayName, then English localized
	// display name, then CFBundleName, then the `.app` bundle stem.
	let english_name = localized_names
		.iter()
		.find(|(locale, _)| matches!(locale.as_str(), "en" | "en_US" | "Base"))
		.map(|(_, name)| name.clone());

	let title = info_display_name
		.clone()
		.or(english_name)
		.or_else(|| info_name.clone())
		.unwrap_or_else(|| stem.clone());

	let mut aliases: Vec<String> = Vec::new();
	let mut push_alias = |candidate: String| {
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

	if let Some(name) = info_display_name {
		push_alias(name);
	}
	if let Some(name) = info_name {
		push_alias(name);
	}
	push_alias(stem);
	for (_, name) in localized_names.drain(..) {
		push_alias(name);
	}

	let path_string = bundle_path.to_string_lossy().into_owned();
	let id = match &bundle_id {
		Some(bid) => format!("app:{bid}"),
		None => format!("app:{path_string}"),
	};
	let subtitle = shorten_home_path(&path_string);

	Some(IndexRecord {
		id,
		kind: ItemKind::App,
		title,
		subtitle: Some(subtitle),
		aliases,
		icon_key: format!("app:{path_string}"),
		payload: ItemPayload::App {
			bundle_id,
			path: path_string,
		},
	})
}

fn collect_localized_names(resources_dir: &Path) -> Vec<(String, String)> {
	let mut out = Vec::new();

	// 1. Modern macOS `InfoPlist.loctable` (binary plist keyed by locale).
	let loctable_path = resources_dir.join("InfoPlist.loctable");
	if loctable_path.is_file()
		&& let Ok(Value::Dictionary(root)) = Value::from_file(&loctable_path)
	{
		for &locale in LOCALES {
			if let Some(Value::Dictionary(entry)) = root.get(locale) {
				if let Some(name) = plist_string(entry, "CFBundleDisplayName") {
					out.push((locale.to_owned(), name));
				}
				if let Some(name) = plist_string(entry, "CFBundleName") {
					out.push((locale.to_owned(), name));
				}
			}
		}
	}

	// 2. Classic `<locale>.lproj/InfoPlist.strings` (binary/XML plist or `.strings` text).
	for &locale in LOCALES {
		let strings_path = resources_dir
			.join(format!("{locale}.lproj"))
			.join("InfoPlist.strings");
		if !strings_path.is_file() {
			continue;
		}
		if let Ok(Value::Dictionary(entry)) = Value::from_file(&strings_path) {
			if let Some(name) = plist_string(&entry, "CFBundleDisplayName") {
				out.push((locale.to_owned(), name));
			}
			if let Some(name) = plist_string(&entry, "CFBundleName") {
				out.push((locale.to_owned(), name));
			}
		} else if let Ok(bytes) = fs::read(&strings_path) {
			let text = decode_strings_bytes(&bytes);
			for (key, value) in parse_strings_text(&text) {
				if matches!(key.as_str(), "CFBundleDisplayName" | "CFBundleName") {
					let trimmed = value.trim();
					if !trimmed.is_empty() {
						out.push((locale.to_owned(), trimmed.to_owned()));
					}
				}
			}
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

fn shorten_home_path(path: &str) -> String {
	if let Ok(home) = std::env::var("HOME")
		&& !home.is_empty()
		&& let Some(rest) = path.strip_prefix(&home)
	{
		return format!("~{rest}");
	}
	path.to_owned()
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
	use super::*;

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
	fn inspects_real_system_bundles_with_bilingual_aliases() {
		let calc = Path::new("/System/Applications/Calculator.app");
		if calc.is_dir() {
			let record = inspect_app_bundle(calc).expect("Calculator.app should parse");
			assert_eq!(record.title, "Calculator");
			assert!(
				record.aliases.iter().any(|a| a == "计算器"),
				"expected Chinese alias 计算器 in {:?}",
				record.aliases
			);
		}

		let finder = Path::new("/System/Library/CoreServices/Finder.app");
		if finder.is_dir() {
			let record = inspect_app_bundle(finder).expect("Finder.app should parse");
			assert_eq!(record.title, "Finder");
			assert!(
				record.aliases.iter().any(|a| a == "访达"),
				"expected Chinese alias 访达 in {:?}",
				record.aliases
			);
		}
	}
}
