//! Language preference parsing for locale-aware search aliases.
//!
//! Translates OS preferred-language tags (such as macOS `CFLocale` BCP-47 tags
//! or POSIX `LANG` / `LC_MESSAGES` values) into active alias buckets so curated
//! aliases follow the user's configured languages without mixing unrelated
//! scripts (for example, Traditional Chinese terms on a Simplified Chinese
//! system).

/// Script/language buckets derived from OS preferred languages for selecting
/// curated search aliases. English aliases are always included as a baseline.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AliasLanguages {
	/// Include Simplified Chinese (`zh-Hans`, `zh-CN`, `zh-SG`, or bare `zh`) curated aliases.
	pub zh_hans: bool,
	/// Include Traditional Chinese (`zh-Hant`, `zh-TW`, `zh-HK`, `zh-MO`) curated aliases.
	pub zh_hant: bool,
}

impl AliasLanguages {
	/// Derives active curated-alias buckets from an ordered list of preferred
	/// language tags (BCP-47 or POSIX locale strings).
	pub fn from_preferred_languages<S: AsRef<str>>(languages: &[S]) -> Self {
		let mut out = Self::default();
		for lang in languages {
			out.record_language(lang.as_ref());
		}
		out
	}

	fn record_language(&mut self, raw: &str) {
		match classify_language_tag(raw) {
			Some(LanguageBucket::ZhHans) => self.zh_hans = true,
			Some(LanguageBucket::ZhHant) => self.zh_hant = true,
			Some(LanguageBucket::En) | None => {}
		}
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LanguageBucket {
	En,
	ZhHans,
	ZhHant,
}

fn classify_language_tag(raw: &str) -> Option<LanguageBucket> {
	let trimmed = strip_posix_locale_modifiers(raw.trim());
	if trimmed.is_empty() {
		return None;
	}

	let parts: Vec<&str> = trimmed
		.split(['-', '_'])
		.filter(|part| !part.is_empty())
		.collect();
	let &primary = parts.first()?;

	if primary.eq_ignore_ascii_case("en") || primary.eq_ignore_ascii_case("english") {
		return Some(LanguageBucket::En);
	}
	if !primary.eq_ignore_ascii_case("zh") && !primary.eq_ignore_ascii_case("chinese") {
		return None;
	}

	let mut script: Option<&str> = None;
	let mut region: Option<&str> = None;
	for &part in parts.iter().skip(1) {
		if script.is_none() && part.len() == 4 && part.chars().all(|c| c.is_ascii_alphabetic()) {
			script = Some(part);
		} else if region.is_none()
			&& ((part.len() == 2 && part.chars().all(|c| c.is_ascii_alphabetic()))
				|| (part.len() == 3 && part.chars().all(|c| c.is_ascii_digit())))
		{
			region = Some(part);
		}
	}

	let is_hant = script.is_some_and(|s| s.eq_ignore_ascii_case("hant"))
		|| (script.is_none()
			&& region.is_some_and(|r| {
				r.eq_ignore_ascii_case("tw") || r.eq_ignore_ascii_case("hk") || r.eq_ignore_ascii_case("mo")
			}));
	let is_hans = script.is_some_and(|s| s.eq_ignore_ascii_case("hans"))
		|| (script.is_none()
			&& region.is_some_and(|r| r.eq_ignore_ascii_case("cn") || r.eq_ignore_ascii_case("sg")));

	if is_hant {
		Some(LanguageBucket::ZhHant)
	} else if is_hans {
		Some(LanguageBucket::ZhHans)
	} else {
		// Bare `zh` / `Chinese` without script or region defaults to Simplified Chinese.
		Some(LanguageBucket::ZhHans)
	}
}

/// Static curated display title partitioned by script/language bucket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalizedTitle {
	/// English display title (also used as the fallback).
	pub en: &'static str,
	/// Simplified Chinese (`zh-Hans`) display title.
	pub zh_hans: &'static str,
	/// Traditional Chinese (`zh-Hant`) display title.
	pub zh_hant: &'static str,
}

impl LocalizedTitle {
	/// Picks the first matching title according to the ordered OS preferred languages,
	/// falling back to English when no listed language matches.
	pub fn resolve<S: AsRef<str>>(self, preferred_languages: &[S]) -> &'static str {
		for lang in preferred_languages {
			match classify_language_tag(lang.as_ref()) {
				Some(LanguageBucket::En) => return self.en,
				Some(LanguageBucket::ZhHans) => return self.zh_hans,
				Some(LanguageBucket::ZhHant) => return self.zh_hant,
				None => {}
			}
		}
		self.en
	}

	/// Iterates over all title variants active for `langs` (`en` baseline plus enabled
	/// Chinese scripts) so non-primary variants remain searchable as aliases.
	pub fn iter_for(self, langs: AliasLanguages) -> impl Iterator<Item = &'static str> {
		let hans = langs.zh_hans.then_some(self.zh_hans);
		let hant = langs.zh_hant.then_some(self.zh_hant);
		std::iter::once(self.en).chain(hans).chain(hant)
	}
}

/// Static curated aliases partitioned by script/language bucket.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LocalizedAliases {
	/// English or script-neutral aliases (always included).
	pub en: &'static [&'static str],
	/// Simplified Chinese (`zh-Hans`) aliases.
	pub zh_hans: &'static [&'static str],
	/// Traditional Chinese (`zh-Hant`) aliases.
	pub zh_hant: &'static [&'static str],
}

impl LocalizedAliases {
	/// Iterates over all aliases active for `langs` in deterministic order
	/// (`en`, then `zh_hans`, then `zh_hant`).
	pub fn iter_for(self, langs: AliasLanguages) -> impl Iterator<Item = &'static str> {
		let hans: &'static [&'static str] = if langs.zh_hans { self.zh_hans } else { &[] };
		let hant: &'static [&'static str] = if langs.zh_hant { self.zh_hant } else { &[] };
		self
			.en
			.iter()
			.chain(hans.iter())
			.chain(hant.iter())
			.copied()
	}
}

/// Strips optional POSIX `.encoding` and `@modifier` suffixes (for example,
/// `zh_CN.UTF-8@pinyin` -> `zh_CN`).
fn strip_posix_locale_modifiers(raw: &str) -> &str {
	let without_modifier = raw.split('@').next().unwrap_or(raw);
	without_modifier
		.split('.')
		.next()
		.unwrap_or(without_modifier)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn classifies_chinese_scripts_and_non_chinese_languages() {
		assert_eq!(
			AliasLanguages::from_preferred_languages(&["zh-Hans-US", "en-US"]),
			AliasLanguages {
				zh_hans: true,
				zh_hant: false,
			}
		);
		assert_eq!(
			AliasLanguages::from_preferred_languages(&["zh-Hant-TW", "en-US"]),
			AliasLanguages {
				zh_hans: false,
				zh_hant: true,
			}
		);
		assert_eq!(
			AliasLanguages::from_preferred_languages(&["zh_HK.UTF-8"]),
			AliasLanguages {
				zh_hans: false,
				zh_hant: true,
			}
		);
		assert_eq!(
			AliasLanguages::from_preferred_languages(&["zh-Hans-CN", "zh-Hant-TW", "en-US"]),
			AliasLanguages {
				zh_hans: true,
				zh_hant: true,
			}
		);
		assert_eq!(
			AliasLanguages::from_preferred_languages(&["en-US", "ja-JP"]),
			AliasLanguages {
				zh_hans: false,
				zh_hant: false,
			}
		);
		assert_eq!(
			AliasLanguages::from_preferred_languages(&["zh"]),
			AliasLanguages {
				zh_hans: true,
				zh_hant: false,
			}
		);
	}

	#[test]
	fn filters_localized_aliases_by_active_languages() {
		const SAMPLE: LocalizedAliases = LocalizedAliases {
			en: &["Preferences"],
			zh_hans: &["偏好设置"],
			zh_hant: &["偏好設定"],
		};

		let en_only: Vec<&str> = SAMPLE.iter_for(AliasLanguages::default()).collect();
		assert_eq!(en_only, vec!["Preferences"]);

		let hans: Vec<&str> = SAMPLE
			.iter_for(AliasLanguages {
				zh_hans: true,
				zh_hant: false,
			})
			.collect();
		assert_eq!(hans, vec!["Preferences", "偏好设置"]);

		let hant: Vec<&str> = SAMPLE
			.iter_for(AliasLanguages {
				zh_hans: false,
				zh_hant: true,
			})
			.collect();
		assert_eq!(hant, vec!["Preferences", "偏好設定"]);

		let both: Vec<&str> = SAMPLE
			.iter_for(AliasLanguages {
				zh_hans: true,
				zh_hant: true,
			})
			.collect();
		assert_eq!(both, vec!["Preferences", "偏好设置", "偏好設定"]);
	}

	#[test]
	fn resolves_localized_title_by_preferred_language_order() {
		const TITLE: LocalizedTitle = LocalizedTitle {
			en: "Full Disk Access",
			zh_hans: "完全磁盘访问权限",
			zh_hant: "完全磁碟取用權",
		};

		assert_eq!(TITLE.resolve(&["zh-Hans-US", "en-US"]), "完全磁盘访问权限");
		assert_eq!(TITLE.resolve(&["zh-Hant-TW", "en-US"]), "完全磁碟取用權");
		assert_eq!(TITLE.resolve(&["en-US", "zh-Hans-US"]), "Full Disk Access");
		assert_eq!(
			TITLE.resolve(&["ja-JP", "zh-Hans-CN", "en-US"]),
			"完全磁盘访问权限"
		);
		assert_eq!(TITLE.resolve(&["ja-JP", "fr-FR"]), "Full Disk Access");
	}
}
