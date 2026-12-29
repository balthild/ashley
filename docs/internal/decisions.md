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

### Pure-Rust JSONL journal + generation snapshot compaction (`ashley-store`)

- **Reason**: Persisted launcher interaction state (`frecency`, `history`) is small (tens of KiB),
  loaded completely into memory by `ashley-core`, and naturally expressed as timestamped events. A
  dedicated pure-Rust leaf crate (`ashley-store`, `MPL-2.0`) built on `std::fs::File::lock`, unique
  per-process atomic temporary files, and generation-switched `manifest.json` + `snapshot.<g>.json`
  - `events.<g>.jsonl` lets desktop shells and the CLI/TUI share state safely across processes with
    zero C dependencies and incremental byte-offset sync.
- **Rejected**:
  - Whole-file JSON overwrite from long-lived RAM snapshots: causes silent Lost Updates whenever
    desktop and CLI/TUI both write.
  - SQLite WAL (`rusqlite` / `libsqlite3-sys`): adds a C toolchain dependency and binary overhead
    for KiB-scale in-memory state (still a candidate later for large read-only offline dictionaries
    or persistent full-disk file indexes).
  - `redb`: enforces single-process exclusive database locking and cannot coordinate a resident
    desktop app alongside short-lived CLI/TUI processes.
  - Turso Rust rewrite (`turso` / Limbo): multi-process WAL coordination is still experimental and
    pulls a full async SQL engine for a tiny state store.

### Persistent flat parent-pointer file index + peer-writable snapshots (`ashley-platform::file_index`)

- **Reason**: Storing filenames in a contiguous UTF-8 pool with 16-byte parent-pointer `FlatNode`
  records (including a 32-bit ASCII/pinyin `char_mask` and permanent `parent < child` topological
  order) keeps ~900k indexed entries under ~30 MiB RAM and avoids upfront `stat()` calls until Top-N
  candidates materialize. A compact binary snapshot (`file_index.bin` with a `serde_json` metadata
  header, 64-bit checksum, and sequential node/name streams) loads lock-free via `fs::read` in tens
  of milliseconds, while `file_index.maint.lock` + short `file_index.write.lock` atomic swaps make
  desktop and CLI/TUI sessions peer-writable with zero extra dependencies. Initial scans use
  `ignore::WalkParallel` without `.gitignore` parsing (excluding hidden entries, `excluded_paths`,
  and opaque macOS bundles), and macOS tracks per-volume `(mount_point, volume_uuid, last_event_id)`
  via `FSEventStreamCreateRelativeToDevice` for offline `sinceWhen` catch-up across nested mounts.
- **Rejected**:
  - macOS `getattrlistbulk(2)` for name-only scanning: benchmarked ~3x slower than
    `ignore::WalkParallel` (`readdir`/`getdirentries64`) on APFS when `size`/`mtime` are not read
    during indexing, while adding `unsafe` macOS-only syscall bindings.
  - `rkyv` + `mmap` zero-copy querying: peer-writable desktop and CLI sessions both mutate in-memory
    `FileIndex` state, eliminating the read-only CLI split while avoiding `T`/`ArchivedT` dual-type
    friction and cross-process `mmap` `SIGBUS` hazards.
  - `notify` crate on macOS: does not expose `FSEvents` `sinceWhen` historical replay, per-device
    UUIDs, or `HistoryDone` / `EventIdsWrapped` flags already handled directly via
    `objc2-core-services`.
  - Parsing `.gitignore` inside the persistent index or indexing dotfiles by default: incremental
    `.gitignore` invalidation across nested subtrees is complex, and indexing dot-prefixed toolchain
    caches (`.rustup`, `.cache`, `.cargo`, `.bun`) inflated a real home corpus from ~900k (~30 MiB)
    to ~2.37M (~96 MiB) with heavy search noise. Path navigation (`~/`, `/`, `/.`) still browses
    hidden files directly on disk.
  - Heavy external search engines (`tantivy`, `fst`, SQLite/LMDB): incompatible with Ashley's
    polyphone pinyin DP ranking or unnecessary C/compaction overhead for in-memory filename arenas.

### Lockstep crates.io publishing and split licensing (`MPL-2.0` / `GPL-3.0-or-later`)

- **Reason**: `ashley` (CLI/TUI binary) and the crates it depends on (`ashley-calc`, `ashley-match`,
  `ashley-store`, `ashley-dict`, `ashley-core`, `ashley-platform`) are published to crates.io in
  strict lockstep (`shared-version = true` and exact `=X` workspace dependency pins) without
  per-crate SemVer guarantees, avoiding version-skew breakage and per-crate release overhead.
  `ashley-calc`, `ashley-match`, and `ashley-store` use `MPL-2.0` (matching `nucleo-matcher` and
  permitting file-level copyleft reuse), while `ashley`, `ashley-dict`, `ashley-core`,
  `ashley-platform`, and `ashley-ffi` stay `GPL-3.0-or-later`. The workspace keeps its nightly
  `rust-toolchain.toml` without MSRV linting until external consumers require stable-toolchain
  guarantees.
- **Publishing mechanics**: `cargo-release` handles lockstep version bumping, exact `=X` dependency
  updates, tagging, and pushing with `publish = false`. Pushing a `v*` tag triggers
  `.github/workflows/release.yml`, which builds and tests macOS and CLI targets, creates the GitHub
  Release first (so `cargo-binstall` immediately resolves uploaded binaries), and then runs native
  `cargo publish --workspace --locked` in parallel with Homebrew tap dispatch. CI authenticates to
  crates.io via OIDC Trusted Publishing (`rust-lang/crates-io-auth-action@v1`, no GitHub
  Environment), publishing `ashley-calc`, `ashley-match`, `ashley-store`, `ashley-dict`,
  `ashley-core`, `ashley-platform`, and `ashley` in topological order (any newly added public crate
  still needs a one-time manual initial publish before Trusted Publishing can be linked on
  crates.io).
- **Rejected**:
  - Independent per-crate SemVer bumps for `ashley-calc` and `ashley-match`: unnecessary API
    stability burden while the engines evolve alongside Ashley.
  - Using `cargo-release` to drive `cargo publish` directly: `cargo-release 1.1.6` rejects exact
    `=X` pins and minor bumps with a false-positive `depends on unpublished workspace package`
    pre-flight error.

### 100-year self-signed certificate + `sign-app.sh`

- **Reason**: Provides a stable Designated Requirement (`identifier` + `certificate root`) so macOS
  TCC grants (Accessibility, Screen Recording, Full Disk Access) survive both local rebuilds and CI
  DMG release upgrades (`.github/workflows/release.yml` via `MACOS_SIGNING_SOURCE=env`) without a
  paid Apple Developer account, while `MACOS_SIGN_IDENTITY=-` stays default for zero-setup builds.
- **Rejected**:
  - Ad-hoc-only signing: changing `cdhash` resets TCC grants on every rebuild.
  - Requiring a paid Developer ID for local development.

## macOS Window Switching

### SkyLight `_SLPSSetFrontProcessWithOptions` paired with `SLPSPostEventRecordTo`

- **Reason**: Adopted after investigating `lwouis/alt-tab-macos` and `ejbills/DockDoor`, both of
  which pair `_SLPSSetFrontProcessWithOptions(..., 0x200)` (`userGenerated`) with
  `SLPSPostEventRecordTo` (`makeKeyWindow`) plus `AXRaise` so switching to a single window of a
  multi-window app promotes that window to AppKit `keyWindow` state without raising its sibling
  windows above other apps. Public `AXFrontmost = true` remains as a fallback if either SkyLight
  symbol fails or is removed in a future macOS release.
- **Rejected**:
  - Calling `_SLPSSetFrontProcessWithOptions(..., 0x200)` alone without `SLPSPostEventRecordTo`:
    WindowServer makes the process frontmost (updating the menu bar and routing keystrokes) without
    promoting the target `NSWindow` to `keyWindow`, causing gray traffic lights, unfocused terminal
    cursors, and app shortcuts (such as Zed's `Cmd+N`) to behave as if no window is focused.
  - Using public `AXFrontmost = true` as the primary path: raises all sibling windows of a
    multi-window application together instead of fronting only the selected window.
- **Future research and license warning**: When investigating future macOS window-switching issues
  (WindowServer regressions, AX quirks, or major OS updates), `lwouis/alt-tab-macos` and
  `ejbills/DockDoor` remain useful references for understanding macOS internals and edge cases.
  **Warning: `lwouis/alt-tab-macos` is licensed under GPL-3.0 and `ejbills/DockDoor` is
  source-available (not open source). Never copy code from either repository.** Only study their
  ideas, OS mechanisms, and documented pitfalls, and write all Ashley code clean-room from scratch.

## Out of Scope

- WebView UI (Tauri / Electron) and third-party JS/React plugin sandboxes.
- Cloud sync, telemetry, or opaque recommendation feeds.
- Hand-maintained Xcode projects.
- Linux desktop GUI support until macOS and Windows are solid (the `ashley` CLI/TUI crate is
  cross-platform).
