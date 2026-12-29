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

use ashley_core::{IndexRecord, ItemKind, ItemPayload, LocalizedAliases, LocalizedTitle};
use plist::Value;

use crate::macos::apps::{
	ENGLISH_LOCALES, LocaleQuery, decode_strings_bytes, is_truthy_plist_flag,
	language_matches_dev_region, normalize_dev_region, normalize_locale_key, parse_strings_text,
	plist_string, strip_lproj_suffix, system_preferred_languages,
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
const CURATED_SETTING_ALIASES: &[(&str, LocalizedAliases)] = &[
	(
		"com.apple.systempreferences.AppleIDSettings",
		LocalizedAliases {
			en: &["Apple ID", "iCloud"],
			zh_hans: &[],
			zh_hant: &[],
		},
	),
	(
		"com.apple.Profiles-Settings.extension",
		LocalizedAliases {
			en: &["Profiles", "MDM"],
			zh_hans: &["描述文件"],
			zh_hant: &["描述檔"],
		},
	),
	(
		"com.apple.settings.PrivacySecurity.extension",
		LocalizedAliases {
			en: &["Security & Privacy", "Permissions"],
			zh_hans: &["权限"],
			zh_hant: &["權限"],
		},
	),
	(
		"com.apple.Focus-Settings.extension",
		LocalizedAliases {
			en: &["Do Not Disturb", "DND"],
			zh_hans: &["勿扰模式"],
			zh_hant: &["勿擾模式"],
		},
	),
	(
		"com.apple.Appearance-Settings.extension",
		LocalizedAliases {
			en: &["Dark Mode", "Theme"],
			zh_hans: &["深色模式", "暗黑模式", "主题"],
			zh_hant: &["深色模式", "暗黑模式", "主題"],
		},
	),
	(
		"com.apple.Sound-Settings.extension",
		LocalizedAliases {
			en: &["Audio", "Volume"],
			zh_hans: &["音量", "音频"],
			zh_hant: &["音量", "音訊"],
		},
	),
	(
		"com.apple.Displays-Settings.extension",
		LocalizedAliases {
			en: &["Monitor", "Resolution", "Night Shift"],
			zh_hans: &["屏幕", "分辨率", "夜览"],
			zh_hant: &["螢幕", "解析度", "夜覽"],
		},
	),
	(
		"com.apple.wifi-settings-extension",
		LocalizedAliases {
			en: &["WiFi", "WLAN"],
			zh_hans: &["无线网络", "无线局域网"],
			zh_hant: &["無線網路", "無線網絡"],
		},
	),
	(
		"com.apple.Wallpaper-Settings.extension",
		LocalizedAliases {
			en: &["Desktop Picture", "Background"],
			zh_hans: &["壁纸"],
			zh_hant: &["桌布", "背景圖片"],
		},
	),
	(
		"com.apple.settings.Storage",
		LocalizedAliases {
			en: &["Disk Space"],
			zh_hans: &["存储空间"],
			zh_hant: &["儲存空間"],
		},
	),
	(
		"com.apple.Battery-Settings.extension",
		LocalizedAliases {
			en: &["Power"],
			zh_hans: &["电源"],
			zh_hant: &["電源"],
		},
	),
	(
		"com.apple.LoginItems-Settings.extension",
		LocalizedAliases {
			en: &["Startup Items", "Autostart"],
			zh_hans: &["开机自启", "自启动"],
			zh_hant: &["開機自動啟動", "登入項目"],
		},
	),
	(
		"com.apple.ControlCenter-Settings.extension",
		LocalizedAliases {
			en: &["Menu Bar"],
			zh_hans: &["菜单栏"],
			zh_hant: &["選單列"],
		},
	),
	(
		"com.apple.Touch-ID-Settings.extension",
		LocalizedAliases {
			en: &["Fingerprint"],
			zh_hans: &["指纹"],
			zh_hant: &["指紋"],
		},
	),
	(
		"com.apple.ScreenSaver-Settings.extension",
		LocalizedAliases {
			en: &[],
			zh_hans: &["屏保"],
			zh_hant: &["螢幕保護程式"],
		},
	),
	(
		"com.apple.Software-Update-Settings.extension",
		LocalizedAliases {
			en: &["System Update", "macOS Update"],
			zh_hans: &["系统更新"],
			zh_hant: &["系統更新"],
		},
	),
	(
		"com.apple.Transfer-Reset-Settings.extension",
		LocalizedAliases {
			en: &["Factory Reset"],
			zh_hans: &["恢复出厂设置", "抹掉所有内容"],
			zh_hant: &["回復原廠設定", "清除所有內容"],
		},
	),
	(
		"com.apple.Network-Settings.extension",
		LocalizedAliases {
			en: &["Ethernet", "IP Address"],
			zh_hans: &["以太网"],
			zh_hant: &["乙太網路"],
		},
	),
	(
		"com.apple.Date-Time-Settings.extension",
		LocalizedAliases {
			en: &["Time Zone"],
			zh_hans: &["时区"],
			zh_hant: &["時區"],
		},
	),
	(
		"com.apple.Desktop-Settings.extension",
		LocalizedAliases {
			en: &["Dock"],
			zh_hans: &["程序坞"],
			zh_hant: &[],
		},
	),
	(
		"com.apple.SystemProfiler.AboutExtension",
		LocalizedAliases {
			en: &["About This Mac"],
			zh_hans: &["关于本机"],
			zh_hant: &["關於這台 Mac"],
		},
	),
];

fn curated_setting_aliases(bundle_id: &str) -> LocalizedAliases {
	CURATED_SETTING_ALIASES
		.iter()
		.find(|(id, _)| id.eq_ignore_ascii_case(bundle_id))
		.map_or(LocalizedAliases::default(), |(_, aliases)| *aliases)
}

/// Static descriptor for a high-value deep anchor inside a System Settings extension.
struct DeepSettingAnchor {
	parent_bundle_id: &'static str,
	anchor: &'static str,
	title: LocalizedTitle,
	subtitle: &'static str,
	aliases: LocalizedAliases,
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
		title: LocalizedTitle {
			en: "Accessibility Permissions",
			zh_hans: "辅助功能权限",
			zh_hant: "輔助使用權限",
		},
		subtitle: "System Settings › Privacy & Security",
		aliases: LocalizedAliases {
			en: &[],
			zh_hans: &["隐私 辅助功能"],
			zh_hant: &["隱私權 輔助使用"],
		},
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.settings.PrivacySecurity.extension",
		anchor: "Privacy_AllFiles",
		title: LocalizedTitle {
			en: "Full Disk Access",
			zh_hans: "完全磁盘访问权限",
			zh_hant: "完全磁碟取用權",
		},
		subtitle: "System Settings › Privacy & Security",
		aliases: LocalizedAliases {
			en: &[],
			zh_hans: &[],
			zh_hant: &[],
		},
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.settings.PrivacySecurity.extension",
		anchor: "Privacy_ScreenCapture",
		title: LocalizedTitle {
			en: "Screen & System Audio Recording",
			zh_hans: "录屏与系统录音",
			zh_hant: "螢幕與系統音訊錄製",
		},
		subtitle: "System Settings › Privacy & Security",
		aliases: LocalizedAliases {
			en: &[],
			zh_hans: &["屏幕录制"],
			zh_hant: &["螢幕錄製"],
		},
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.settings.PrivacySecurity.extension",
		anchor: "Privacy_ListenEvent",
		title: LocalizedTitle {
			en: "Input Monitoring",
			zh_hans: "输入监控",
			zh_hant: "輸入監控",
		},
		subtitle: "System Settings › Privacy & Security",
		aliases: LocalizedAliases {
			en: &[],
			zh_hans: &[],
			zh_hant: &[],
		},
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.settings.PrivacySecurity.extension",
		anchor: "Privacy_Automation",
		title: LocalizedTitle {
			en: "Automation",
			zh_hans: "自动化",
			zh_hant: "自動化",
		},
		subtitle: "System Settings › Privacy & Security",
		aliases: LocalizedAliases {
			en: &[],
			zh_hans: &[],
			zh_hant: &[],
		},
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.settings.PrivacySecurity.extension",
		anchor: "Privacy_Camera",
		title: LocalizedTitle {
			en: "Camera Privacy",
			zh_hans: "相机权限",
			zh_hant: "相機權限",
		},
		subtitle: "System Settings › Privacy & Security",
		aliases: LocalizedAliases {
			en: &[],
			zh_hans: &["摄像头权限"],
			zh_hant: &[],
		},
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.settings.PrivacySecurity.extension",
		anchor: "Privacy_Microphone",
		title: LocalizedTitle {
			en: "Microphone Privacy",
			zh_hans: "麦克风权限",
			zh_hant: "麥克風權限",
		},
		subtitle: "System Settings › Privacy & Security",
		aliases: LocalizedAliases {
			en: &[],
			zh_hans: &[],
			zh_hant: &[],
		},
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.settings.PrivacySecurity.extension",
		anchor: "Privacy_LocationServices",
		title: LocalizedTitle {
			en: "Location Services",
			zh_hans: "定位服务",
			zh_hant: "定位服務",
		},
		subtitle: "System Settings › Privacy & Security",
		aliases: LocalizedAliases {
			en: &[],
			zh_hans: &[],
			zh_hant: &[],
		},
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.settings.PrivacySecurity.extension",
		anchor: "Privacy_FilesAndFolders",
		title: LocalizedTitle {
			en: "Files & Folders",
			zh_hans: "文件和文件夹",
			zh_hant: "檔案和檔案夾",
		},
		subtitle: "System Settings › Privacy & Security",
		aliases: LocalizedAliases {
			en: &[],
			zh_hans: &[],
			zh_hant: &[],
		},
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.settings.PrivacySecurity.extension",
		anchor: "Privacy_Contacts",
		title: LocalizedTitle {
			en: "Contacts Privacy",
			zh_hans: "通讯录权限",
			zh_hant: "聯絡人權限",
		},
		subtitle: "System Settings › Privacy & Security",
		aliases: LocalizedAliases {
			en: &[],
			zh_hans: &[],
			zh_hant: &[],
		},
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.settings.PrivacySecurity.extension",
		anchor: "Privacy_Photos",
		title: LocalizedTitle {
			en: "Photos Privacy",
			zh_hans: "照片权限",
			zh_hant: "照片權限",
		},
		subtitle: "System Settings › Privacy & Security",
		aliases: LocalizedAliases {
			en: &[],
			zh_hans: &[],
			zh_hant: &[],
		},
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.settings.PrivacySecurity.extension",
		anchor: "Privacy_Bluetooth",
		title: LocalizedTitle {
			en: "Bluetooth Privacy",
			zh_hans: "蓝牙权限",
			zh_hant: "藍牙權限",
		},
		subtitle: "System Settings › Privacy & Security",
		aliases: LocalizedAliases {
			en: &[],
			zh_hans: &[],
			zh_hant: &[],
		},
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.settings.PrivacySecurity.extension",
		anchor: "Privacy_DevTools",
		title: LocalizedTitle {
			en: "Developer Tools",
			zh_hans: "开发者工具",
			zh_hant: "開發者工具",
		},
		subtitle: "System Settings › Privacy & Security",
		aliases: LocalizedAliases {
			en: &[],
			zh_hans: &[],
			zh_hant: &[],
		},
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.settings.PrivacySecurity.extension",
		anchor: "FileVault",
		title: LocalizedTitle {
			en: "FileVault",
			zh_hans: "文件保险箱",
			zh_hant: "檔案保險箱",
		},
		subtitle: "System Settings › Privacy & Security",
		aliases: LocalizedAliases {
			en: &[],
			zh_hans: &[],
			zh_hant: &[],
		},
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.settings.PrivacySecurity.extension",
		anchor: "LockdownMode",
		title: LocalizedTitle {
			en: "Lockdown Mode",
			zh_hans: "锁定模式",
			zh_hant: "鎖定模式",
		},
		subtitle: "System Settings › Privacy & Security",
		aliases: LocalizedAliases {
			en: &[],
			zh_hans: &[],
			zh_hant: &[],
		},
	},
	// Network
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.Network-Settings.extension",
		anchor: "Firewall",
		title: LocalizedTitle {
			en: "Firewall",
			zh_hans: "防火墙",
			zh_hant: "防火牆",
		},
		subtitle: "System Settings › Network",
		aliases: LocalizedAliases {
			en: &[],
			zh_hans: &[],
			zh_hant: &[],
		},
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.Network-Settings.extension",
		anchor: "Proxies",
		title: LocalizedTitle {
			en: "Proxies",
			zh_hans: "代理",
			zh_hant: "代理伺服器",
		},
		subtitle: "System Settings › Network",
		aliases: LocalizedAliases {
			en: &[],
			zh_hans: &["网络代理"],
			zh_hant: &["網路代理"],
		},
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.Network-Settings.extension",
		anchor: "DNS",
		title: LocalizedTitle {
			en: "DNS",
			zh_hans: "DNS",
			zh_hant: "DNS",
		},
		subtitle: "System Settings › Network",
		aliases: LocalizedAliases {
			en: &[],
			zh_hans: &["域名服务器"],
			zh_hant: &["網域名稱伺服器"],
		},
	},
	// Keyboard
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.Keyboard-Settings.extension",
		anchor: "Shortcuts",
		title: LocalizedTitle {
			en: "Keyboard Shortcuts",
			zh_hans: "键盘快捷键",
			zh_hant: "鍵盤快速鍵",
		},
		subtitle: "System Settings › Keyboard",
		aliases: LocalizedAliases {
			en: &[],
			zh_hans: &[],
			zh_hant: &[],
		},
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.Keyboard-Settings.extension",
		anchor: "InputSources",
		title: LocalizedTitle {
			en: "Input Sources",
			zh_hans: "输入法",
			zh_hant: "輸入方式",
		},
		subtitle: "System Settings › Keyboard",
		aliases: LocalizedAliases {
			en: &[],
			zh_hans: &["输入源"],
			zh_hant: &["輸入法"],
		},
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.Keyboard-Settings.extension",
		anchor: "TextReplacements",
		title: LocalizedTitle {
			en: "Text Replacements",
			zh_hans: "自定义短语",
			zh_hant: "替代文字",
		},
		subtitle: "System Settings › Keyboard",
		aliases: LocalizedAliases {
			en: &[],
			zh_hans: &["文本替换"],
			zh_hant: &[],
		},
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.Keyboard-Settings.extension",
		anchor: "Dictation",
		title: LocalizedTitle {
			en: "Dictation",
			zh_hans: "听写",
			zh_hant: "聽寫",
		},
		subtitle: "System Settings › Keyboard",
		aliases: LocalizedAliases {
			en: &[],
			zh_hans: &[],
			zh_hant: &[],
		},
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.Keyboard-Settings.extension",
		anchor: "ModifierKeys",
		title: LocalizedTitle {
			en: "Modifier Keys",
			zh_hans: "修饰键",
			zh_hant: "變更鍵",
		},
		subtitle: "System Settings › Keyboard",
		aliases: LocalizedAliases {
			en: &[],
			zh_hans: &[],
			zh_hant: &[],
		},
	},
	// Desktop & Dock
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.Desktop-Settings.extension",
		anchor: "HotCorners",
		title: LocalizedTitle {
			en: "Hot Corners",
			zh_hans: "触发角",
			zh_hant: "熱點",
		},
		subtitle: "System Settings › Desktop & Dock",
		aliases: LocalizedAliases {
			en: &[],
			zh_hans: &[],
			zh_hant: &[],
		},
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.Desktop-Settings.extension",
		anchor: "MissionControl",
		title: LocalizedTitle {
			en: "Mission Control",
			zh_hans: "调度中心",
			zh_hant: "指揮中心",
		},
		subtitle: "System Settings › Desktop & Dock",
		aliases: LocalizedAliases {
			en: &[],
			zh_hans: &[],
			zh_hant: &[],
		},
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.Desktop-Settings.extension",
		anchor: "StageManager",
		title: LocalizedTitle {
			en: "Stage Manager",
			zh_hans: "台前调度",
			zh_hant: "幕前調度",
		},
		subtitle: "System Settings › Desktop & Dock",
		aliases: LocalizedAliases {
			en: &[],
			zh_hans: &[],
			zh_hant: &[],
		},
	},
	// Sharing
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.Sharing-Settings.extension",
		anchor: "Services_RemoteLogin",
		title: LocalizedTitle {
			en: "Remote Login",
			zh_hans: "远程登录",
			zh_hant: "遠端登入",
		},
		subtitle: "System Settings › General › Sharing",
		aliases: LocalizedAliases {
			en: &["SSH"],
			zh_hans: &[],
			zh_hant: &[],
		},
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.Sharing-Settings.extension",
		anchor: "Services_ScreenSharing",
		title: LocalizedTitle {
			en: "Screen Sharing",
			zh_hans: "屏幕共享",
			zh_hant: "螢幕共享",
		},
		subtitle: "System Settings › General › Sharing",
		aliases: LocalizedAliases {
			en: &[],
			zh_hans: &[],
			zh_hant: &[],
		},
	},
	DeepSettingAnchor {
		parent_bundle_id: "com.apple.Sharing-Settings.extension",
		anchor: "Services_PersonalFileSharing",
		title: LocalizedTitle {
			en: "File Sharing",
			zh_hans: "文件共享",
			zh_hant: "檔案共享",
		},
		subtitle: "System Settings › General › Sharing",
		aliases: LocalizedAliases {
			en: &[],
			zh_hans: &[],
			zh_hant: &[],
		},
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
	let preferred_languages = system_preferred_languages();
	discover_system_settings_in_for_languages(extension_roots, pref_pane_roots, &preferred_languages)
}

fn discover_system_settings_in_for_languages(
	extension_roots: &[PathBuf],
	pref_pane_roots: &[PathBuf],
	preferred_languages: &[String],
) -> Vec<IndexRecord> {
	let locale_query = LocaleQuery::new(preferred_languages);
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
			let Some(parsed) = inspect_settings_extension(&path, &locale_query) else {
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
		let title = deep.title.resolve(preferred_languages).to_owned();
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
		for variant in deep.title.iter_for(locale_query.alias_languages) {
			push_alias(variant);
		}
		for alias in deep.aliases.iter_for(locale_query.alias_languages) {
			push_alias(alias);
		}

		records.push(IndexRecord {
			id: format!("setting:{}?{}", deep.parent_bundle_id, deep.anchor),
			kind: ItemKind::SystemSetting,
			title,
			subtitle: Some(deep.subtitle.into()),
			aliases,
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
			if let Some(record) = inspect_pref_pane_with_locale_query(&path, &locale_query)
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
fn inspect_settings_extension(
	bundle_path: &Path,
	locale_query: &LocaleQuery,
) -> Option<ParsedExtension> {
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
	let info_localized = collect_info_plist_localized_names(&resources_dir, locale_query);
	let localizable_table = load_loctable(&resources_dir.join("Localizable.loctable"));

	let alt_localized = plist_string(settings_attrs, "alt_name")
		.map(|alt_name| collect_localized_key_values(&localizable_table, &alt_name, locale_query));

	let mut repr_localized: Vec<HashMap<String, String>> = Vec::new();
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
			let localized = collect_localized_key_values(&localizable_table, &sidebar_key, locale_query);
			// Keep `BATTERY_PREF_TITLE` ahead of `ENERGY_SAVER_PREF_TITLE` so portable
			// Macs surface "Battery" / "电池" / "電池" as the primary title.
			if sidebar_key == "BATTERY_PREF_TITLE" {
				repr_localized.insert(0, localized);
			} else {
				repr_localized.push(localized);
			}
		}
	}

	let dev_region = plist_string(dict, "CFBundleDevelopmentRegion");
	let info_display_name = plist_string(dict, "CFBundleDisplayName").map(|s| normalize_name(&s));
	let info_name = plist_string(dict, "CFBundleName").map(|s| normalize_name(&s));
	let stem = bundle_path
		.file_stem()
		.and_then(|s| s.to_str())
		.map(normalize_name)
		.filter(|s| !s.is_empty())?;

	let alt_english = alt_localized.as_ref().and_then(find_english_name);
	let info_english = find_english_name(&info_localized);
	let repr_english = repr_localized.iter().find_map(find_english_name);

	// Prefer the sidebar `alt_name` (for example, `Login Items & Extensions`), then
	// localized `InfoPlist` display name, then polymorphic representation labels
	// (`Battery`), falling back to raw `Info.plist` display name / stem.
	let english_title = alt_english
		.or(info_english)
		.or(repr_english)
		.or_else(|| info_display_name.clone())
		.or_else(|| info_name.clone())
		.unwrap_or(stem);

	let primary_map = alt_localized
		.as_ref()
		.filter(|map| !map.is_empty())
		.or_else(|| (!info_localized.is_empty()).then_some(&info_localized))
		.or_else(|| repr_localized.iter().find(|map| !map.is_empty()));

	let title = primary_map
		.and_then(|map| {
			resolve_preferred_title_from_map(map, locale_query, dev_region.as_deref(), &english_title)
		})
		.unwrap_or_else(|| english_title.clone());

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

	push_alias(&english_title);
	if let Some(alt_map) = &alt_localized {
		collect_aliases_for_locale_map(alt_map, locale_query, &mut push_alias);
	}
	collect_aliases_for_locale_map(&info_localized, locale_query, &mut push_alias);
	for repr_map in &repr_localized {
		collect_aliases_for_locale_map(repr_map, locale_query, &mut push_alias);
	}
	for alias in curated_setting_aliases(&bundle_id).iter_for(locale_query.alias_languages) {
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
	let preferred_languages = system_preferred_languages();
	let locale_query = LocaleQuery::new(&preferred_languages);
	inspect_pref_pane_with_locale_query(bundle_path, &locale_query)
}

fn inspect_pref_pane_with_locale_query(
	bundle_path: &Path,
	locale_query: &LocaleQuery,
) -> Option<IndexRecord> {
	let contents_dir = bundle_path.join("Contents");
	let info = Value::from_file(contents_dir.join("Info.plist")).ok()?;
	let dict = info.as_dictionary()?;

	let stem = bundle_path
		.file_stem()
		.and_then(|s| s.to_str())
		.map(normalize_name)
		.filter(|s| !s.is_empty())?;

	let bundle_id = plist_string(dict, "CFBundleIdentifier");
	let dev_region = plist_string(dict, "CFBundleDevelopmentRegion");
	let pref_label = plist_string(dict, "NSPrefPaneIconLabel").map(|s| normalize_name(&s));
	let info_display_name = plist_string(dict, "CFBundleDisplayName").map(|s| normalize_name(&s));
	let info_name = plist_string(dict, "CFBundleName").map(|s| normalize_name(&s));

	let resources_dir = contents_dir.join("Resources");
	let localized = collect_info_plist_localized_names(&resources_dir, locale_query);
	let english_localized = find_english_name(&localized);

	let english_title = english_localized
		.or_else(|| pref_label.clone())
		.or_else(|| info_display_name.clone())
		.or_else(|| info_name.clone())
		.unwrap_or_else(|| stem.clone());

	let title = resolve_preferred_title_from_map(
		&localized,
		locale_query,
		dev_region.as_deref(),
		&english_title,
	)
	.unwrap_or_else(|| english_title.clone());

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

	push_alias(&english_title);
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
	collect_aliases_for_locale_map(&localized, locale_query, &mut push_alias);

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

fn collect_info_plist_localized_names(
	resources_dir: &Path,
	locale_query: &LocaleQuery,
) -> HashMap<String, String> {
	let mut out: HashMap<String, String> = HashMap::new();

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

	// 1. Modern macOS `InfoPlist.loctable`.
	if has_loctable && let Some(root) = load_loctable(&resources_dir.join("InfoPlist.loctable")) {
		for (locale, value) in &root {
			if locale == "LocProvenance" {
				continue;
			}
			let key = normalize_locale_key(locale);
			if !locale_query.wanted_keys.contains(&key) {
				continue;
			}
			if let Value::Dictionary(entry) = value
				&& let Some(name) = pick_localized_display_name(entry)
			{
				out.entry(key).or_insert(name);
			}
		}
	}

	// 2. Classic `<locale>.lproj/InfoPlist.strings`.
	if lproj_dirs.is_empty() {
		return out;
	}
	for (locale, key) in &locale_query.locales {
		if out.contains_key(key) {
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
		if let Ok(Value::Dictionary(entry)) = Value::from_file(&strings_path) {
			if let Some(name) = pick_localized_display_name(&entry) {
				out.insert(key.clone(), name);
			}
		} else if let Ok(bytes) = fs::read(&strings_path) {
			let text = decode_strings_bytes(&bytes);
			let pairs = parse_strings_text(&text);
			for field in ["NSPrefPaneIconLabel", "CFBundleDisplayName", "CFBundleName"] {
				if let Some((_, value)) = pairs.iter().find(|(k, _)| k == field) {
					let normalized = normalize_name(value);
					if !normalized.is_empty() && !looks_like_internal_name(&normalized) {
						out.insert(key.clone(), normalized);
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
	locale_query: &LocaleQuery,
) -> HashMap<String, String> {
	let mut out: HashMap<String, String> = HashMap::new();
	if let Some(root) = loctable {
		for (locale, value) in root {
			if locale == "LocProvenance" {
				continue;
			}
			let norm = normalize_locale_key(locale);
			if !locale_query.wanted_keys.contains(&norm) {
				continue;
			}
			if let Value::Dictionary(entry) = value
				&& let Some(val) = plist_string(entry, key)
			{
				let normalized = normalize_name(&val);
				if !normalized.is_empty() {
					out.entry(norm).or_insert(normalized);
				}
			}
		}
	}

	// If the key itself is already a human-readable English label (such as
	// `Login Items & Extensions` or `Login Password`) and had no English table entry,
	// keep it as the English candidate.
	if find_english_name(&out).is_none() && !looks_like_resource_key(key) {
		let normalized = normalize_name(key);
		if !normalized.is_empty() {
			out.insert("en".into(), normalized);
		}
	}

	out
}

/// Resolves a pane's primary display title according to `locale_query.language_chains`,
/// honoring `CFBundleDevelopmentRegion` when a bundle omits its base language from
/// `InfoPlist.loctable` / `.lproj`.
fn resolve_preferred_title_from_map(
	entries: &HashMap<String, String>,
	locale_query: &LocaleQuery,
	dev_region: Option<&str>,
	base_name: &str,
) -> Option<String> {
	let dev_region_norm = normalize_dev_region(dev_region);
	for (lang, chain) in &locale_query.language_chains {
		for key in chain {
			if let Some(name) = entries.get(key) {
				return Some(name.clone());
			}
		}
		if language_matches_dev_region(lang, &dev_region_norm) {
			return Some(base_name.to_owned());
		}
	}
	None
}

/// Pushes the English baseline name (when present) plus at most one best-matching
/// localization per OS preferred language.
fn collect_aliases_for_locale_map(
	entries: &HashMap<String, String>,
	locale_query: &LocaleQuery,
	push_alias: &mut impl FnMut(&str),
) {
	if let Some(en) = find_english_name(entries) {
		push_alias(&en);
	}
	for (_, chain) in &locale_query.language_chains {
		for key in chain {
			if let Some(name) = entries.get(key) {
				push_alias(name);
				break;
			}
		}
	}
}

fn find_english_name(entries: &HashMap<String, String>) -> Option<String> {
	for &locale in ENGLISH_LOCALES {
		if let Some(name) = entries.get(&normalize_locale_key(locale)) {
			return Some(name.clone());
		}
	}
	None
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
		let extension_roots = [
			PathBuf::from(SYSTEM_EXTENSIONS_DIR),
			PathBuf::from(SYSTEM_SETTINGS_PLUGINS_DIR),
		];
		let zh_hans = vec!["zh-Hans-US".to_owned(), "en-US".to_owned()];
		let records = discover_system_settings_in_for_languages(&extension_roots, &[], &zh_hans);
		assert!(
			records.len() >= 40,
			"expected at least 40 system settings items, found {}",
			records.len()
		);

		let mouse = records
			.iter()
			.find(|r| r.id == "setting:com.apple.Mouse-Settings.extension")
			.expect("Mouse settings extension should be discovered");
		assert_eq!(mouse.title, "鼠标");
		assert_eq!(mouse.subtitle.as_deref(), Some("System Settings"));
		assert!(
			mouse.aliases.iter().any(|a| a == "Mouse"),
			"expected Mouse in {:?}",
			mouse.aliases
		);
		assert!(
			!mouse.aliases.iter().any(|a| a == "滑鼠"),
			"did not expect 滑鼠 under zh-Hans in {:?}",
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
		assert_eq!(apple_account.title, "Apple账户");
		for expected in ["Apple Account", "Apple ID", "iCloud"] {
			assert!(
				apple_account.aliases.iter().any(|a| a == expected),
				"expected alias {expected:?} in {:?}",
				apple_account.aliases
			);
		}

		let appearance = records
			.iter()
			.find(|r| r.id == "setting:com.apple.Appearance-Settings.extension")
			.expect("Appearance extension should be discovered");
		assert_eq!(appearance.title, "外观");
		for expected in ["Appearance", "Dark Mode", "深色模式"] {
			assert!(
				appearance.aliases.iter().any(|a| a == expected),
				"expected alias {expected:?} in {:?}",
				appearance.aliases
			);
		}

		let battery = records
			.iter()
			.find(|r| r.id == "setting:com.apple.Battery-Settings.extension")
			.expect("Battery/Energy extension should be discovered");
		assert_eq!(battery.title, "电池");
		assert!(
			battery.aliases.iter().any(|a| a == "Battery"),
			"expected Battery in {:?}",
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
		assert_eq!(software_update.title, "软件更新");
		assert_eq!(
			software_update.subtitle.as_deref(),
			Some("System Settings › General")
		);
		assert!(
			software_update
				.aliases
				.iter()
				.any(|a| a == "Software Update")
		);
		assert!(!software_update.aliases.iter().any(|a| a == "軟體更新"));
		assert!(!software_update.aliases.iter().any(|a| a == "軟件更新"));

		let full_disk = records
			.iter()
			.find(|r| r.id == "setting:com.apple.settings.PrivacySecurity.extension?Privacy_AllFiles")
			.expect("Full Disk Access deep anchor should be emitted");
		assert_eq!(full_disk.title, "完全磁盘访问权限");
		assert_eq!(
			full_disk.subtitle.as_deref(),
			Some("System Settings › Privacy & Security")
		);
		assert!(full_disk.aliases.iter().any(|a| a == "Full Disk Access"));
		assert!(!full_disk.aliases.iter().any(|a| a == "完全磁碟取用權"));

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
		assert_eq!(login_items.title, "登录项与扩展");
		assert!(
			login_items
				.aliases
				.iter()
				.any(|a| a == "Login Items & Extensions"),
			"expected Login Items & Extensions in {:?}",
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

		// Smoke test host-locale discovery.
		assert!(discover_system_settings().len() >= 40);
	}

	#[test]
	fn filters_system_settings_aliases_by_preferred_language_and_region() {
		if !Path::new(SYSTEM_EXTENSIONS_DIR).is_dir() {
			return;
		}
		let extension_roots = [
			PathBuf::from(SYSTEM_EXTENSIONS_DIR),
			PathBuf::from(SYSTEM_SETTINGS_PLUGINS_DIR),
		];

		// Traditional Chinese (Taiwan) resolves zh_TW titles and excludes zh_CN / zh_HK variants.
		let zh_tw = vec!["zh-Hant-TW".to_owned(), "en-US".to_owned()];
		let tw_records = discover_system_settings_in_for_languages(&extension_roots, &[], &zh_tw);
		let tw_mouse = tw_records
			.iter()
			.find(|r| r.id == "setting:com.apple.Mouse-Settings.extension")
			.expect("Mouse extension");
		assert_eq!(tw_mouse.title, "滑鼠");
		assert!(tw_mouse.aliases.iter().any(|a| a == "Mouse"));
		assert!(!tw_mouse.aliases.iter().any(|a| a == "鼠标"));

		let tw_update = tw_records
			.iter()
			.find(|r| r.id == "setting:com.apple.Software-Update-Settings.extension")
			.expect("Software Update extension");
		assert_eq!(tw_update.title, "軟體更新");
		assert!(tw_update.aliases.iter().any(|a| a == "Software Update"));
		assert!(!tw_update.aliases.iter().any(|a| a == "軟件更新"));
		assert!(!tw_update.aliases.iter().any(|a| a == "软件更新"));

		let tw_full_disk = tw_records
			.iter()
			.find(|r| r.id == "setting:com.apple.settings.PrivacySecurity.extension?Privacy_AllFiles")
			.expect("Full Disk Access anchor");
		assert_eq!(tw_full_disk.title, "完全磁碟取用權");
		assert!(tw_full_disk.aliases.iter().any(|a| a == "Full Disk Access"));
		assert!(!tw_full_disk.aliases.iter().any(|a| a == "完全磁盘访问权限"));

		// Traditional Chinese (Hong Kong) prefers zh_HK over zh_TW.
		let zh_hk = vec!["zh-Hant-HK".to_owned(), "en-US".to_owned()];
		let hk_records = discover_system_settings_in_for_languages(&extension_roots, &[], &zh_hk);
		let hk_update = hk_records
			.iter()
			.find(|r| r.id == "setting:com.apple.Software-Update-Settings.extension")
			.expect("Software Update extension");
		assert_eq!(hk_update.title, "軟件更新");
		assert!(!hk_update.aliases.iter().any(|a| a == "軟體更新"));
		assert!(!hk_update.aliases.iter().any(|a| a == "软件更新"));

		// English-first bilingual users get English titles (including extensions that omit `en`
		// from `InfoPlist.loctable`) with Simplified Chinese aliases.
		let en_hans = vec!["en-US".to_owned(), "zh-Hans-US".to_owned()];
		let en_hans_records =
			discover_system_settings_in_for_languages(&extension_roots, &[], &en_hans);
		let en_hans_mouse = en_hans_records
			.iter()
			.find(|r| r.id == "setting:com.apple.Mouse-Settings.extension")
			.expect("Mouse extension");
		assert_eq!(en_hans_mouse.title, "Mouse");
		assert!(en_hans_mouse.aliases.iter().any(|a| a == "鼠标"));
		assert!(!en_hans_mouse.aliases.iter().any(|a| a == "滑鼠"));

		let en_hans_touch_id = en_hans_records
			.iter()
			.find(|r| r.id == "setting:com.apple.Touch-ID-Settings.extension")
			.expect("Touch ID extension");
		assert_eq!(en_hans_touch_id.title, "Touch ID & Password");
		assert!(en_hans_touch_id.aliases.iter().any(|a| a == "触控ID与密码"));

		let en_hans_full_disk = en_hans_records
			.iter()
			.find(|r| r.id == "setting:com.apple.settings.PrivacySecurity.extension?Privacy_AllFiles")
			.expect("Full Disk Access anchor");
		assert_eq!(en_hans_full_disk.title, "Full Disk Access");
		assert!(
			en_hans_full_disk
				.aliases
				.iter()
				.any(|a| a == "完全磁盘访问权限")
		);
		assert!(
			!en_hans_full_disk
				.aliases
				.iter()
				.any(|a| a == "完全磁碟取用權")
		);

		// Pure English gets English titles and omits all Chinese bundle and curated aliases.
		let en_only = vec!["en-US".to_owned()];
		let en_records = discover_system_settings_in_for_languages(&extension_roots, &[], &en_only);
		let en_mouse = en_records
			.iter()
			.find(|r| r.id == "setting:com.apple.Mouse-Settings.extension")
			.expect("Mouse extension");
		assert_eq!(en_mouse.title, "Mouse");
		assert!(!en_mouse.aliases.iter().any(|a| a == "鼠标"));
		assert!(!en_mouse.aliases.iter().any(|a| a == "滑鼠"));

		let en_full_disk = en_records
			.iter()
			.find(|r| r.id == "setting:com.apple.settings.PrivacySecurity.extension?Privacy_AllFiles")
			.expect("Full Disk Access anchor");
		assert_eq!(en_full_disk.title, "Full Disk Access");
		assert!(en_full_disk.aliases.is_empty());

		// Users who explicitly configure both scripts follow the first for title and keep the other as alias.
		let both = vec![
			"zh-Hans-CN".to_owned(),
			"zh-Hant-TW".to_owned(),
			"en-US".to_owned(),
		];
		let both_records = discover_system_settings_in_for_languages(&extension_roots, &[], &both);
		let both_mouse = both_records
			.iter()
			.find(|r| r.id == "setting:com.apple.Mouse-Settings.extension")
			.expect("Mouse extension");
		assert_eq!(both_mouse.title, "鼠标");
		assert!(both_mouse.aliases.iter().any(|a| a == "滑鼠"));
		assert!(both_mouse.aliases.iter().any(|a| a == "Mouse"));
	}
}
