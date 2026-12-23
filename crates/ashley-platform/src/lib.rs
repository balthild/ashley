//! Operating-system integrations behind the core's platform boundary.
//!
//! Isolates application bundle discovery, window enumeration and switching,
//! system dictionary access, icon extraction, and effect execution so
//! `ashley-core` stays pure and cross-platform.

#[cfg(target_os = "macos")]
pub mod macos;

#[cfg(target_os = "windows")]
pub mod windows;
