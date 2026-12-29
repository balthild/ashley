//! macOS platform backend.
//!
//! Provides bilingual `.app` bundle scanning (`Info.plist`, `InfoPlist.loctable`,
//! and `.lproj/InfoPlist.strings`), window switching via Accessibility
//! (`AXUIElement`), system dictionary lookups via `DictionaryServices` and
//! `NSSpellChecker`, Carbon TIS input source switching, and side-effect execution.

pub mod app_watcher;
pub mod apps;
pub mod dictionary;
pub mod disks;
pub mod effects;
pub mod input_source;
pub mod permissions;
pub mod system_settings;
pub mod windows;
