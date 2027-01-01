//! Operating-system integrations behind the core's platform boundary.
//!
//! Isolates application bundle discovery, window enumeration and switching,
//! system dictionary access, file search, and effect execution so
//! `ashley-core` stays pure and cross-platform.

pub mod exchange_rates;
pub mod file_index;
pub mod files;
pub mod storage;

#[cfg(target_os = "macos")]
pub mod macos;

#[cfg(target_os = "windows")]
pub mod windows;

/// Returns the user's ordered OS preferred language tags (BCP-47 on macOS,
/// or POSIX locale environment variables on other platforms).
pub fn system_preferred_languages() -> Vec<String> {
	#[cfg(target_os = "macos")]
	{
		macos::apps::system_preferred_languages()
	}

	#[cfg(not(target_os = "macos"))]
	{
		posix_preferred_languages()
	}
}

#[cfg(not(target_os = "macos"))]
fn posix_preferred_languages() -> Vec<String> {
	let mut out = Vec::new();
	let mut push_locale = |raw: &str| {
		let trimmed = raw.trim();
		let base = trimmed
			.split('@')
			.next()
			.unwrap_or(trimmed)
			.split('.')
			.next()
			.unwrap_or(trimmed)
			.trim();
		if base.is_empty() || base.eq_ignore_ascii_case("c") || base.eq_ignore_ascii_case("posix") {
			return;
		}
		if !out.iter().any(|existing: &String| existing == base) {
			out.push(base.to_owned());
		}
	};

	if let Ok(language) = std::env::var("LANGUAGE") {
		for entry in language.split(':') {
			push_locale(entry);
		}
	}
	for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
		if let Ok(value) = std::env::var(var) {
			push_locale(&value);
		}
	}
	out
}

/// A standard user window owned by Ashley itself (such as the Settings window)
/// that should be included in window switching while floating launcher panels
/// remain excluded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelfWindow {
	/// OS window identifier (`NSWindow.windowNumber` / `CGWindowID` on macOS).
	pub window_id: u64,
	/// Current window title.
	pub title: String,
}

/// Fast OS window snapshot (~1-2 ms) used for synchronous quick-switcher
/// reconciliation before background Accessibility enumeration completes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuickWindowSnapshot {
	/// All live OS window IDs across all layers (including allowlisted self windows).
	pub live_window_ids: Vec<u64>,
	/// Candidate standard desktop windows ordered front-to-back, used to backfill
	/// newly opened windows absent from the cached window list.
	pub candidate_windows: Vec<ashley_core::IndexRecord>,
	/// Calibrated focus update resolved by the fast snapshot.
	pub focus_update: ashley_core::WindowFocusUpdate,
	/// Currently active OS space/desktop identifiers across displays.
	pub active_space_ids: Vec<u64>,
}
