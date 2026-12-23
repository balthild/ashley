//! macOS platform backend.
//!
//! Planned responsibilities: bilingual `.app` bundle scanning (`Info.plist`
//! plus `en.lproj` / `zh_CN.lproj` / `zh-Hans.lproj` `InfoPlist.strings`),
//! window switching via Accessibility (`AXUIElement`), system dictionary
//! lookups via `DCSCopyTextDefinition`, icon extraction, and effect dispatch.
