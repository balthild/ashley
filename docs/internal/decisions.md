# Settled Decisions

Do not re-open these decisions without new evidence. Every rejected alternative below was considered
and dropped for the stated reason.

## Core Architecture

### Unified Rust state machine + dumb native shells

- **Reason**: Zero WebView overhead, native vibrancy/Acrylic, native `NSPanel`, first-class CJK IME,
  and single-sourced UI logic across platforms.
- **Rejected**:
  - Tauri v2 / WebView: WebView overhead and DOM/WebView separation.
  - Pure Rust GUI (GPUI, Iced, Slint, Dioxus Blitz): CJK IME, rich text selection, and `NSPanel`
    gaps make daily-driver quality costly.
  - Qt 6 / Flutter: heavier runtimes and extra C++/Dart toolchains.

### PinIn-style syllable graph (`pinyin`) + `nucleo-matcher`

- **Reason**: Per-character syllable/phoneme graphs from `pinyin` (`plain` + `heteronym`) plus
  high-frequency overrides avoid combinatorial polyphone expansion, while `nucleo-matcher` handles
  Latin fuzzy matching on a calibrated score scale.
- **Rejected**:
  - Hand-built subset table: misses uncommon Han characters in files and window titles.
  - Flattening all polyphone permutations: exponential blowup.

### Custom `ashley-calc` leaf crate

- **Reason**: Gives full control over whitespace-sensitive precedence (`sin 2 pi` vs `sin 2pi`,
  tight `/`), launcher triviality guardrails, and zero-I/O currency extensibility via
  `ashley-core`'s existing `Effect` loop.
- **Rejected**:
  - Embedding `fend-core` or `numbat`: upstream grammar rules are fixed (`numbat` also carries a
    heavier compiler dependency tree).
  - Embedding a separate async effect system inside the calculator: duplicates `ashley-core`'s state
    machine.

## FFI, Packaging, and Signing

### `uniffi` (`0.32.2`) over `staticlib` for `ashley-ffi`

- **Reason**: Generates type-safe Swift bindings (`.h`, `.modulemap`, `.swift`) directly from
  `libashley_ffi.a` for nested enums and records without hand-written C memory management, and
  aligns with `NordSecurity/uniffi-bindgen-cs` (`v0.12.1+v0.32.2`) for Windows C# later.
- **Rejected**:
  - `cbindgen` + manual `repr(C)` or JSON snapshots: high C boilerplate and free-management, or
    duplicated Swift/C# mirror types.
  - `cdylib`: adds link and runtime complexity with no benefit for a bundled app.

### SwiftPM + split build/bundle/sign scripts for `apps/macos`

- **Reason**: SwiftPM natively compiles macOS executables, `Package.swift` stays the single source
  of truth, and `build-rust.sh`, `build-swift.sh`, `bundle.sh`, `sign-app.sh`, and `package-dmg.sh`
  keep Rust FFI generation, Swift compilation, bundling, signing, and DMG packaging cleanly
  separated.
- **Rejected**:
  - `xtool`: does not support macOS targets.
  - Hand-maintained `.xcodeproj` / XcodeGen: duplicates the target graph and drifts easily.

### 100-year self-signed certificate + `sign-app.sh`

- **Reason**: Provides a stable Designated Requirement (`identifier` + `certificate root`) so macOS
  TCC grants (Accessibility, Screen Recording) survive both local rebuilds and CI DMG release
  upgrades (`.github/workflows/release.yml` via `MACOS_SIGNING_SOURCE=env`) without a paid Apple
  Developer account, while `MACOS_SIGN_IDENTITY=-` stays default for zero-setup builds.
- **Rejected**:
  - Ad-hoc-only signing: changing `cdhash` resets TCC grants on every rebuild.
  - Requiring a paid Developer ID for local development.

## Out of Scope

- WebView UI (Tauri / Electron) and third-party JS/React plugin sandboxes.
- Cloud sync, telemetry, or opaque recommendation feeds.
- Hand-maintained Xcode projects.
- Linux support until macOS and Windows are solid.
