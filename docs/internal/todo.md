# ashley - development plan

Read this first. It is written to stand on its own: a session that has never seen the original
design discussion should be able to continue from here without re-deriving anything.

Companion: `architecture.md` holds the reasoning; this file holds the plan, the settled decisions,
and the state of the tree.

## 1. What we are building

A customised, cross-platform application launcher inspired by Alfred and Raycast, built around the
specific gaps existing launchers leave:

- Clean, tunable typography, spacing, and native translucent materials (macOS vibrancy / Liquid
  Glass, Windows Acrylic / Mica).
- True window switching across open windows, not merely re-launching applications.
- No unremovable recommendation feeds or opaque ranking.
- Free, fast offline dictionary lookup.
- Smart pinyin matching (polyphones, initials, full pinyin, strict penalty for scattered skips).
- Simultaneous matching of English and localised Chinese application names.
- Prefix-triggered modes (such as `w ` for windows, `f ` for files, and `d ` for dictionary),
  horizontal split detail panes, keyboard-driven context action menus, and a full settings
  interface.

Shipping targets: macOS first, Windows second.

When the constraints below conflict, the earlier one wins:

1. **Instant invocation, native feel, and rock-solid CJK IME.**
2. **One source of truth for UI logic and interaction state.**
3. **Pixel-level design control with native OS materials.**
4. **Simplicity and maintainability over plugin-platform complexity.**

## 2. Settled decisions

Do not re-open these without new evidence. Everything in the "rejected" column was considered and
dropped for the stated reason.

| Decision | Reason | Rejected, and why |
| - | - | - |
| Build from scratch, reuse crates | Core launcher logic is small; UI, ranking, and mode switching are tightly coupled to plugin architectures in existing launchers | Forking Gauntlet / Asyar / Kunkun - high coupling to Deno/Web extension platforms and wrong UI/ranking assumptions |
| Unified Rust state machine + dumb native shells | Zero WebView overhead, native vibrancy/Acrylic, native `NSPanel`, first-class CJK IME, and UI logic stays single-sourced across platforms | Tauri v2 / WebView - user prefers avoiding WebView overhead and DOM/WebView separation. Pure Rust GUI (GPUI, Iced, Slint, Dioxus Blitz) - CJK IME, rich text selection, and `NSPanel` gaps make daily-driver quality costly. Qt 6 / Flutter - heavier runtimes and extra C++/Dart toolchains |
| Schema-driven settings and declarative views | Keeps settings, action menus, mode pills, and split detail layout defined once in Rust | Independent UI logic per platform - doubles maintenance burden as interactions grow |
| `uniffi` (`0.32.2`) over `staticlib` for `ashley-ffi` | Generates type-safe Swift bindings (`.h`, `.modulemap`, `.swift`) directly from `libashley_ffi.a` for nested enums/records without hand-written C memory management, and aligns with `NordSecurity/uniffi-bindgen-cs` (`v0.12.1+v0.32.2`) for Windows C# later | `cbindgen` + manual `repr(C)` or JSON snapshots - either high C boilerplate/free-management or duplicated Swift/C# mirror types. `cdylib` - adds link/runtime complexity with no benefit for the bundled app |
| `pinyin` (`plain` + `heteronym`) + PinIn-style syllable graph + `nucleo-matcher` | Avoids combinatorial polyphone expansion via per-character syllable/phoneme graphs (`pinyin` crate + high-frequency overrides) while reusing `nucleo-matcher` for Latin fuzzy matching on a calibrated score scale | Hand-built subset table - misses uncommon Han characters in files and window titles. Flattening all polyphone permutations - exponential blowup |
| SwiftPM + `build-swift.sh` / `bundle.sh` / `sign-app.sh` for `apps/macos` | SwiftPM natively compiles macOS executables; `Package.swift` stays the single source of truth, `build-swift.sh` builds the bare binary, `bundle.sh` assembles unsigned `Ashley.app`, and `sign-app.sh` signs it | `xtool` - does not support macOS targets. Hand-maintained `.xcodeproj` / XcodeGen - duplicates the target graph and drifts easily |
| Nightly Rust; unstable features allowed | No downstream consumers, so no compatibility obligation. Enable unstable features per crate where they genuinely help | Pinning stable - no reason to pay for it |
| `GPL-3.0-or-later` | Single copyright holder leaves future licensing flexibility open | `AGPL-3.0-or-later` - Ashley is a local desktop launcher, not a network service, so AGPL adds no benefit. Premature CLA or dual-licensing machinery |
| 100-year self-signed certificate + `sign-app.sh` | Gives a stable Designated Requirement (`identifier` + `certificate root`) so macOS Accessibility TCC grants survive rebuilds without a paid Apple Developer account; `MACOS_SIGN_IDENTITY=-` stays default for zero-setup builds | Ad-hoc-only signing (`cdhash` resets TCC every rebuild). Requiring paid Developer ID for local dev |
| Defer standalone `KeychainHelper` | Ashley stores no Keychain secrets yet. If added without a Team ID, follow the C-helper + Nix pin design recorded in `architecture.md` | Building Keychain helper machinery before any secret exists |
| `ashley-calc` custom leaf crate (Pratt parser + dimensional algebra + pure `EvalContext`) | Full control over whitespace-sensitive precedence (`sin 2 pi` vs `sin 2pi`, tight `/`), launcher triviality guardrails, and zero-I/O currency extensibility via `ashley-core`'s existing `Effect` loop | Embedding `fend-core` or `numbat` - upstream grammar rules are fixed (`numbat` also carries a heavier compiler dependency tree). Embedding a separate async effect system inside the calculator - duplicates `ashley-core`'s state machine |

## 3. State and view protocol

The core exposes a pure transition loop:

```text
step(event: InputEvent) -> (ViewState, Vec<Effect>)
```

- **`InputEvent`**: query text updates, navigation (up/down/tab/escape/confirm), action-menu toggle,
  panel shown/hidden, settings edits, and async replies from platform providers (dictionary entries,
  file search results, window list updates).
- **`ViewState`**: active mode pill and placeholder, result rows with matched highlight spans and
  icon keys, selected index, optional horizontal split detail pane (structured dictionary entry or
  file metadata), context action menu tree with shortcuts, footer hints, and discrete window size
  tier (`compact` vs `expanded`).
- **`Effect`**: launch app, focus window, reveal/open file, copy text, query dictionary, refresh
  index, hide panel, persist config.

Native shells do not parse mode prefixes, rank items, or decide action availability. They render
`ViewState`, forward `InputEvent`, and execute `Effect`.

## 4. Crates

```text
ashley-calc  ──┐
ashley-match ──┼─> ashley-core ──┬─> ashley-platform ──┐
ashley-dict  ──┴─────────────────┴─────────────────────┴─> ashley-ffi
```

Dependencies point one way. `calc`, `match`, and `dict` are leaves.

| Crate | Responsibility | Must not |
| - | - | - |
| `ashley-calc` | Whitespace-sensitive Pratt expression parser, math functions, dimensional/currency algebra, pure `EvalContext` | perform I/O, network requests, or hold app state |
| `ashley-match` | Polyphone pinyin syllable graph, boundary-weighted scoring, match spans | touch OS APIs or hold app state |
| `ashley-dict` | Structured dictionary entry model and `DictionaryProvider` trait | depend on platform UI frameworks |
| `ashley-core` | Modes, unified index, frecency, state machine, `ViewState`, `Effect`, settings schema | perform I/O or call OS APIs |
| `ashley-platform` | OS discovery, window switching, system dictionary, icons, effect execution | own UI interaction state |
| `ashley-ffi` | `uniffi` (`0.32.2`) bindings over `ashley-core` and `ashley-platform` (`staticlib`) | contain business logic |

## 5. Choices not yet wired in

- **Offline cross-platform dictionary**: SQLite (ECDICT) or MDX provider behind `DictionaryProvider`
  alongside macOS `DCSCopyTextDefinition` (deferred with Windows P4).
- **Dedicated calculator card UI**: Default mode currently renders inline `RowKind::Calculator`
  results using standard `ResultRow` cells; a dedicated Raycast-style split expression/result card
  can be layered on later without changing `ashley-calc`.

## 6. Roadmap

### P0 - Scaffolding and end-to-end macOS shell

- [x] Workspace, crates, layering, nightly toolchain, formatting and lint config
- [x] `ashley-ffi` exporting `ashley_ffi_version` with `cbindgen` header generation
- [x] `apps/macos` SwiftPM package, `CAshley` module map, `build-rust.sh`, and `bundle.sh`
- [x] Minimal `NSPanel` with `NSVisualEffectView` vibrancy displaying `AshleyVersion.string`

### P1 - Core matching, state machine, and FFI protocol

- [x] `ashley-match`: pinyin syllable graph, polyphones, initials/full-pinyin scoring, Latin alias
      scoring, match highlight spans
- [x] `ashley-dict`: structured `DictEntry` and `DictionaryProvider` trait
- [x] `ashley-core`: modes (`Default`, `Windows` via `w `, `FileSearch` via `f `, `Dictionary` via
      `d `), unified index, transparent frecency, action menu model, split detail model,
      schema-driven settings
- [x] `ashley-ffi`: `InputEvent` / `ViewState` / `Effect` UniFFI (`0.32.2`) bindings and SwiftPM
      integration

### P2 - macOS platform backend

- [x] Bilingual `.app` bundle scanner (`Info.plist` + `InfoPlist.loctable` + `en.lproj` /
      `zh_CN.lproj` / `zh-Hans.lproj`)
- [x] Window enumeration and switching via Accessibility (`AXUIElement` + `AXRaise` / `AXMain`)
- [x] System dictionary provider via `DCSCopyTextDefinition`
- [x] App and file icon extraction with disk/memory caching
- [x] File search backend for `f ` mode
- [x] Global hotkey registration and multi-monitor cursor-screen placement

### P3 - macOS native UI

- [x] Search bar with mode pill, IME-safe key interception, discrete compact/expanded window tiers
- [x] Result list with icons, secondary metadata, and match highlighting
- [x] Horizontal split detail pane (dictionary entry rendering with selectable text, file preview)
- [x] Keyboard-driven context action menu (`Cmd+K`)
- [x] Schema-driven settings window (created on open, destroyed on close)

### P4 - Windows shell and backend

- [ ] `ashley-platform::windows`: `.lnk` / `.exe` / UWP bilingual discovery, `EnumWindows` +
      `DWMWA_CLOAKED` switching, icon extraction
- [ ] Cross-platform offline dictionary provider (SQLite / MDX)
- [ ] Thin WinUI 3 shell with Acrylic / Mica and `DWMWA_WINDOW_CORNER_PREFERENCE`

## 7. Testing

1. **Matcher unit tests**: polyphones, initials vs full pinyin, mixed queries, bilingual alias
   selection, and false-positive skip penalties.
2. **State machine replay tests**: deterministic `InputEvent` traces asserting `ViewState` and
   `Effect` outputs across prefix switching, split detail visibility, context menu navigation, and
   settings updates.
3. **FFI link verification**: confirm `make macos-app` links `libashley_ffi.a` into `Ashley.app` and
   renders the core version string. Run `make macos-sign` (`codesign --verify`) when packaging,
   signing, or bundle contents change.
4. **Manual macOS integration**: fullscreen Space overlay, Chinese IME composition inside the
   non-activating `NSPanel`, Accessibility window switching across Spaces and minimised windows, and
   `DCSCopyTextDefinition` output.

## 8. Out of scope

- WebView UI (Tauri / Electron) and third-party JS/React plugin sandboxes.
- Cloud sync, telemetry, or opaque recommendation feeds.
- Hand-maintained Xcode projects.
- Linux support until macOS and Windows are solid.

## 9. Open questions

1. **Minimum macOS version and Liquid Glass**: keep macOS 15 as the deployment target with runtime
   adoption of Liquid Glass on newer releases.
2. **Accessibility permission UX**: guide the user to System Settings cleanly and gracefully fall
   back to app activation when permission is not granted.
3. **Settings window toolkit**: pure SwiftUI `Settings` / `NSWindow` rendered from the Rust schema.

## 10. Licensing

The project is `GPL-3.0-or-later`. The full text is in `LICENSE` and the identifier is declared once
in the workspace manifest, inherited by every crate. Add a licence-grant CLA before accepting
external commits if alternative licensing is ever needed.

## 11. State of the tree

What exists:

- Workspace with six crates (`ashley-calc`, `ashley-match`, `ashley-dict`, `ashley-core`,
  `ashley-platform`, `ashley-ffi`).
- Every module file carries a concise responsibility doc comment. Internal dependency edges are
  declared ahead of code, with `unused_dependencies` allowed at workspace level.
- `ashley-calc` implements a whitespace-sensitive Pratt parser (`sin 2 pi` vs `sin 2pi`, tight `/`
  like `sin pi/2` and `50 MiB/s`, highest-precedence postfix factorial `!` with exact integer +
  Lanczos gamma evaluation), constants (`pi`/`π`/`tau`/`τ`/`e`), prefix-callable and parenthesized
  math functions (`sin`/`cos`/`tan`/`ln`/`log`/`exp`/`sqrt`/etc.), 7-axis dimensional algebra with
  SI/IEC prefixes (`5000 MiB / 50 Mbps -> 838.8608 s`) and explicit conversions (`in`/`to`/`as`),
  plus a pure `EvalContext` + `ExchangeRates` + `ExternalDataKind` contract for currency conversion.
- `ashley-dict` implements structured dictionary entries (`DictEntry`, `Phonetic`,
  `PartOfSpeechGroup`, `Sense`, `Example`), `DictionaryProvider`, `CompositeDictionaryProvider`, and
  `InMemoryDictionary`.
- `ashley-match` implements a PinIn-inspired syllable graph (`TextGraph`, `pinyin` crate `plain` +
  `heteronym` + high-frequency polyphone overrides + optional `FuzzyPinyin`), memoized DP scoring
  with anti-false-positive skip penalties, `nucleo-matcher` for Latin fuzzy matching on a calibrated
  scale, bilingual alias competition, and UTF-8 byte highlight spans.
- `ashley-core` implements space-triggered prefix modes (`Default`, `Windows`, `FileSearch`,
  `Dictionary`), `SearchIndex` with precompiled alias graphs (excluding open windows from typed
  default-mode queries while keeping them on empty input and in `Windows` mode), deterministic
  `FrecencyStore`, persistent MRU `HistoryStore` (default query history and prefix-mode recent
  files/dictionary entries), declarative `SettingsSchema` with validation, `InputEvent` /
  `ViewState` / `Effect` models, and the pure `LauncherState::step` state machine (including
  request-ID stale-response dropping, clamped list navigation with shell-style empty-query history
  recall, split detail panes, and filterable context action menus).
- `ashley-platform` implements macOS bilingual `.app` discovery (`Info.plist`, `InfoPlist.loctable`,
  and `.lproj/InfoPlist.strings`), Accessibility window enumeration and switching
  (`CGWindowListCopyWindowInfo` + `AXUIElement`), Carbon TIS keyboard input source discovery and
  switching (`TISCreateInputSourceList` / `TISCopyCurrentKeyboardInputSource` /
  `TISSelectInputSource`), `MacSystemDictionary` (hybrid `DCSCopyRecordsForSearchString` +
  `NSSpellChecker` multi-candidate exact/prefix/spelling lookup with `dlsym` fallback to
  `DCSCopyTextDefinition` and Oxford English-Chinese / NOAD structured parsing), cross-platform
  `ignore`-backed scoped file search, Frankfurter v2 exchange-rate JSON parsing
  (`https://api.frankfurter.dev/v2/rates?base=USD`), atomic local persistence (`config.toml`,
  `frecency.json`, `history.json`, and `exchange_rates.json` under `~/Library/Application
  Support/Ashley/`), and macOS side-effect execution.
- `ashley-ffi` builds as `staticlib` and `rlib`, exports `ashley_core_version`, `LauncherSession`
  (including `open_persisted`, `save_frecency`, and `save_history`), and `platform_*` adapters over
  UniFFI `0.32.2`, and ships a feature-gated `uniffi-bindgen` binary (`bindgen-cli`).
- `apps/macos` is a SwiftPM package with generated `ashley_ffiFFI` / `AshleyFFI` (linking
  `CoreFoundation`, `CoreServices`, `CoreGraphics`, `ApplicationServices`, `Carbon`, and `AppKit`),
  `AshleyBridge`, and `Ashley` (`LauncherController` with 70ms file-search debounce, zero-debounce
  serial dictionary queue with latest-request coalescing and startup warm-up, and disk persistence,
  `LauncherPanel` with cursor-screen top-anchored placement, compact/adaptive capped list/split
  detail sizing, and runtime macOS 26 `NSGlassEffectView` adoption over macOS 15
  `NSVisualEffectView`, `HotKeyManager` via Carbon, `StatusBarController` menu bar item, `IconCache`
  with memory + disk PNG caching, IME-safe `SearchField` checking `NSTextView.hasMarkedText()` +
  `Ctrl+N`/`Ctrl+P`, `ResultListView` with UTF-8 highlight spans, `DetailPaneView` with selectable
  dictionary text and file previews, floating child `ActionMenuPanel` (`ActionMenuOverlay`) for
  `Cmd+K`, on-demand `SettingsWindowController` with interactive shortcut recorder rendered from
  `SettingsSchema` (toggling `NSApp` activation policy to `.regular` while open for a Dock icon and
  standard menu bar, and back to `.accessory` on close), `ContentView`, `AshleyApp`), plus
  `Info.plist` and scripts `build-rust.sh`, `build-swift.sh`, `bundle.sh`, `sign-app.sh`, and
  `create-signing-cert.sh`.
- `LauncherPanel` uses `[.titled, .fullSizeContentView, .nonactivatingPanel]`, hidden title bar and
  window buttons, `hostingView.safeAreaRegions = []`, and `hostingView.sizingOptions = []`. On macOS
  26+ it embeds the SwiftUI host in `NSGlassEffectView.contentView`; on macOS 15 it keeps
  `isOpaque = true` + `.behindWindow` `NSVisualEffectView` (`popover`) so the native rim highlight,
  rounded-corner clipping, and contrast over dark windows stay intact.
- `Makefile` drives builds (`macos-rust` -> `macos-build` -> `macos-app` -> `macos-sign`),
  LaunchServices execution (`macos-run` via `open -n`), and TCC reset (`macos-reset-permissions`).
- Workspace config includes `.editorconfig`, `.envrc`, `.swift-format`, `.vscode/`, `rustfmt.toml`,
  `dprint.json`, `LICENSE`, `rust-toolchain.toml`, `flake.nix`, `flake.lock`, `deny.toml`, and
  `.gitignore`.

What is verified:

- `cargo check --workspace`, `cargo test --workspace` (45 unit tests across `ashley-dict`,
  `ashley-match`, `ashley-core`, `ashley-platform`, and `ashley-ffi`, including live macOS checks
  for `Calculator.app`/`Finder.app` bilingual aliases, `DCSCopyTextDefinition`, window enumeration,
  file search, and TOML/JSON storage round-trips), `cargo clippy --all-targets`, `cargo fmt --all
  --check`, and `dprint check` pass with zero warnings.
- `make macos-sign` builds `apps/macos/build/lib/libashley_ffi.a`, regenerates UniFFI Swift
  bindings, builds the bare executable, and assembles and signs `apps/macos/build/Ashley.app`.
- `codesign --verify --verbose=2 apps/macos/build/Ashley.app` reports a valid ad-hoc signature.
- End-to-end self-signed certificate signing (`create-signing-cert.sh` + `make macos-sign
  MACOS_SIGN_IDENTITY=auto MACOS_SIGNING_SOURCE=env`) yields Designated Requirement `identifier
  "com.balthild.ashley" and certificate root = H"<sha1>"` and leaves `security list-keychains -d
  user` unchanged.
- `nm apps/macos/build/Ashley.app/Contents/MacOS/Ashley` confirms UniFFI symbols
  (`uniffi_ashley_ffi_fn_func_ashley_core_version`,
  `uniffi_ashley_ffi_fn_method_launchersession_step`) are linked into the executable.
- `nix develop path:. -c cargo deny check` reports `advisories ok, bans ok, licenses ok, sources ok`
  (`MPL-2.0` allowed in `deny.toml`; `RUSTSEC-2026-0374` ignored for build-time-only `basic-toml`
  pulled by `uniffi_bindgen -> askama_derive`).

What is not verified: launching `Ashley.app` interactively (`make macos-run`) and exercising
fullscreen Space overlay, Chinese IME composition, Accessibility window switching across Spaces,
`DCSCopyTextDefinition` split-pane rendering, and settings edits on screen.

### Next step

Interactive macOS verification (`make macos-run`) and UX polish driven by real usage (Windows P4
remains deferred in the roadmap).

## 12. Resuming in a fresh session

```sh
cd ~/Projects/Rust/ashley
cargo check --workspace
cargo test --workspace
make help
make macos-app
git log --oneline
```

Then read `architecture.md` for the reasoning and §3 above for the state/view protocol.
