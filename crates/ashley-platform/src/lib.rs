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
