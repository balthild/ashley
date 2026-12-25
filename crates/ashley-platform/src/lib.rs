//! Operating-system integrations behind the core's platform boundary.
//!
//! Isolates application bundle discovery, window enumeration and switching,
//! system dictionary access, file search, and effect execution so
//! `ashley-core` stays pure and cross-platform.

pub mod exchange_rates;
pub mod files;
pub mod storage;

#[cfg(target_os = "macos")]
pub mod macos;

#[cfg(target_os = "windows")]
pub mod windows;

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
