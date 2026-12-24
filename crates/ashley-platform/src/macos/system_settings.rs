//! macOS System Settings discovery (ExtensionKit `.appex` panes, curated deep
//! sub-page anchors, and third-party `.prefPane` bundles).
//!
//! Scans `/System/Library/ExtensionKit/Extensions`, System Settings' bundled
//! `GeneralSettings.appex`, and `/Library/PreferencePanes` / `~/Library/PreferencePanes`
//! to build bilingual [`IndexRecord`] items that jump directly via
//! `x-apple.systempreferences:` URLs or `.prefPane` bundle paths.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use ashley_core::{IndexRecord, ItemKind, ItemPayload};
use plist::Value;

use crate::macos::apps::{
	LOCALES, decode_strings_bytes, is_truthy_plist_flag, parse_strings_text, plist_string,
};

const SETTINGS_EXTENSION_POINT: &str = "com.apple.Settings.extension.ui";
const SYSTEM_EXTENSIONS_DIR: &str = "/System/Library/ExtensionKit/Extensions";
const SYSTEM_SETTINGS_PLUGINS_DIR: &str =
	"/System/Applications/System Settings.app/Contents/PlugIns";
const GENERAL_SETTINGS_BUNDLE_ID: &str = "com.apple.systempreferences.GeneralSettings";

/// Internal dynamic extensions that are not standalone navigable settings panes.
const SKIPPED_EXTENSION_IDS: &[&str] = &[
	"com.apple.FollowUpSettings.FollowUpSettingsExtension",
	"com.apple.HeadphoneSettings",
];

/// Curated bilingual aliases for top-level macOS System Settings panes covering
/// historical renames (such as `Apple ID`, `Profiles`, and `Do Not Disturb`)
/// and everyday search terms.
const CURATED_SETTING_ALIASES: &[(&str, &[&str])] = &[
	(
		"com.apple.systempreferences.AppleIDSettings",
		&["Apple ID", "iCloud"],
	),
	(
		"com.apple.Profiles-Settings.extension",
		&["Profiles", "描述文件", "MDM"],
	),
	(
		"com.apple.settings.PrivacySecurity.extension",
		&["Security & Privacy", "Permissions", "权限"],
	),
	(
		"com.apple.Focus-Settings.extension",
		&["Do Not Disturb", "DND", "勿扰模式"],
	),
	(
		"com.apple.Appearance-Settings.extension",
		&["Dark Mode", "Theme", "深色模式", "暗黑模式", "主题"],
	),
	(
		"com.apple.Sound-Settings.extension",
		&["Audio", "Volume", "音量", "音频"],
	),
	(
		"com.apple.Displays-Settings.extension",
		&[
			"Monitor",
			"Resolution",
			"Night Shift",
			"屏幕",
			"分辨率",
			"夜览",
		],
	),
	(
		"com.apple.wifi-settings-extension",
		&["WiFi", "WLAN", "无线网络", "无线局域网"],
	),
	(
		"com.apple.Wallpaper-Settings.extension",
		&["Desktop Picture", "Background", "壁纸"],
	),
	("com.apple.settings.Storage", &["Disk Space", "存储空间"]),
	("com.apple.Battery-Settings.extension", &["Power", "电源"]),
	(
		"com.apple.LoginItems-Settings.extension",
		&["Startup Items", "Autostart", "开机自启", "自启动"],
	),
	(
		"com.apple.ControlCenter-Settings.extension",
		&["Menu Bar", "菜单栏"],
	),
	(
		"com.apple.Touch-ID-Settings.extension",
		&["Fingerprint", "指纹"],
	),
	("com.apple.ScreenSaver-Settings.extension", &["屏保"]),
	(
		"com.apple.Software-Update-Settings.extension",
		&["System Update", "macOS Update", "系统更新"],
	),
	(
		"com.apple.Transfer-Reset-Settings.extension",
		&["Factory Reset", "恢复出厂设置", "抹掉所有内容"],
	),
	(
		"com.apple.Network-Settings.extension",
		&["Ethernet", "IP Address", "以太网"],
	),
	(
		"com.apple.Date-Time-Settings.extension",
		&["Time Zone", "时区"],
	),
	("com.apple.Desktop-Settings.extension", &["Dock", "程序坞"]),
	(
		"com.apple.SystemProfiler.AboutExtension",
		&["About This Mac"],
	),
];

fn curated_setting_aliases(bundle_id: &str) -> &'static [&'static str] {
	CURATED_SETTING_ALIASES
		.iter()
		.find(|(id, _)| id.eq_ignore_ascii_case(bundle_id))
		.map_or(&[], |(_, aliases)| *aliases)
}

/// Static descriptor for a high-value deep anchor inside a System Settings extension.
struct DeepSettingAnchor {
	parent_bundle_id: &'static str,
	anchor: &'static str,
	title: &'static str,
	subtitle: &'static str,
	aliases: &'static [&'static str],
}

/// Curated deep sub-pages verified against macOS System Settings `.searchTerms` anchors.
///
/// Each entry is emitted only when its parent `.appex` extension is present on the host,
/// inheriting the parent's native bundle icon.
const CURATED_DEEP_ANCHORS: &[DeepSettingAnchor] = &[
	// Privacy & Security
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.settings.PrivacySecurity.extension",
		anchor: "Privacy_Accessibility",
		title: "Accessibility Permissions",
		subtitle: "System Settings › Privacy & Security",
		aliases: &["辅助功能权限", "隐私 辅助功能", "輔助使用權限"],
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.settings.PrivacySecurity.extension",
		anchor: "Privacy_AllFiles",
		title: "Full Disk Access",
		subtitle: "System Settings › Privacy & Security",
		aliases: &["完全磁盘访问权限", "完全磁碟取用權"],
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.settings.PrivacySecurity.extension",
		anchor: "Privacy_ScreenCapture",
		title: "Screen & System Audio Recording",
		subtitle: "System Settings › Privacy & Security",
		aliases: &["录屏与系统录音", "屏幕录制", "螢幕錄製"],
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.settings.PrivacySecurity.extension",
		anchor: "Privacy_ListenEvent",
		title: "Input Monitoring",
		subtitle: "System Settings › Privacy & Security",
		aliases: &["输入监控", "輸入監控"],
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.settings.PrivacySecurity.extension",
		anchor: "Privacy_Automation",
		title: "Automation",
		subtitle: "System Settings › Privacy & Security",
		aliases: &["自动化", "自動化"],
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.settings.PrivacySecurity.extension",
		anchor: "Privacy_Camera",
		title: "Camera Privacy",
		subtitle: "System Settings › Privacy & Security",
		aliases: &["摄像头权限", "相机权限", "相機權限"],
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.settings.PrivacySecurity.extension",
		anchor: "Privacy_Microphone",
		title: "Microphone Privacy",
		subtitle: "System Settings › Privacy & Security",
		aliases: &["麦克风权限", "麥克風權限"],
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.settings.PrivacySecurity.extension",
		anchor: "Privacy_LocationServices",
		title: "Location Services",
		subtitle: "System Settings › Privacy & Security",
		aliases: &["定位服务", "定位服務"],
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.settings.PrivacySecurity.extension",
		anchor: "Privacy_FilesAndFolders",
		title: "Files & Folders",
		subtitle: "System Settings › Privacy & Security",
		aliases: &["文件和文件夹", "檔案和檔案夾"],
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.settings.PrivacySecurity.extension",
		anchor: "Privacy_Contacts",
		title: "Contacts Privacy",
		subtitle: "System Settings › Privacy & Security",
		aliases: &["通讯录权限", "聯絡人權限"],
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.settings.PrivacySecurity.extension",
		anchor: "Privacy_Photos",
		title: "Photos Privacy",
		subtitle: "System Settings › Privacy & Security",
		aliases: &["照片权限", "照片權限"],
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.settings.PrivacySecurity.extension",
		anchor: "Privacy_Bluetooth",
		title: "Bluetooth Privacy",
		subtitle: "System Settings › Privacy & Security",
		aliases: &["蓝牙权限", "藍牙權限"],
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.settings.PrivacySecurity.extension",
		anchor: "Privacy_DevTools",
		title: "Developer Tools",
		subtitle: "System Settings › Privacy & Security",
		aliases: &["开发者工具", "開發者工具"],
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.settings.PrivacySecurity.extension",
		anchor: "FileVault",
		title: "FileVault",
		subtitle: "System Settings › Privacy & Security",
		aliases: &["文件保险箱", "檔案保險箱"],
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.settings.PrivacySecurity.extension",
		anchor: "LockdownMode",
		title: "Lockdown Mode",
		subtitle: "System Settings › Privacy & Security",
		aliases: &["锁定模式", "鎖定模式"],
	},
	// Network
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.Network-Settings.extension",
		anchor: "Firewall",
		title: "Firewall",
		subtitle: "System Settings › Network",
		aliases: &["防火墙", "防火牆"],
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.Network-Settings.extension",
		anchor: "Proxies",
		title: "Proxies",
		subtitle: "System Settings › Network",
		aliases: &["代理", "网络代理", "代理伺服器"],
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.Network-Settings.extension",
		anchor: "DNS",
		title: "DNS",
		subtitle: "System Settings › Network",
		aliases: &["域名服务器"],
	},
	// Keyboard
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.Keyboard-Settings.extension",
		anchor: "Shortcuts",
		title: "Keyboard Shortcuts",
		subtitle: "System Settings › Keyboard",
		aliases: &["键盘快捷键", "鍵盤快速鍵"],
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.Keyboard-Settings.extension",
		anchor: "InputSources",
		title: "Input Sources",
		subtitle: "System Settings › Keyboard",
		aliases: &["输入法", "输入源", "輸入方式"],
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.Keyboard-Settings.extension",
		anchor: "TextReplacements",
		title: "Text Replacements",
		subtitle: "System Settings › Keyboard",
		aliases: &["自定义短语", "文本替换", "替代文字"],
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.Keyboard-Settings.extension",
		anchor: "Dictation",
		title: "Dictation",
		subtitle: "System Settings › Keyboard",
		aliases: &["听写", "聽寫"],
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.Keyboard-Settings.extension",
		anchor: "ModifierKeys",
		title: "Modifier Keys",
		subtitle: "System Settings › Keyboard",
		aliases: &["修饰键", "變更鍵"],
	},
	// Desktop & Dock
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.Desktop-Settings.extension",
		anchor: "HotCorners",
		title: "Hot Corners",
		subtitle: "System Settings › Desktop & Dock",
		aliases: &["触发角", "熱點"],
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.Desktop-Settings.extension",
		anchor: "MissionControl",
		title: "Mission Control",
		subtitle: "System Settings › Desktop & Dock",
		aliases: &["调度中心", "指揮中心"],
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.Desktop-Settings.extension",
		anchor: "StageManager",
		title: "Stage Manager",
		subtitle: "System Settings › Desktop & Dock",
		aliases: &["台前调度", "幕前調度"],
	},
	// Sharing
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.Sharing-Settings.extension",
		anchor: "Services_RemoteLogin",
		title: "Remote Login",
		subtitle: "System Settings › General › Sharing",
		aliases: &["远程登录", "遠端登入", "SSH"],
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.Sharing-Settings.extension",
		anchor: "Services_ScreenSharing",
		title: "Screen Sharing",
		subtitle: "System Settings › General › Sharing",
		aliases: &["屏幕共享", "螢幕共享"],
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.Sharing-Settings.extension",
		anchor: "Services_PersonalFileSharing",
		title: "File Sharing",
		subtitle: "System Settings › General › Sharing",
		aliases: &["文件共享", "檔案共享"],
	},
];

/// Standard third-party preference pane directories scanned by [`discover_system_settings`].
pub fn third_party_pref_pane_roots() -> Vec<PathBuf> {
	let mut roots = vec![PathBuf::from("/Library/PreferencePanes")];
	if let Ok(home) = std::env::var("HOME") {
		let user_panes = PathBuf::from(home).join("Library").join("PreferencePanes");
		if user_panes.is_dir() {
			roots.push(user_panes);
		}
	}
	roots
}

/// Discovers macOS System Settings panes (`.appex` extensions, curated deep
/// sub-page anchors, and third-party `.prefPane` bundles).
pub fn discover_system_settings() -> Vec<IndexRecord> {
	let extension_roots = [
		PathBuf::from(SYSTEM_EXTENSIONS_DIR),
		PathBuf::from(SYSTEM_SETTINGS_PLUGINS_DIR),
	];
	discover_system_settings_in(&extension_roots, &third_party_pref_pane_roots())
}

/// Discovers System Settings records from explicit extension and preference-pane directories.
pub fn discover_system_settings_in(
	extension_roots: &[PathBuf],
	pref_pane_roots: &[PathBuf],
) -> Vec<IndexRecord> {
	let mut parsed_extensions: Vec<ParsedExtension> = Vec::new();
	let mut seen_bundle_ids: HashSet<String> = HashSet::new();
	let mut general_hosted_ids: HashSet<String> = HashSet::new();

	for root in extension_roots {
		let Ok(entries) = fs::read_dir(root) else {
			continue;
		};
		for entry in entries.flatten() {
			let path = entry.path();
			let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
				continue;
			};
			if name.starts_with('.') || !name.ends_with(".appex") || !path.is_dir() {
				continue;
			}
			let Some(parsed) = inspect_settings_extension(&path) else {
				continue;
			};
			if parsed.bundle_id == GENERAL_SETTINGS_BUNDLE_ID {
				general_hosted_ids.extend(parsed.hosted_bundles.iter().cloned());
			}
			if seen_bundle_ids.insert(parsed.bundle_id.clone()) {
				parsed_extensions.push(parsed);
			}
		}
	}

	let mut records = Vec::new();
	let mut extension_icons: HashMap<String, String> = HashMap::new();

	for ext in parsed_extensions {
		let subtitle = if general_hosted_ids.contains(&ext.bundle_id) {
			"System Settings › General"
		} else {
			"System Settings"
		};
		let icon_key = format!("file:{}", ext.bundle_path);
		extension_icons.insert(ext.bundle_id.clone(), icon_key.clone());

		records.push(IndexRecord {
			id: format!("setting:{}", ext.bundle_id),
			kind: ItemKind::SystemSetting,
			title: ext.title,
			subtitle: Some(subtitle.into()),
			aliases: ext.aliases,
			icon_key,
			payload: ItemPayload::SystemSetting {
				url: Some(format!("x-apple.systempreferences:{}", ext.bundle_id)),
				path: None,
			},
		});
	}

	for deep in CURATED_DEEP_ANCHORS {
		let Some(icon_key) = extension_icons.get(deep.parent_bundle_id) else {
			continue;
		};
		records.push(IndexRecord {
			id: format!("setting:{}?{}", deep.parent_bundle_id, deep.anchor),
			kind: ItemKind::SystemSetting,
			title: deep.title.into(),
			subtitle: Some(deep.subtitle.into()),
			aliases: deep.aliases.iter().map(|s| (*s).to_owned()).collect(),
			icon_key: icon_key.clone(),
			payload: ItemPayload::SystemSetting {
				url: Some(format!(
					"x-apple.systempreferences:{}?{}",
					deep.parent_bundle_id, deep.anchor
				)),
				path: None,
			},
		});
	}

	let mut seen_pref_ids: HashSet<String> = HashSet::new();
	for root in pref_pane_roots {
		let Ok(entries) = fs::read_dir(root) else {
			continue;
		};
		for entry in entries.flatten() {
			let path = entry.path();
			let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
				continue;
			};
			if name.starts_with('.') || !name.ends_with(".prefPane") || !path.is_dir() {
				continue;
			}
			if let Some(record) = inspect_pref_pane(&path)
				&& seen_pref_ids.insert(record.id.clone())
			{
				records.push(record);
			}
		}
	}

	records.sort_by(|a, b| a.title.cmp(&b.title).then_with(|| a.id.cmp(&b.id)));
	records
}

struct ParsedExtension {
	bundle_id: String,
	bundle_path: String,
	title: String,
	aliases: Vec<String>,
	hosted_bundles: Vec<String>,
}

/// Inspects a single `com.apple.Settings.extension.ui` `.appex` bundle.
fn inspect_settings_extension(bundle_path: &Path) -> Option<ParsedExtension> {
	let contents_dir = bundle_path.join("Contents");
	let info = Value::from_file(contents_dir.join("Info.plist")).ok()?;
	let dict = info.as_dictionary()?;

	let ex_attrs = dict.get("EXAppExtensionAttributes")?.as_dictionary()?;
	if ex_attrs
		.get("EXExtensionPointIdentifier")
		.and_then(Value::as_string)
		!= Some(SETTINGS_EXTENSION_POINT)
	{
		return None;
	}

	let settings_attrs = ex_attrs
		.get("SettingsExtensionAttributes")
		.and_then(Value::as_dictionary)?;
	if !is_truthy_plist_flag(settings_attrs.get("allowsXAppleSystemPreferencesURLScheme")) {
		return None;
	}

	let bundle_id = plist_string(dict, "CFBundleIdentifier")?;
	if SKIPPED_EXTENSION_IDS.contains(&bundle_id.as_str()) {
		return None;
	}

	let resources_dir = contents_dir.join("Resources");
	let info_localized = collect_info_plist_localized_names(&resources_dir);
	let localizable_table = load_loctable(&resources_dir.join("Localizable.loctable"));

	let mut alt_localized: Vec<(String, String)> = Vec::new();
	if let Some(alt_name) = plist_string(settings_attrs, "alt_name") {
		collect_localized_key_values(&localizable_table, &alt_name, &mut alt_localized);
	}

	let mut repr_localized: Vec<(String, String)> = Vec::new();
	let mut battery_english: Option<String> = None;
	if let Some(reprs) = settings_attrs
		.get("representations")
		.and_then(Value::as_array)
	{
		for repr in reprs {
			let Some(repr_dict) = repr.as_dictionary() else {
				continue;
			};
			let Some(sidebar_key) = plist_string(repr_dict, "sidebar-name") else {
				continue;
			};
			let before_len = repr_localized.len();
			collect_localized_key_values(&localizable_table, &sidebar_key, &mut repr_localized);
			if sidebar_key == "BATTERY_PREF_TITLE"
				&& let Some((_, en)) = repr_localized[before_len..]
					.iter()
					.find(|(loc, _)| is_english_locale(loc))
			{
				battery_english = Some(en.clone());
			}
		}
	}

	let info_display_name = plist_string(dict, "CFBundleDisplayName").map(|s| normalize_name(&s));
	let info_name = plist_string(dict, "CFBundleName").map(|s| normalize_name(&s));
	let stem = bundle_path
		.file_stem()
		.and_then(|s| s.to_str())
		.map(normalize_name)
		.filter(|s| !s.is_empty())?;

	let alt_english = find_english_name(&alt_localized);
	let info_english = find_english_name(&info_localized);
	let repr_english = battery_english.or_else(|| find_english_name(&repr_localized));

	// Prefer the sidebar `alt_name` (for example, `Login Items & Extensions`), then
	// localized English `InfoPlist` display name, then polymorphic representation
	// labels (`Battery`), falling back to raw `Info.plist` display name / stem.
	let title = alt_english
		.or(info_english)
		.or(repr_english)
		.or_else(|| info_display_name.clone())
		.or_else(|| info_name.clone())
		.unwrap_or(stem);

	let mut aliases: Vec<String> = Vec::new();
	let mut push_alias = |candidate: &str| {
		let normalized = normalize_name(candidate);
		if normalized.is_empty() || normalized.eq_ignore_ascii_case(&title) {
			return;
		}
		if !aliases.iter().any(|a| a.eq_ignore_ascii_case(&normalized)) {
			aliases.push(normalized);
		}
	};

	for (_, name) in &alt_localized {
		push_alias(name);
	}
	for (_, name) in &info_localized {
		push_alias(name);
	}
	for (_, name) in &repr_localized {
		push_alias(name);
	}
	for &alias in curated_setting_aliases(&bundle_id) {
		push_alias(alias);
	}

	let hosted_bundles = settings_attrs
		.get("hosted_bundles")
		.and_then(Value::as_array)
		.map(|arr| {
			arr
				.iter()
				.filter_map(Value::as_string)
				.map(str::trim)
				.filter(|s| !s.is_empty())
				.map(str::to_owned)
				.collect()
		})
		.unwrap_or_default();

	Some(ParsedExtension {
		bundle_id,
		bundle_path: bundle_path.to_string_lossy().into_owned(),
		title,
		aliases,
		hosted_bundles,
	})
}

/// Inspects a third-party `.prefPane` bundle (for example, in `/Library/PreferencePanes`).
pub fn inspect_pref_pane(bundle_path: &Path) -> Option<IndexRecord> {
	let contents_dir = bundle_path.join("Contents");
	let info = Value::from_file(contents_dir.join("Info.plist")).ok()?;
	let dict = info.as_dictionary()?;

	let stem = bundle_path
		.file_stem()
		.and_then(|s| s.to_str())
		.map(normalize_name)
		.filter(|s| !s.is_empty())?;

	let bundle_id = plist_string(dict, "CFBundleIdentifier");
	let pref_label = plist_string(dict, "NSPrefPaneIconLabel").map(|s| normalize_name(&s));
	let info_display_name = plist_string(dict, "CFBundleDisplayName").map(|s| normalize_name(&s));
	let info_name = plist_string(dict, "CFBundleName").map(|s| normalize_name(&s));

	let resources_dir = contents_dir.join("Resources");
	let localized = collect_info_plist_localized_names(&resources_dir);
	let english_localized = find_english_name(&localized);

	let title = english_localized
		.or_else(|| pref_label.clone())
		.or_else(|| info_display_name.clone())
		.or_else(|| info_name.clone())
		.unwrap_or_else(|| stem.clone());

	let mut aliases: Vec<String> = Vec::new();
	let mut push_alias = |candidate: &str| {
		let normalized = normalize_name(candidate);
		if normalized.is_empty() || normalized.eq_ignore_ascii_case(&title) {
			return;
		}
		if !aliases.iter().any(|a| a.eq_ignore_ascii_case(&normalized)) {
			aliases.push(normalized);
		}
	};

	if let Some(label) = &pref_label {
		push_alias(label);
	}
	if let Some(name) = &info_display_name {
		push_alias(name);
	}
	if let Some(name) = &info_name {
		push_alias(name);
	}
	push_alias(&stem);
	for (_, name) in &localized {
		push_alias(name);
	}

	let path_string = bundle_path.to_string_lossy().into_owned();
	let id = match &bundle_id {
		Some(bid) => format!("setting:prefpane:{bid}"),
		None => format!("setting:prefpane:{path_string}"),
	};

	Some(IndexRecord {
		id,
		kind: ItemKind::SystemSetting,
		title,
		subtitle: Some("System Settings".into()),
		aliases,
		icon_key: format!("file:{path_string}"),
		payload: ItemPayload::SystemSetting {
			url: None,
			path: Some(path_string),
		},
	})
}

fn collect_info_plist_localized_names(resources_dir: &Path) -> Vec<(String, String)> {
	let mut out = Vec::new();

	// 1. Modern macOS `InfoPlist.loctable`.
	if let Some(root) = load_loctable(&resources_dir.join("InfoPlist.loctable")) {
		for &locale in LOCALES {
			if let Some(Value::Dictionary(entry)) = root.get(locale)
				&& let Some(name) = pick_localized_display_name(entry)
			{
				out.push((locale.to_owned(), name));
			}
		}
	}

	// 2. Classic `<locale>.lproj/InfoPlist.strings`.
	for &locale in LOCALES {
		let strings_path = resources_dir
			.join(format!("{locale}.lproj"))
			.join("InfoPlist.strings");
		if !strings_path.is_file() {
			continue;
		}
		if let Ok(Value::Dictionary(entry)) = Value::from_file(&strings_path) {
			if let Some(name) = pick_localized_display_name(&entry) {
				out.push((locale.to_owned(), name));
			}
		} else if let Ok(bytes) = fs::read(&strings_path) {
			let text = decode_strings_bytes(&bytes);
			let pairs = parse_strings_text(&text);
			for key in ["NSPrefPaneIconLabel", "CFBundleDisplayName", "CFBundleName"] {
				if let Some((_, value)) = pairs.iter().find(|(k, _)| k == key) {
					let normalized = normalize_name(value);
					if !normalized.is_empty() && !looks_like_internal_name(&normalized) {
						out.push((locale.to_owned(), normalized));
						break;
					}
				}
			}
		}
	}

	out
}

/// Selects the highest-priority human-readable name from one locale dictionary,
/// avoiding raw target names stored in `CFBundleName` when `CFBundleDisplayName` exists.
fn pick_localized_display_name(entry: &plist::Dictionary) -> Option<String> {
	for key in ["NSPrefPaneIconLabel", "CFBundleDisplayName", "CFBundleName"] {
		if let Some(name) = plist_string(entry, key) {
			let normalized = normalize_name(&name);
			if !normalized.is_empty() && !looks_like_internal_name(&normalized) {
				return Some(normalized);
			}
		}
	}
	None
}

fn load_loctable(path: &Path) -> Option<plist::Dictionary> {
	if !path.is_file() {
		return None;
	}
	match Value::from_file(path).ok()? {
		Value::Dictionary(dict) => Some(dict),
		_ => None,
	}
}

fn collect_localized_key_values(
	loctable: &Option<plist::Dictionary>,
	key: &str,
	out: &mut Vec<(String, String)>,
) {
	let mut found_english = false;
	if let Some(root) = loctable {
		for &locale in LOCALES {
			if let Some(Value::Dictionary(entry)) = root.get(locale)
				&& let Some(val) = plist_string(entry, key)
			{
				let normalized = normalize_name(&val);
				if !normalized.is_empty() {
					if is_english_locale(locale) {
						found_english = true;
					}
					out.push((locale.to_owned(), normalized));
				}
			}
		}
	}

	// If the key itself is already a human-readable English label (such as
	// `Login Items & Extensions` or `Login Password`) and had no English table entry,
	// keep it as the English candidate.
	if !found_english && !looks_like_resource_key(key) {
		let normalized = normalize_name(key);
		if !normalized.is_empty() {
			out.push(("en".into(), normalized));
		}
	}
}

fn is_english_locale(locale: &str) -> bool {
	matches!(locale, "en" | "en_US" | "Base")
}

fn find_english_name(entries: &[(String, String)]) -> Option<String> {
	entries
		.iter()
		.find(|(loc, _)| is_english_locale(loc))
		.map(|(_, name)| name.clone())
}

/// Normalizes typographic hyphens/spaces (such as U+2011 in `Wi‑Fi` and U+00A0
/// in `Apple Pay`) and collapses embedded newlines from legacy `.prefPane` labels.
fn normalize_name(raw: &str) -> String {
	let mut out = String::with_capacity(raw.len());
	let mut prev_space = true;
	for ch in raw.chars() {
		match ch {
			'\u{2010}' | '\u{2011}' | '\u{2012}' | '\u{2013}' => {
				out.push('-');
				prev_space = false;
			}
			'\u{00A0}' | '\u{202F}' | '\n' | '\r' | '\t' | ' ' => {
				if !prev_space {
					out.push(' ');
					prev_space = true;
				}
			}
			other => {
				out.push(other);
				prev_space = false;
			}
		}
	}
	if out.ends_with(' ') {
		out.pop();
	}
	out
}

/// Filters internal target names (for example, `GeneralSettings`, `MouseExtension`)
/// out of localized `CFBundleName` entries so search aliases stay human-readable.
fn looks_like_internal_name(name: &str) -> bool {
	if name.contains(' ') {
		return false;
	}
	name.ends_with("Extension")
		|| name.ends_with("Settings")
		|| name.ends_with("PrefPane")
		|| name.contains('_')
}

/// Detects ALL_CAPS localization keys such as `BATTERY_PREF_TITLE`.
fn looks_like_resource_key(key: &str) -> bool {
	key.contains('_')
		&& key
			.chars()
			.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn normalizes_typographic_hyphens_and_spaces() {
		assert_eq!(normalize_name("Wi\u{2011}Fi"), "Wi-Fi");
		assert_eq!(
			normalize_name("Wallet & Apple\u{00A0}Pay"),
			"Wallet & Apple Pay"
		);
		assert_eq!(normalize_name("Date &\nTime"), "Date & Time");
	}

	#[test]
	fn discovers_real_macos_system_settings_with_bilingual_aliases_and_anchors() {
		if !Path::new(SYSTEM_EXTENSIONS_DIR).is_dir() {
			return;
		}
		let records = discover_system_settings();
		assert!(
			records.len() >= 40,
			"expected at least 40 system settings items, found {}",
			records.len()
		);

		let mouse = records
			.iter()
			.find(|r| r.id == "setting:com.apple.Mouse-Settings.extension")
			.expect("Mouse settings extension should be discovered");
		assert_eq!(mouse.title, "Mouse");
		assert_eq!(mouse.subtitle.as_deref(), Some("System Settings"));
		assert!(
			mouse.aliases.iter().any(|a| a == "鼠标"),
			"expected 鼠标 in {:?}",
			mouse.aliases
		);
		assert_eq!(
			mouse.payload,
			ItemPayload::SystemSetting {
				url: Some("x-apple.systempreferences:com.apple.Mouse-Settings.extension".into()),
				path: None,
			}
		);

		let wifi = records
			.iter()
			.find(|r| r.id == "setting:com.apple.wifi-settings-extension")
			.expect("Wi-Fi extension should be discovered");
		assert_eq!(wifi.title, "Wi-Fi");
		assert!(
			wifi.aliases.iter().any(|a| a == "WiFi"),
			"expected curated alias WiFi in {:?}",
			wifi.aliases
		);

		let apple_account = records
			.iter()
			.find(|r| r.id == "setting:com.apple.systempreferences.AppleIDSettings")
			.expect("Apple Account extension should be discovered");
		for expected in ["Apple ID", "iCloud"] {
			assert!(
				apple_account.aliases.iter().any(|a| a == expected),
				"expected curated alias {expected:?} in {:?}",
				apple_account.aliases
			);
		}

		let appearance = records
			.iter()
			.find(|r| r.id == "setting:com.apple.Appearance-Settings.extension")
			.expect("Appearance extension should be discovered");
		for expected in ["Dark Mode", "深色模式"] {
			assert!(
				appearance.aliases.iter().any(|a| a == expected),
				"expected curated alias {expected:?} in {:?}",
				appearance.aliases
			);
		}

		let battery = records
			.iter()
			.find(|r| r.id == "setting:com.apple.Battery-Settings.extension")
			.expect("Battery/Energy extension should be discovered");
		assert_eq!(battery.title, "Battery");
		assert!(
			battery.aliases.iter().any(|a| a == "电池"),
			"expected 电池 in {:?}",
			battery.aliases
		);
		assert!(
			battery.aliases.iter().any(|a| a == "Energy"),
			"expected Energy in {:?}",
			battery.aliases
		);

		let software_update = records
			.iter()
			.find(|r| r.id == "setting:com.apple.Software-Update-Settings.extension")
			.expect("Software Update should be discovered");
		assert_eq!(software_update.title, "Software Update");
		assert_eq!(
			software_update.subtitle.as_deref(),
			Some("System Settings › General")
		);

		let full_disk = records
			.iter()
			.find(|r| r.id == "setting:com.apple.settings.PrivacySecurity.extension?Privacy_AllFiles")
			.expect("Full Disk Access deep anchor should be emitted");
		assert_eq!(full_disk.title, "Full Disk Access");
		assert_eq!(
			full_disk.subtitle.as_deref(),
			Some("System Settings › Privacy & Security")
		);
		assert!(full_disk.aliases.iter().any(|a| a == "完全磁盘访问权限"));

		// Internal dynamic extensions must be excluded.
		assert!(
			!records
				.iter()
				.any(|r| r.id.contains("FollowUpSettingsExtension") || r.id.contains("HeadphoneSettings"))
		);

		let login_items = records
			.iter()
			.find(|r| r.id == "setting:com.apple.LoginItems-Settings.extension")
			.expect("Login Items extension should be discovered");
		assert_eq!(login_items.title, "Login Items & Extensions");
		assert!(
			login_items.aliases.iter().any(|a| a == "登录项与扩展"),
			"expected 登录项与扩展 in {:?}",
			login_items.aliases
		);
		assert!(
			!login_items.aliases.iter().any(|a| a == "LoginItems"),
			"raw CFBundleName LoginItems should not leak into aliases: {:?}",
			login_items.aliases
		);

		// No discovered pane should expose raw internal extension target names as its title.
		for record in &records {
			assert!(
				!looks_like_internal_name(&record.title),
				"unexpected internal title {:?} for {}",
				record.title,
				record.id
			);
		}
	}
}
