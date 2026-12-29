//! Bilingual macOS `.app` bundle scanner.
//!
//! Reads `Contents/Info.plist`, modern `Contents/Resources/InfoPlist.loctable`
//! tables (used by macOS system apps such as Finder and Calculator), and legacy
//! `.lproj/InfoPlist.strings` files (binary/XML plists or UTF-16/UTF-8 strings).
//! The primary `title` follows the system's preferred languages (`CFLocale`),
//! the `subtitle` carries the English name only when it differs from `title`,
//! and all distinct English/Chinese names remain searchable as aliases.

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::{self, NonNull};

use ashley_core::{AliasLanguages, IndexRecord, ItemKind, ItemPayload, LocalizedAliases};
use objc2_core_foundation::{
	CFBoolean, CFIndex, CFLocale, CFRetained, CFString, CFType, CFURL,
	CFURLBookmarkResolutionOptions, CFURLPathStyle, kCFURLIsAliasFileKey,
};
use plist::Value;

/// Maximum number of chained symlinks or Finder Aliases followed per entry.
const MAX_LINK_HOPS: usize = 8;

/// Maximum directory recursion depth beneath each application root.
pub(crate) const DEFAULT_APP_SCAN_MAX_DEPTH: usize = 2;

/// Standard subdirectories inside a macOS `.app` bundle that can host
/// user-launchable companion apps (for example, Xcode's Instruments and Simulator).
pub(crate) const NESTED_APP_SUBDIRS: &[&str] =
	&["Contents/Applications", "Contents/Developer/Applications"];

/// System CoreServices utility applications directory (omitted from Launchpad).
pub(crate) const CORESERVICES_APPS_DIR: &str = "/System/Library/CoreServices/Applications";

/// Curated bilingual aliases for macOS system apps covering historical renames
/// (such as `System Preferences` and `iTunes`) and common everyday names that
/// do not appear in bundle display-name localizations.
///
/// Keyed by `CFBundleIdentifier` instead of ingesting raw `MDItemKeywords`,
/// because Apple's Spotlight keywords include overly broad terms (such as
/// `games` or `设置`) that would hijack unrelated launcher queries.
const CURATED_APP_ALIASES: &[(&str, LocalizedAliases)] = &[
	(
		"com.apple.systempreferences",
		LocalizedAliases {
			en: &["System Preferences", "Preferences"],
			zh_hans: &["系统偏好设置"],
			zh_hant: &["系統偏好設定"],
		},
	),
	(
		"com.apple.ActivityMonitor",
		LocalizedAliases {
			en: &["Task Manager"],
			zh_hans: &["任务管理器"],
			zh_hant: &["工作管理員"],
		},
	),
	(
		"com.apple.AddressBook",
		LocalizedAliases {
			en: &["Address Book"],
			zh_hans: &["地址簿"],
			zh_hant: &["通訊錄", "地址簿"],
		},
	),
	(
		"com.apple.iCal",
		LocalizedAliases {
			en: &["iCal"],
			zh_hans: &[],
			zh_hant: &[],
		},
	),
	(
		"com.apple.MobileSMS",
		LocalizedAliases {
			en: &["iMessage", "iChat"],
			zh_hans: &["短信"],
			zh_hant: &["簡訊"],
		},
	),
	(
		"com.apple.Music",
		LocalizedAliases {
			en: &["Apple Music", "iTunes"],
			zh_hans: &[],
			zh_hant: &[],
		},
	),
	(
		"com.apple.iBooksX",
		LocalizedAliases {
			en: &["Apple Books", "iBooks"],
			zh_hans: &[],
			zh_hant: &[],
		},
	),
	(
		"com.apple.TV",
		LocalizedAliases {
			en: &["Apple TV"],
			zh_hans: &["电视"],
			zh_hant: &["電視"],
		},
	),
	(
		"com.apple.AppStore",
		LocalizedAliases {
			en: &["Mac App Store", "MAS"],
			zh_hans: &["应用商店"],
			zh_hant: &["應用程式商店"],
		},
	),
	(
		"com.apple.screenshot.launcher",
		LocalizedAliases {
			en: &["Grab"],
			zh_hans: &["截图"],
			zh_hant: &["截圖", "螢幕截圖"],
		},
	),
	(
		"com.apple.Passwords",
		LocalizedAliases {
			en: &["Keychain"],
			zh_hans: &["钥匙串"],
			zh_hant: &["鑰匙圈"],
		},
	),
	(
		"com.apple.finder",
		LocalizedAliases {
			en: &["Explorer", "File Manager"],
			zh_hans: &["文件管理器", "资源管理器"],
			zh_hant: &["檔案管理員", "檔案總管"],
		},
	),
	(
		"com.apple.TextEdit",
		LocalizedAliases {
			en: &["Notepad"],
			zh_hans: &["记事本"],
			zh_hant: &["記事本"],
		},
	),
	(
		"com.apple.DigitalColorMeter",
		LocalizedAliases {
			en: &["Color Picker"],
			zh_hans: &["取色器"],
			zh_hant: &["滴管工具", "取色器"],
		},
	),
	(
		"com.apple.VoiceMemos",
		LocalizedAliases {
			en: &["Recorder"],
			zh_hans: &["录音", "录音机"],
			zh_hant: &["錄音", "錄音機"],
		},
	),
	(
		"com.apple.Stickies",
		LocalizedAliases {
			en: &["Sticky Notes"],
			zh_hans: &["便签", "便利贴"],
			zh_hant: &["便條紙", "便利貼"],
		},
	),
	(
		"com.apple.Notes",
		LocalizedAliases {
			en: &[],
			zh_hans: &["笔记"],
			zh_hant: &["筆記"],
		},
	),
	(
		"com.apple.FontBook",
		LocalizedAliases {
			en: &["Fonts"],
			zh_hans: &["字体"],
			zh_hant: &["字體"],
		},
	),
	(
		"com.apple.SystemProfiler",
		LocalizedAliases {
			en: &["System Report"],
			zh_hans: &["系统报告"],
			zh_hant: &["系統報告"],
		},
	),
	(
		"com.apple.PhotoBooth",
		LocalizedAliases {
			en: &["Camera"],
			zh_hans: &["相机"],
			zh_hant: &["相機"],
		},
	),
];

fn curated_app_aliases(bundle_id: &str) -> LocalizedAliases {
	CURATED_APP_ALIASES
		.iter()
		.find(|(id, _)| id.eq_ignore_ascii_case(bundle_id))
		.map_or(LocalizedAliases::default(), |(_, aliases)| *aliases)
}

/// English locale keys ordered by priority when resolving an English display name.
pub(crate) const ENGLISH_LOCALES: &[&str] = &[
	"en", "en_US", "en-US", "English", "en_GB", "en-GB", "en_AU", "en-AU", "Base",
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
		if resolve_dir_target(&user_apps).is_some() {
			roots.push(user_apps);
		}
	}
	roots
}

/// Application root directories monitored by [`crate::macos::app_watcher::AppWatcher`].
///
/// Includes `~/Applications` even when it does not exist yet so creating it
/// later triggers live indexing, omits `/System/Applications/Utilities` because
/// `/System/Applications` is watched recursively, and adds resolved targets
/// when a root itself is a symlink or Finder Alias.
pub fn watched_app_roots() -> Vec<PathBuf> {
	let mut candidates = vec![
		PathBuf::from("/Applications"),
		PathBuf::from("/System/Applications"),
		PathBuf::from(CORESERVICES_APPS_DIR),
	];
	if let Ok(home) = std::env::var("HOME")
		&& !home.is_empty()
	{
		candidates.push(PathBuf::from(home).join("Applications"));
	}

	let mut roots = Vec::with_capacity(candidates.len());
	let mut seen = HashSet::new();
	for path in candidates {
		if seen.insert(path.clone()) {
			roots.push(path.clone());
		}
		if let Some(resolved) = resolve_dir_target(&path)
			&& seen.insert(resolved.clone())
		{
			roots.push(resolved);
		}
	}
	roots
}

/// Discovers installed macOS `.app` bundles from [`default_app_roots`],
/// standard nested bundle directories (`Contents/Applications` and
/// `Contents/Developer/Applications`), `/System/Library/CoreServices/Applications`,
/// and core system apps (such as Finder).
pub fn discover_apps() -> Vec<IndexRecord> {
	let preferred_languages = system_preferred_languages();
	let mut ctx = ScanContext::new(&preferred_languages);

	let top_level = ScanOptions {
		max_depth: DEFAULT_APP_SCAN_MAX_DEPTH,
		skip_ui_element: false,
		scan_nested: true,
	};
	for root in default_app_roots() {
		ctx.scan_dir(&root, 0, top_level);
	}

	let core_services_apps = Path::new(CORESERVICES_APPS_DIR);
	if core_services_apps.is_dir() {
		ctx.scan_dir(
			core_services_apps,
			0,
			ScanOptions {
				max_depth: DEFAULT_APP_SCAN_MAX_DEPTH,
				skip_ui_element: true,
				scan_nested: true,
			},
		);
	}

	let finder = Path::new("/System/Library/CoreServices/Finder.app");
	if finder.is_dir()
		&& let Some(record) =
			inspect_app_bundle_with_locale_query(finder, &preferred_languages, &ctx.locale_query, false)
		&& ctx.seen_ids.insert(record.id.clone())
	{
		ctx.out.push(record);
	}

	let mut records = ctx.out;
	records.sort_by(|a, b| a.title.cmp(&b.title).then_with(|| a.id.cmp(&b.id)));
	records
}

/// Discovers `.app` bundles under the given root directories (up to depth 2),
/// including user-facing nested apps under `Contents/Applications` and
/// `Contents/Developer/Applications`.
pub fn discover_apps_in(roots: &[PathBuf]) -> Vec<IndexRecord> {
	let preferred_languages = system_preferred_languages();
	discover_apps_in_for_languages(roots, &preferred_languages)
}

fn discover_apps_in_for_languages(
	roots: &[PathBuf],
	preferred_languages: &[String],
) -> Vec<IndexRecord> {
	discover_apps_in_with_options(
		roots,
		preferred_languages,
		ScanOptions {
			max_depth: 2,
			skip_ui_element: false,
			scan_nested: true,
		},
	)
}

fn discover_apps_in_with_options(
	roots: &[PathBuf],
	preferred_languages: &[String],
	options: ScanOptions,
) -> Vec<IndexRecord> {
	let mut ctx = ScanContext::new(preferred_languages);
	for root in roots {
		ctx.scan_dir(root, 0, options);
	}
	ctx.out
}

#[derive(Debug, Clone, Copy)]
struct ScanOptions {
	max_depth: usize,
	skip_ui_element: bool,
	scan_nested: bool,
}

/// Precomputed locale candidate chains derived from OS preferred languages plus
/// the English baseline, shared across `.app` and System Settings discovery.
pub(crate) struct LocaleQuery {
	/// Ordered `(raw_language, normalized_candidate_keys)` fallback chains, one per preferred language.
	pub(crate) language_chains: Vec<(String, Vec<String>)>,
	/// `(locale, normalized_key)` pairs ordered by resolution priority.
	pub(crate) locales: Vec<(String, String)>,
	pub(crate) wanted_keys: HashSet<String>,
	pub(crate) alias_languages: AliasLanguages,
}

impl LocaleQuery {
	pub(crate) fn new(preferred_languages: &[String]) -> Self {
		let mut language_chains = Vec::with_capacity(preferred_languages.len());
		let mut locales = Vec::new();
		let mut seen_locales = HashSet::new();
		let mut wanted_keys = HashSet::new();

		let mut push_locale = |loc: String| {
			let key = normalize_locale_key(&loc);
			wanted_keys.insert(key.clone());
			if seen_locales.insert(loc.clone()) {
				locales.push((loc, key));
			}
		};

		for lang in preferred_languages {
			let mut chain = Vec::new();
			for candidate in locale_candidates_for_language(lang) {
				let key = normalize_locale_key(&candidate);
				if !chain.iter().any(|existing| existing == &key) {
					chain.push(key);
				}
				push_locale(candidate);
			}
			if !chain.is_empty() {
				language_chains.push((lang.clone(), chain));
			}
		}

		for &loc in ENGLISH_LOCALES {
			push_locale(loc.to_owned());
		}

		Self {
			language_chains,
			locales,
			wanted_keys,
			alias_languages: AliasLanguages::from_preferred_languages(preferred_languages),
		}
	}
}

struct ScanContext<'a> {
	preferred_languages: &'a [String],
	locale_query: LocaleQuery,
	out: Vec<IndexRecord>,
	seen_ids: HashSet<String>,
	seen_paths: HashSet<PathBuf>,
	visited_dirs: HashMap<(PathBuf, bool), usize>,
	scanned_nested_parents: HashSet<PathBuf>,
}

impl<'a> ScanContext<'a> {
	fn new(preferred_languages: &'a [String]) -> Self {
		Self {
			preferred_languages,
			locale_query: LocaleQuery::new(preferred_languages),
			out: Vec::new(),
			seen_ids: HashSet::new(),
			seen_paths: HashSet::new(),
			visited_dirs: HashMap::new(),
			scanned_nested_parents: HashSet::new(),
		}
	}

	fn scan_dir(&mut self, dir: &Path, depth: usize, options: ScanOptions) {
		if depth > options.max_depth {
			return;
		}
		let Some(resolved_dir) = resolve_dir_target(dir) else {
			return;
		};
		let canonical_dir = fs::canonicalize(&resolved_dir).unwrap_or_else(|_| resolved_dir.clone());
		let visit_key = (canonical_dir, options.skip_ui_element);
		if let Some(&prev_depth) = self.visited_dirs.get(&visit_key)
			&& prev_depth <= depth
		{
			return;
		}
		self.visited_dirs.insert(visit_key, depth);

		let Ok(entries) = fs::read_dir(&resolved_dir) else {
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
			let Some(resolved) = resolve_dir_target(&path) else {
				continue;
			};

			if is_app_bundle_path(&resolved) || is_app_bundle_path(&path) {
				let canonical = fs::canonicalize(&resolved).unwrap_or_else(|_| resolved.clone());
				let already_seen = self.seen_paths.contains(&canonical);
				let mut inspected = false;

				if !already_seen
					&& let Some(record) = inspect_app_bundle_with_locale_query(
						&resolved,
						self.preferred_languages,
						&self.locale_query,
						options.skip_ui_element,
					) {
					inspected = true;
					self.seen_paths.insert(canonical.clone());
					if self.seen_ids.insert(record.id.clone()) {
						self.out.push(record);
					}
				}

				if options.scan_nested
					&& (already_seen || inspected)
					&& self.scanned_nested_parents.insert(canonical)
				{
					self.scan_nested_apps(&resolved);
				}
			} else if depth < options.max_depth {
				// Recurse into vendor subfolders (for example `/Applications/Adobe Photoshop 2024`).
				self.scan_dir(&resolved, depth + 1, options);
			}
		}
	}

	fn scan_nested_apps(&mut self, bundle_path: &Path) {
		let nested_options = ScanOptions {
			max_depth: 0,
			skip_ui_element: true,
			scan_nested: false,
		};
		for rel in NESTED_APP_SUBDIRS {
			let subdir = bundle_path.join(rel);
			if subdir.is_dir() {
				self.scan_dir(&subdir, 0, nested_options);
			}
		}
	}
}

pub(crate) fn is_app_bundle_path(path: &Path) -> bool {
	path
		.extension()
		.and_then(|ext| ext.to_str())
		.is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
}

/// Resolves a filesystem entry through any chain of POSIX symlinks and macOS
/// Finder Aliases, returning the target directory path when it resolves to a
/// directory.
///
/// Regular directories are returned unchanged without calling CoreFoundation or
/// canonicalizing APFS firmlinks.
pub(crate) fn resolve_dir_target(path: &Path) -> Option<PathBuf> {
	let mut current = path.to_path_buf();
	for _ in 0..MAX_LINK_HOPS {
		let file_type = fs::symlink_metadata(&current).ok()?.file_type();
		if file_type.is_dir() {
			return Some(current);
		}
		if file_type.is_symlink() {
			let next = fs::canonicalize(&current).ok()?;
			if next == current {
				return None;
			}
			current = next;
			continue;
		}
		if file_type.is_file() {
			let next = resolve_finder_alias(&current)?;
			if next == current {
				return None;
			}
			current = next;
			continue;
		}
		return None;
	}
	None
}

/// Resolves a macOS Finder Alias / bookmark file to its target filesystem path
/// without showing UI prompts or mounting offline volumes.
fn resolve_finder_alias(path: &Path) -> Option<PathBuf> {
	let raw_bytes = path.as_os_str().as_bytes();
	if raw_bytes.is_empty() {
		return None;
	}
	let buf_len = CFIndex::try_from(raw_bytes.len()).ok()?;
	// SAFETY: `raw_bytes` points to `buf_len` valid POSIX path bytes for the duration of this call.
	let url =
		unsafe { CFURL::from_file_system_representation(None, raw_bytes.as_ptr(), buf_len, false) }?;

	// Fast metadata check via `kCFURLIsAliasFileKey` so ordinary non-alias files are never read.
	// SAFETY: `kCFURLIsAliasFileKey` is an immutable CoreFoundation global constant.
	let alias_key = unsafe { kCFURLIsAliasFileKey }?;
	let mut prop_raw: *const c_void = ptr::null();
	// SAFETY: `prop_raw` receives a retained CFTypeRef (or null) when `resource_property_for_key` returns true.
	let ok = unsafe {
		url.resource_property_for_key(
			Some(alias_key),
			(&raw mut prop_raw).cast::<c_void>(),
			ptr::null_mut(),
		)
	};
	if !ok {
		return None;
	}
	let is_alias = NonNull::new(prop_raw.cast::<CFType>().cast_mut())
		// SAFETY: `CFURLCopyResourcePropertyForKey` follows the Copy rule and transfers ownership to the caller.
		.map(|ptr| unsafe { CFRetained::from_raw(ptr) })
		.and_then(|value| value.downcast::<CFBoolean>().ok())
		.is_some_and(|flag| flag.value());
	if !is_alias {
		return None;
	}

	// SAFETY: `url` is a valid file URL; a null error out-pointer omits error allocation.
	let bookmark = unsafe { CFURL::new_bookmark_data_from_file(None, Some(&url), ptr::null_mut()) }?;

	// Never display UI or trigger network/volume mounts during background app discovery.
	let options = CFURLBookmarkResolutionOptions::CFURLBookmarkResolutionWithoutUIMask
		| CFURLBookmarkResolutionOptions::CFURLBookmarkResolutionWithoutMountingMask;
	// SAFETY: `bookmark` is valid CoreFoundation bookmark data; null out-pointers omit stale/error details.
	let resolved_url = unsafe {
		CFURL::new_by_resolving_bookmark_data(
			None,
			Some(&bookmark),
			options,
			None,
			None,
			ptr::null_mut(),
			ptr::null_mut(),
		)
	}?;

	let cf_path = resolved_url.file_system_path(CFURLPathStyle::CFURLPOSIXPathStyle)?;
	let path_string = cf_path.to_string();
	if path_string.is_empty() {
		return None;
	}
	let normalized = path_string.trim_end_matches('/');
	if normalized.is_empty() {
		Some(PathBuf::from("/"))
	} else {
		Some(PathBuf::from(normalized))
	}
}

/// Inspects a single `.app` bundle directory (or symlink / Finder Alias to one)
/// and produces a bilingual [`IndexRecord`].
///
/// Supports standard macOS bundles (`Contents/Info.plist`), wrapped iOS/iPadOS
/// bundles (`WrappedBundle/Info.plist`), and shallow iOS-style bundles
/// (`Info.plist` at bundle root, such as PlayCover apps). Returns `None` for
/// pure background helpers (`LSBackgroundOnly = true`) or directories lacking a
/// valid `Info.plist`.
pub fn inspect_app_bundle(bundle_path: &Path) -> Option<IndexRecord> {
	let preferred_languages = system_preferred_languages();
	let resolved = resolve_dir_target(bundle_path)?;
	inspect_app_bundle_for_languages(&resolved, &preferred_languages, false)
}

/// Locates `(info_plist_path, resources_dir)` for standard macOS bundles,
/// Apple Silicon wrapped iOS/iPadOS bundles, and shallow iOS-style bundles.
fn resolve_bundle_layout(bundle_path: &Path) -> Option<(PathBuf, PathBuf)> {
	let contents_dir = bundle_path.join("Contents");
	let deep_plist = contents_dir.join("Info.plist");
	if deep_plist.is_file() {
		return Some((deep_plist, contents_dir.join("Resources")));
	}

	let wrapped_dir = bundle_path.join("WrappedBundle");
	let wrapped_plist = wrapped_dir.join("Info.plist");
	if wrapped_plist.is_file() {
		return Some((wrapped_plist, wrapped_dir));
	}

	let shallow_plist = bundle_path.join("Info.plist");
	if shallow_plist.is_file() {
		return Some((shallow_plist, bundle_path.to_path_buf()));
	}

	None
}

pub(crate) fn inspect_app_bundle_for_languages(
	bundle_path: &Path,
	preferred_languages: &[String],
	skip_ui_element: bool,
) -> Option<IndexRecord> {
	let locale_query = LocaleQuery::new(preferred_languages);
	inspect_app_bundle_with_locale_query(
		bundle_path,
		preferred_languages,
		&locale_query,
		skip_ui_element,
	)
}

fn inspect_app_bundle_with_locale_query(
	bundle_path: &Path,
	preferred_languages: &[String],
	locale_query: &LocaleQuery,
	skip_ui_element: bool,
) -> Option<IndexRecord> {
	let (info_plist_path, resources_dir) = resolve_bundle_layout(bundle_path)?;
	let info = Value::from_file(&info_plist_path).ok()?;
	let dict = info.as_dictionary()?;

	if is_truthy_plist_flag(dict.get("LSBackgroundOnly")) {
		return None;
	}
	if skip_ui_element && is_truthy_plist_flag(dict.get("LSUIElement")) {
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

	let localized_entries = collect_localized_entries(&resources_dir, locale_query);

	// Resolve the English display name from explicit English localizations first,
	// falling back to the `.app` stem rather than unlocalized `Info.plist` names
	// (matching Finder and Launchpad when an app sets a short `CFBundleDisplayName`
	// or `CFBundleName`, such as VS Code's `Code`).
	let english_name = resolve_english_name(&localized_entries)
		.map(str::to_owned)
		.unwrap_or_else(|| stem.clone());

	// Primary display title follows the system's preferred languages, falling back to
	// the `.app` stem for `CFBundleDevelopmentRegion` when a bundle omits its base
	// language from `InfoPlist.loctable` / `.lproj`.
	let title = resolve_preferred_title(
		preferred_languages,
		dev_region.as_deref(),
		&stem,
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
	// Collect at most one best-matching localization per preferred language so
	// fallback chains (such as `zh-Hant-TW` -> `zh-HK`) do not mix regional terms.
	for (_, chain) in &locale_query.language_chains {
		for key in chain {
			if let Some(entry) = localized_entries.get(key)
				&& (entry.display_name.is_some() || entry.bundle_name.is_some())
			{
				if let Some(name) = &entry.display_name {
					push_alias(name);
				}
				if let Some(name) = &entry.bundle_name {
					push_alias(name);
				}
				break;
			}
		}
	}
	if let Some(bid) = &bundle_id {
		for alias in curated_app_aliases(bid).iter_for(locale_query.alias_languages) {
			push_alias(alias);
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
pub(crate) fn system_preferred_languages() -> Vec<String> {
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
	base_name: &str,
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
		// `InfoPlist.loctable` because the on-disk `.app` name carries the base-language name.
		if language_matches_dev_region(lang, &dev_region_norm) {
			return Some(base_name.to_owned());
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

/// Normalizes a locale identifier to lowercase with `-` separators for map lookups.
pub(crate) fn normalize_locale_key(locale: &str) -> String {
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

pub(crate) fn normalize_dev_region(dev_region: Option<&str>) -> String {
	match dev_region.map(str::trim).filter(|s| !s.is_empty()) {
		Some(region) => normalize_locale_key(region),
		// macOS defaults omitted `CFBundleDevelopmentRegion` to English.
		None => "en".to_owned(),
	}
}

pub(crate) fn language_matches_dev_region(lang: &str, dev_region_norm: &str) -> bool {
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
	locale_query: &LocaleQuery,
) -> HashMap<String, LocalizedEntry> {
	let mut out: HashMap<String, LocalizedEntry> = HashMap::new();

	// Read `resources_dir` once to detect `InfoPlist.loctable` and existing
	// `.lproj` directories instead of issuing ~24 speculative `stat` probes per bundle.
	let Ok(dir_entries) = fs::read_dir(resources_dir) else {
		return out;
	};
	let mut has_loctable = false;
	let mut lproj_dirs: Vec<(String, PathBuf)> = Vec::new();

	for entry in dir_entries.flatten() {
		let file_name = entry.file_name();
		let Some(name) = file_name.to_str() else {
			continue;
		};
		if name.eq_ignore_ascii_case("InfoPlist.loctable") {
			has_loctable = true;
		} else if let Some(stem) = strip_lproj_suffix(name) {
			let key = normalize_locale_key(stem);
			if locale_query.wanted_keys.contains(&key) {
				lproj_dirs.push((stem.to_owned(), entry.path()));
			}
		}
	}

	// 1. Modern macOS `InfoPlist.loctable` (binary plist keyed by locale).
	if has_loctable {
		let loctable_path = resources_dir.join("InfoPlist.loctable");
		if loctable_path.is_file()
			&& let Ok(Value::Dictionary(root)) = Value::from_file(&loctable_path)
		{
			for (locale, value) in &root {
				if locale == "LocProvenance" {
					continue;
				}
				let key = normalize_locale_key(locale);
				if !locale_query.wanted_keys.contains(&key) {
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
	}

	// 2. Classic `<locale>.lproj/InfoPlist.strings` (binary/XML plist or `.strings` text),
	// probing only `.lproj` directories that actually exist in `resources_dir`.
	if lproj_dirs.is_empty() {
		return out;
	}

	for (locale, key) in &locale_query.locales {
		if let Some(existing) = out.get(key)
			&& existing.display_name.is_some()
			&& existing.bundle_name.is_some()
		{
			continue;
		}
		let Some((_, lproj_dir)) = lproj_dirs
			.iter()
			.find(|(stem, _)| stem.eq_ignore_ascii_case(locale))
		else {
			continue;
		};
		let strings_path = lproj_dir.join("InfoPlist.strings");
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
				.entry(key.clone())
				.or_default()
				.merge_missing(display_name, bundle_name);
		}
	}

	out
}

pub(crate) fn strip_lproj_suffix(name: &str) -> Option<&str> {
	let bytes = name.as_bytes();
	if bytes.len() > 6 && bytes[bytes.len() - 6..].eq_ignore_ascii_case(b".lproj") {
		Some(&name[..name.len() - 6])
	} else {
		None
	}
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
		Some(Value::String(s)) => {
			let trimmed = s.trim();
			trimmed == "1" || trimmed.eq_ignore_ascii_case("true") || trimmed.eq_ignore_ascii_case("yes")
		}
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
		let en_only = vec!["en-US".to_owned()];

		let calc = Path::new("/System/Applications/Calculator.app");
		if calc.is_dir() {
			let zh_record = inspect_app_bundle_for_languages(calc, &zh_hans, false)
				.expect("Calculator.app should parse");
			assert_eq!(zh_record.title, "计算器");
			assert_eq!(zh_record.subtitle.as_deref(), Some("Calculator"));
			assert!(
				zh_record.aliases.iter().any(|a| a == "Calculator"),
				"expected English alias Calculator in {:?}",
				zh_record.aliases
			);
			assert!(
				!zh_record.aliases.iter().any(|a| a == "計算機"),
				"did not expect Traditional Chinese alias 計算機 in {:?}",
				zh_record.aliases
			);

			let tw_record = inspect_app_bundle_for_languages(calc, &zh_hant, false)
				.expect("Calculator.app should parse");
			assert_eq!(tw_record.title, "計算機");
			assert_eq!(tw_record.subtitle.as_deref(), Some("Calculator"));
			assert!(
				!tw_record.aliases.iter().any(|a| a == "计算器"),
				"did not expect Simplified Chinese alias 计算器 in {:?}",
				tw_record.aliases
			);

			// When English is preferred first, Calculator omits `en` from its loctable
			// and must resolve via `CFBundleDevelopmentRegion` rather than falling through to zh.
			let en_record = inspect_app_bundle_for_languages(calc, &en_first, false)
				.expect("Calculator.app should parse");
			assert_eq!(en_record.title, "Calculator");
			assert_eq!(en_record.subtitle, None);
			assert!(
				en_record.aliases.iter().any(|a| a == "计算器"),
				"expected Chinese alias 计算器 in {:?}",
				en_record.aliases
			);
			assert!(
				!en_record.aliases.iter().any(|a| a == "計算機"),
				"did not expect Traditional Chinese alias 計算機 in {:?}",
				en_record.aliases
			);

			let en_only_record = inspect_app_bundle_for_languages(calc, &en_only, false)
				.expect("Calculator.app should parse");
			assert_eq!(en_only_record.title, "Calculator");
			assert!(!en_only_record.aliases.iter().any(|a| a == "计算器"));
			assert!(!en_only_record.aliases.iter().any(|a| a == "計算機"));
		}

		let finder = Path::new("/System/Library/CoreServices/Finder.app");
		if finder.is_dir() {
			let zh_record =
				inspect_app_bundle_for_languages(finder, &zh_hans, false).expect("Finder.app should parse");
			assert_eq!(zh_record.title, "访达");
			assert_eq!(zh_record.subtitle.as_deref(), Some("Finder"));
			assert!(
				zh_record.aliases.iter().any(|a| a == "Finder"),
				"expected English alias Finder in {:?}",
				zh_record.aliases
			);

			let en_record = inspect_app_bundle_for_languages(finder, &en_first, false)
				.expect("Finder.app should parse");
			assert_eq!(en_record.title, "Finder");
			assert_eq!(en_record.subtitle, None);
			assert!(
				en_record.aliases.iter().any(|a| a == "访达"),
				"expected Chinese alias 访达 in {:?}",
				en_record.aliases
			);
			assert!(
				en_record.aliases.iter().any(|a| a == "File Manager"),
				"expected curated alias File Manager in {:?}",
				en_record.aliases
			);
		}

		let sys_settings = Path::new("/System/Applications/System Settings.app");
		if sys_settings.is_dir() {
			let record = inspect_app_bundle_for_languages(sys_settings, &en_first, false)
				.expect("System Settings.app should parse");
			for expected in ["Preferences", "System Preferences", "系统偏好设置"] {
				assert!(
					record.aliases.iter().any(|a| a == expected),
					"expected curated alias {expected:?} in {:?}",
					record.aliases
				);
			}
			assert!(
				!record.aliases.iter().any(|a| a == "系統偏好設定"),
				"did not expect Traditional Chinese curated alias in {:?}",
				record.aliases
			);

			let en_only_record = inspect_app_bundle_for_languages(sys_settings, &en_only, false)
				.expect("System Settings.app should parse");
			assert!(en_only_record.aliases.iter().any(|a| a == "Preferences"));
			assert!(!en_only_record.aliases.iter().any(|a| a == "系统偏好设置"));
			assert!(!en_only_record.aliases.iter().any(|a| a == "系統偏好設定"));
		}
	}

	#[test]
	fn attaches_curated_aliases_by_bundle_id_without_duplicates() {
		let info = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
	<key>CFBundleIdentifier</key><string>com.apple.systempreferences</string>
	<key>CFBundleDisplayName</key><string>System Settings</string>
	<key>CFBundleDevelopmentRegion</key><string>en</string>
</dict></plist>"#;
		let (root, bundle) = make_temp_bundle(
			"System Settings",
			info,
			&[
				("zh-Hans", "\"CFBundleDisplayName\" = \"系统设置\";"),
				("zh-Hant", "\"CFBundleDisplayName\" = \"系統設定\";"),
			],
		);
		let en_hans = vec!["en-US".to_owned(), "zh-Hans-US".to_owned()];
		let hans_record = inspect_app_bundle_for_languages(&bundle, &en_hans, false)
			.expect("System Settings should parse");
		assert_eq!(hans_record.title, "System Settings");
		for expected in [
			"System Preferences",
			"Preferences",
			"系统设置",
			"系统偏好设置",
		] {
			assert!(
				hans_record.aliases.iter().any(|a| a == expected),
				"expected alias {expected:?} in {:?}",
				hans_record.aliases
			);
		}
		assert!(!hans_record.aliases.iter().any(|a| a == "系統設定"));
		assert!(!hans_record.aliases.iter().any(|a| a == "系統偏好設定"));

		let en_hant = vec!["en-US".to_owned(), "zh-Hant-TW".to_owned()];
		let hant_record = inspect_app_bundle_for_languages(&bundle, &en_hant, false)
			.expect("System Settings should parse");
		for expected in [
			"System Preferences",
			"Preferences",
			"系統設定",
			"系統偏好設定",
		] {
			assert!(
				hant_record.aliases.iter().any(|a| a == expected),
				"expected alias {expected:?} in {:?}",
				hant_record.aliases
			);
		}
		assert!(!hant_record.aliases.iter().any(|a| a == "系统设置"));
		assert!(!hant_record.aliases.iter().any(|a| a == "系统偏好设置"));

		let en_only = vec!["en-US".to_owned()];
		let en_record = inspect_app_bundle_for_languages(&bundle, &en_only, false)
			.expect("System Settings should parse");
		assert!(en_record.aliases.iter().any(|a| a == "System Preferences"));
		assert!(!en_record.aliases.iter().any(|a| a == "系统偏好设置"));
		assert!(!en_record.aliases.iter().any(|a| a == "系統偏好設定"));

		let _ = fs::remove_dir_all(root);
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

		let record =
			inspect_app_bundle_for_languages(&bundle, &zh_hans, false).expect("Ghostty should parse");
		assert_eq!(record.title, "Ghostty");
		assert_eq!(record.subtitle, None);

		let _ = fs::remove_dir_all(root);
	}

	#[test]
	fn uses_bundle_stem_over_unlocalized_info_plist_names_and_keeps_them_as_aliases() {
		let info = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
	<key>CFBundleIdentifier</key><string>com.microsoft.VSCode</string>
	<key>CFBundleDisplayName</key><string>Code</string>
	<key>CFBundleName</key><string>Code</string>
</dict></plist>"#;
		let (root, bundle) = make_temp_bundle("Visual Studio Code", info, &[]);
		let zh_hans = vec!["zh-Hans-US".to_owned(), "en-US".to_owned()];

		let record =
			inspect_app_bundle_for_languages(&bundle, &zh_hans, false).expect("VS Code should parse");
		assert_eq!(record.title, "Visual Studio Code");
		assert_eq!(record.subtitle, None);
		assert_eq!(record.aliases, vec!["Code".to_owned()]);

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
			inspect_app_bundle_for_languages(&bundle, &zh_hans, false).expect("bundle should parse");
		assert_eq!(zh_record.title, "鸣潮");
		assert_eq!(zh_record.subtitle.as_deref(), Some("Wuthering Waves"));
		assert!(zh_record.aliases.iter().any(|a| a == "Wuthering Waves"));
		assert!(
			!zh_record.aliases.iter().any(|a| a == "鳴潮"),
			"did not expect zh-Hant alias under zh-Hans: {:?}",
			zh_record.aliases
		);

		let zh_both = vec![
			"zh-Hans-CN".to_owned(),
			"zh-Hant-TW".to_owned(),
			"en-US".to_owned(),
		];
		let both_record =
			inspect_app_bundle_for_languages(&bundle, &zh_both, false).expect("bundle should parse");
		assert_eq!(both_record.title, "鸣潮");
		assert!(both_record.aliases.iter().any(|a| a == "鳴潮"));

		let en_first = vec!["en-US".to_owned(), "zh-Hans-US".to_owned()];
		let en_record =
			inspect_app_bundle_for_languages(&bundle, &en_first, false).expect("bundle should parse");
		assert_eq!(en_record.title, "Wuthering Waves");
		assert_eq!(en_record.subtitle, None);
		assert!(en_record.aliases.iter().any(|a| a == "鸣潮"));
		assert!(!en_record.aliases.iter().any(|a| a == "鳴潮"));

		let _ = fs::remove_dir_all(root);
	}

	fn create_finder_alias(target: &Path, alias_path: &Path) {
		use objc2_core_foundation::CFURLBookmarkCreationOptions;

		let target_bytes = target.as_os_str().as_bytes();
		let target_url = unsafe {
			CFURL::from_file_system_representation(
				None,
				target_bytes.as_ptr(),
				CFIndex::try_from(target_bytes.len()).expect("target path length"),
				target.is_dir(),
			)
		}
		.expect("target CFURL");

		let bookmark = unsafe {
			CFURL::new_bookmark_data(
				None,
				Some(&target_url),
				CFURLBookmarkCreationOptions::SuitableForBookmarkFile,
				None,
				None,
				ptr::null_mut(),
			)
		}
		.expect("create bookmark data");

		let alias_bytes = alias_path.as_os_str().as_bytes();
		let alias_url = unsafe {
			CFURL::from_file_system_representation(
				None,
				alias_bytes.as_ptr(),
				CFIndex::try_from(alias_bytes.len()).expect("alias path length"),
				false,
			)
		}
		.expect("alias CFURL");

		let written = unsafe {
			CFURL::write_bookmark_data_to_file(Some(&bookmark), Some(&alias_url), 0, ptr::null_mut())
		};
		assert!(written, "failed to write Finder alias at {alias_path:?}");
	}

	fn write_minimal_bundle(bundle_path: &Path, bundle_id: &str, display_name: &str) {
		let contents = bundle_path.join("Contents");
		fs::create_dir_all(&contents).expect("create bundle Contents");
		let info = format!(
			r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
	<key>CFBundleIdentifier</key><string>{bundle_id}</string>
	<key>CFBundleDisplayName</key><string>{display_name}</string>
	<key>CFBundleDevelopmentRegion</key><string>en</string>
</dict></plist>"#
		);
		fs::write(contents.join("Info.plist"), info).expect("write Info.plist");
	}

	#[test]
	fn discovers_symlinked_and_finder_aliased_apps_and_subfolders() {
		use std::os::unix::fs::symlink;

		let nonce = SystemTime::now()
			.duration_since(UNIX_EPOCH)
			.expect("system clock after epoch")
			.as_nanos();
		let sandbox = std::env::temp_dir().join(format!(
			"ashley_links_test_{}_{}",
			std::process::id(),
			nonce
		));
		let targets_dir = sandbox.join("nix-store");
		let apps_root = sandbox.join("Applications");
		fs::create_dir_all(&targets_dir).expect("create targets dir");
		fs::create_dir_all(&apps_root).expect("create apps root");

		// 1. Direct symlink to an `.app` bundle (with `.app` suffix).
		let sym_target = targets_dir.join("SymApp.app");
		write_minimal_bundle(&sym_target, "com.example.symapp", "SymApp");
		symlink(&sym_target, apps_root.join("SymApp.app")).expect("create app symlink");

		// 2. Finder Alias to an `.app` bundle (like nix-darwin / home-manager `mkalias`).
		let alias_target = targets_dir.join("AliasApp.app");
		write_minimal_bundle(&alias_target, "com.example.aliasapp", "AliasApp");
		let alias_file = apps_root.join("AliasApp.app");
		create_finder_alias(&alias_target, &alias_file);
		assert!(
			alias_file.is_file(),
			"Finder alias should be a regular file"
		);

		// 3. Finder Alias without `.app` suffix pointing to an `.app` bundle.
		let renamed_target = targets_dir.join("RenamedTarget.app");
		write_minimal_bundle(&renamed_target, "com.example.renamed", "RenamedTarget");
		create_finder_alias(&renamed_target, &apps_root.join("RenamedTarget alias"));

		// 4. Symlinked subfolder containing a Finder-aliased app.
		let linked_folder_target = targets_dir.join("HomeManagerApps");
		fs::create_dir_all(&linked_folder_target).expect("create linked folder");
		let nested_target = targets_dir.join("NestedApp.app");
		write_minimal_bundle(&nested_target, "com.example.nested", "NestedApp");
		create_finder_alias(&nested_target, &linked_folder_target.join("NestedApp.app"));
		symlink(&linked_folder_target, apps_root.join("Home Manager Apps"))
			.expect("create folder symlink");

		// 5. Finder-aliased subfolder containing an app.
		let aliased_folder_target = targets_dir.join("AliasedFolder");
		fs::create_dir_all(&aliased_folder_target).expect("create aliased folder");
		let folder_app = aliased_folder_target.join("FolderApp.app");
		write_minimal_bundle(&folder_app, "com.example.folderapp", "FolderApp");
		create_finder_alias(&aliased_folder_target, &apps_root.join("Aliased Folder"));

		// 6. Duplicate alias pointing to an already-discovered app must deduplicate.
		create_finder_alias(&sym_target, &apps_root.join("SymApp Duplicate.app"));

		// 7. Broken symlink, broken Finder alias, regular file, and symlink cycle must be ignored safely.
		symlink(
			targets_dir.join("Missing.app"),
			apps_root.join("BrokenSym.app"),
		)
		.expect("create broken symlink");
		let ephemeral_target = targets_dir.join("Ephemeral.app");
		write_minimal_bundle(&ephemeral_target, "com.example.ephemeral", "Ephemeral");
		create_finder_alias(&ephemeral_target, &apps_root.join("BrokenAlias.app"));
		fs::remove_dir_all(&ephemeral_target).expect("remove ephemeral target");
		fs::write(apps_root.join("README.txt"), "not an alias").expect("write regular file");
		symlink(&apps_root, apps_root.join("Loop")).expect("create symlink cycle");

		let records =
			discover_apps_in_for_languages(std::slice::from_ref(&apps_root), &["en-US".to_owned()]);
		let ids: HashSet<&str> = records.iter().map(|r| r.id.as_str()).collect();

		assert_eq!(records.len(), 5, "unexpected records: {records:?}");
		assert!(ids.contains("app:com.example.symapp"));
		assert!(ids.contains("app:com.example.aliasapp"));
		assert!(ids.contains("app:com.example.renamed"));
		assert!(ids.contains("app:com.example.nested"));
		assert!(ids.contains("app:com.example.folderapp"));

		// Resolved target bundle path is stored in payload and icon_key (avoiding alias badges).
		let alias_record = records
			.iter()
			.find(|r| r.id == "app:com.example.aliasapp")
			.expect("alias record");
		let expected_canonical = fs::canonicalize(&alias_target).expect("canonical alias target");
		let expected_str = expected_canonical.to_string_lossy().into_owned();
		assert_eq!(alias_record.icon_key, format!("app:{expected_str}"));
		assert_eq!(
			alias_record.payload,
			ItemPayload::App {
				bundle_id: Some("com.example.aliasapp".into()),
				path: expected_str,
			}
		);

		// Direct `inspect_app_bundle` also resolves Finder aliases.
		let inspected = inspect_app_bundle(&alias_file).expect("inspect Finder alias directly");
		assert_eq!(inspected.id, "app:com.example.aliasapp");

		let _ = fs::remove_dir_all(sandbox);
	}

	#[test]
	fn inspects_shallow_and_wrapped_ios_bundles() {
		use std::os::unix::fs::symlink;

		let nonce = SystemTime::now()
			.duration_since(UNIX_EPOCH)
			.expect("system clock after epoch")
			.as_nanos();
		let sandbox =
			std::env::temp_dir().join(format!("ashley_ios_test_{}_{}", std::process::id(), nonce));
		fs::create_dir_all(&sandbox).expect("create sandbox");

		// 1. Shallow iOS-style bundle (PlayCover layout: root `Info.plist` + root `.lproj`).
		let shallow_app = sandbox.join("绝区零.app");
		fs::create_dir_all(shallow_app.join("en.lproj")).expect("create shallow en.lproj");
		fs::create_dir_all(shallow_app.join("zh-Hans.lproj")).expect("create shallow zh-Hans.lproj");
		fs::write(
			shallow_app.join("Info.plist"),
			r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
	<key>CFBundleIdentifier</key><string>com.example.zzz</string>
	<key>CFBundleDisplayName</key><string>绝区零</string>
	<key>CFBundleName</key><string>ZenlessZoneZero</string>
	<key>CFBundleDevelopmentRegion</key><string>en</string>
</dict></plist>"#,
		)
		.expect("write shallow Info.plist");
		fs::write(
			shallow_app.join("en.lproj/InfoPlist.strings"),
			"\"CFBundleDisplayName\" = \"Zenless Zone Zero\";",
		)
		.expect("write en strings");
		fs::write(
			shallow_app.join("zh-Hans.lproj/InfoPlist.strings"),
			"\"CFBundleDisplayName\" = \"绝区零\";",
		)
		.expect("write zh-Hans strings");

		// 2. Wrapped iOS/iPadOS bundle (`WrappedBundle -> Wrapper/Inner.app`).
		let wrapped_app = sandbox.join("WrappedApp.app");
		let inner_app = wrapped_app.join("Wrapper").join("WrappedApp.app");
		fs::create_dir_all(inner_app.join("zh-Hans.lproj")).expect("create wrapped inner dir");
		symlink("Wrapper/WrappedApp.app", wrapped_app.join("WrappedBundle"))
			.expect("create WrappedBundle symlink");
		fs::write(
			inner_app.join("Info.plist"),
			r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
	<key>CFBundleIdentifier</key><string>com.example.wrapped</string>
	<key>CFBundleDisplayName</key><string>Wrapped App</string>
	<key>CFBundleDevelopmentRegion</key><string>en</string>
</dict></plist>"#,
		)
		.expect("write wrapped Info.plist");
		fs::write(
			inner_app.join("zh-Hans.lproj/InfoPlist.strings"),
			"\"CFBundleDisplayName\" = \"封装应用\";",
		)
		.expect("write wrapped zh-Hans strings");

		let zh_hans = vec!["zh-Hans-US".to_owned(), "en-US".to_owned()];
		let records = discover_apps_in_for_languages(std::slice::from_ref(&sandbox), &zh_hans);
		assert_eq!(records.len(), 2, "unexpected records: {records:?}");

		let zzz = records
			.iter()
			.find(|r| r.id == "app:com.example.zzz")
			.expect("shallow iOS app should be discovered");
		assert_eq!(zzz.title, "绝区零");
		assert_eq!(zzz.subtitle.as_deref(), Some("Zenless Zone Zero"));
		assert!(zzz.aliases.iter().any(|a| a == "Zenless Zone Zero"));
		assert!(zzz.aliases.iter().any(|a| a == "ZenlessZoneZero"));

		let wrapped = records
			.iter()
			.find(|r| r.id == "app:com.example.wrapped")
			.expect("wrapped iOS app should be discovered");
		assert_eq!(wrapped.title, "封装应用");
		assert_eq!(wrapped.subtitle.as_deref(), Some("WrappedApp"));
		assert!(wrapped.aliases.iter().any(|a| a == "Wrapped App"));
		// Outer `.app` bundle path is preserved for launching and icon lookup.
		let expected_wrapped_path = wrapped_app.to_string_lossy().into_owned();
		assert_eq!(wrapped.icon_key, format!("app:{expected_wrapped_path}"));
		assert_eq!(
			wrapped.payload,
			ItemPayload::App {
				bundle_id: Some("com.example.wrapped".into()),
				path: expected_wrapped_path,
			}
		);

		let _ = fs::remove_dir_all(sandbox);
	}

	fn write_bundle_with_flags(
		bundle_path: &Path,
		bundle_id: &str,
		display_name: &str,
		ui_element: Option<&str>,
		background_only: Option<&str>,
	) {
		let contents = bundle_path.join("Contents");
		fs::create_dir_all(&contents).expect("create bundle Contents");
		let mut extra = String::new();
		if let Some(val) = ui_element {
			extra.push_str(&format!("\n\t<key>LSUIElement</key>{val}"));
		}
		if let Some(val) = background_only {
			extra.push_str(&format!("\n\t<key>LSBackgroundOnly</key>{val}"));
		}
		let info = format!(
			r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
	<key>CFBundleIdentifier</key><string>{bundle_id}</string>
	<key>CFBundleDisplayName</key><string>{display_name}</string>
	<key>CFBundleDevelopmentRegion</key><string>en</string>{extra}
</dict></plist>"#
		);
		fs::write(contents.join("Info.plist"), info).expect("write Info.plist");
	}

	#[test]
	fn discovers_nested_companion_apps_and_filters_nested_ui_elements() {
		use std::os::unix::fs::symlink;

		let nonce = SystemTime::now()
			.duration_since(UNIX_EPOCH)
			.expect("system clock after epoch")
			.as_nanos();
		let sandbox = std::env::temp_dir().join(format!(
			"ashley_nested_apps_test_{}_{}",
			std::process::id(),
			nonce
		));
		let apps_root = sandbox.join("Applications");
		fs::create_dir_all(&apps_root).expect("create apps root");

		// 1. Top-level menu-bar app (`LSUIElement = true`) must still be indexed.
		write_bundle_with_flags(
			&apps_root.join("MenuBarApp.app"),
			"com.example.menubar",
			"MenuBarApp",
			Some("<true/>"),
			None,
		);

		// 2. Outer app with standard nested companion apps, nested agent/background
		// helpers, and non-application internal helper directories.
		let ide_app = apps_root.join("DevIDE.app");
		write_minimal_bundle(&ide_app, "com.example.devide", "DevIDE");

		let instruments = ide_app.join("Contents/Applications/Instruments.app");
		write_minimal_bundle(&instruments, "com.example.instruments", "Instruments");

		let simulator = ide_app.join("Contents/Developer/Applications/Simulator.app");
		write_minimal_bundle(&simulator, "com.example.simulator", "Simulator");

		// Nested `LSUIElement` and `LSBackgroundOnly` helpers must be skipped.
		write_bundle_with_flags(
			&ide_app.join("Contents/Applications/HiddenAgent.app"),
			"com.example.hiddenagent",
			"HiddenAgent",
			Some("<string>1</string>"),
			None,
		);
		write_bundle_with_flags(
			&ide_app.join("Contents/Applications/BgAgent.app"),
			"com.example.bgagent",
			"BgAgent",
			None,
			Some("<true/>"),
		);

		// Non-standard internal helper locations must never be scanned.
		write_minimal_bundle(
			&ide_app.join("Contents/Frameworks/Helper (GPU).app"),
			"com.example.helper.gpu",
			"Helper (GPU)",
		);
		write_minimal_bundle(
			&ide_app.join("Contents/Helpers/Updater.app"),
			"com.example.updater",
			"Updater",
		);
		write_minimal_bundle(
			&ide_app.join("Contents/SharedSupport/Reporter.app"),
			"com.example.reporter",
			"Reporter",
		);

		// 3. Explicit top-level symlink to a nested app (like Surge Dashboard) deduplicates cleanly.
		symlink(&instruments, apps_root.join("Instruments.app"))
			.expect("create top-level symlink to nested app");

		// 4. Explicit top-level symlink to a nested `LSUIElement` app must still be discovered.
		let promoted_agent = ide_app.join("Contents/Applications/PromotedAgent.app");
		write_bundle_with_flags(
			&promoted_agent,
			"com.example.promotedagent",
			"PromotedAgent",
			Some("<true/>"),
			None,
		);
		symlink(&promoted_agent, apps_root.join("PromotedAgent.app"))
			.expect("create top-level symlink to nested UI element");

		let records =
			discover_apps_in_for_languages(std::slice::from_ref(&apps_root), &["en-US".to_owned()]);
		let ids: HashSet<&str> = records.iter().map(|r| r.id.as_str()).collect();

		assert_eq!(records.len(), 5, "unexpected records: {records:?}");
		assert!(ids.contains("app:com.example.menubar"));
		assert!(ids.contains("app:com.example.devide"));
		assert!(ids.contains("app:com.example.instruments"));
		assert!(ids.contains("app:com.example.simulator"));
		assert!(ids.contains("app:com.example.promotedagent"));

		// Verify `skip_ui_element = true` (used for `/System/Library/CoreServices/Applications`).
		let core_dir = sandbox.join("CoreServicesApps");
		fs::create_dir_all(&core_dir).expect("create core apps dir");
		write_minimal_bundle(
			&core_dir.join("Keychain Access.app"),
			"com.example.keychain",
			"Keychain Access",
		);
		write_bundle_with_flags(
			&core_dir.join("About This Mac.app"),
			"com.example.about",
			"About This Mac",
			Some("<true/>"),
			None,
		);
		let core_records = discover_apps_in_with_options(
			std::slice::from_ref(&core_dir),
			&["en-US".to_owned()],
			ScanOptions {
				max_depth: 2,
				skip_ui_element: true,
				scan_nested: true,
			},
		);
		assert_eq!(
			core_records.len(),
			1,
			"unexpected core records: {core_records:?}"
		);
		assert_eq!(core_records[0].id, "app:com.example.keychain");

		let _ = fs::remove_dir_all(sandbox);
	}

	#[test]
	fn lproj_scan_handles_multibyte_utf8_resource_filenames_without_panicking() {
		assert_eq!(strip_lproj_suffix("zh-Hans.lproj"), Some("zh-Hans"));
		assert_eq!(strip_lproj_suffix("EN.LPROJ"), Some("EN"));
		assert_eq!(strip_lproj_suffix(".lproj"), None);
		assert_eq!(strip_lproj_suffix("应用图标.icns"), None);
		assert_eq!(strip_lproj_suffix("中文a.icns"), None);
		assert_eq!(strip_lproj_suffix("设置.png"), None);

		let nonce = SystemTime::now()
			.duration_since(UNIX_EPOCH)
			.expect("system clock after epoch")
			.as_nanos();
		let sandbox = std::env::temp_dir().join(format!(
			"ashley_utf8_resources_test_{}_{}",
			std::process::id(),
			nonce
		));
		let bundle = sandbox.join("Sample.app");
		write_minimal_bundle(&bundle, "com.example.utf8res", "Sample");
		let resources = bundle.join("Contents/Resources");
		fs::create_dir_all(resources.join("zh-Hans.lproj")).unwrap();
		fs::write(resources.join("应用图标.icns"), b"").unwrap();
		fs::write(resources.join("中文a.icns"), b"").unwrap();
		fs::write(resources.join("设置.png"), b"").unwrap();
		fs::write(
			resources.join("zh-Hans.lproj/InfoPlist.strings"),
			"\"CFBundleDisplayName\" = \"示例\";\n",
		)
		.unwrap();

		let record =
			inspect_app_bundle_for_languages(&bundle, &["zh-Hans-CN".to_owned()], false).unwrap();
		assert_eq!(record.title, "示例");

		let _ = discover_apps();

		let _ = fs::remove_dir_all(sandbox);
	}
}
