# Architecture

## What decides the design

Four constraints, in order of severity:

1. **Responsive invocation and low idle footprint.** A launcher lives in the background all day and
   is summoned mid-thought. Cold-feeling wakeups, heavy WebView processes, or IME glitches break
   muscle memory.
2. **Design precision and native feel.** Typography, spacing, contrast, and system materials
   (`NSVisualEffectView` / Liquid Glass on macOS, Acrylic / Mica on Windows) are core product
   requirements, not polish added at the end.
3. **One source of truth for UI logic.** Prefix-triggered modes (`w ` window switching, `f ` file
   search, `d ` dictionary), horizontal split detail panes, keyboard-driven context menus, and
   settings structure must be defined once rather than re-implemented per platform.
4. **Transparent, controllable ranking.** Matching and ordering must be explainable and local. There
   are no opaque recommendations.

## Boundary: unified state machine and dumb native shells

Instead of embedding a WebView or betting on a cross-platform GPU toolkit with immature CJK IME
support, Ashley splits **UI logic** from **UI rendering**:

```text
InputEvent ──> ashley-core ──> (ViewState, Vec<Effect>)
```

- `ashley-core` owns modes, query parsing, index lookups, ranking, selection, split-detail layout
  decisions, action menus, and declarative settings schemas.
- Each native shell (SwiftUI + AppKit on macOS first; WinUI 3 on Windows later) is a thin renderer
  over `ViewState`. It handles native window materials, global hotkeys, IME composition, focus, and
  rendering a small fixed set of native views. It forwards user events back to Rust and executes
  emitted `Effect` commands via `ashley-platform`.

This keeps the UI code that actually has to be written per platform small and mostly static, while
preserving 100% native window behavior, zero WebView overhead, and first-class CJK input handling.

## Modes, split detail, actions, and settings

- **Prefix modes and history**: Configured mode prefixes are whitespace-free keywords (defaults `w`
  for window switching, `f` for file search, and `d` for dictionary lookup) triggered by a trailing
  Space in default mode. Typed queries in default mode search applications, commands, and inline
  calculator expressions (excluding open windows), while empty default input still surfaces open
  windows and recent items when enabled. Window switching mode lists and searches open windows
  directly without a split detail pane. `ViewState` emits the active mode pill, placeholder text,
  scoped providers, and footer hints. `Escape` closes the context action menu when open and
  otherwise directly dismisses the panel (in any mode, without clearing the input first), while
  `Backspace` on empty input exits prefix modes. Default mode retains a persisted MRU query history
  recorded on confirm and on panel dismissal (`Escape` or `PanelHidden`) for shell-style `Up`/`Down`
  recall on an empty query. Special prefix modes never write bare mode prefixes into default query
  history (though a default-mode query whose text happens to match a prefix keyword is still
  recorded normally), while file and dictionary modes surface their own persisted recent items
  directly in the result list when their query is empty.
- **Horizontal split detail pane**: When the active mode or selected item supplies detail content
  (such as structured dictionary entries or file metadata), `ViewState` enables a master-detail
  split. Shells render compact mode, an adaptive list height capped at the expanded ceiling, and
  split detail at a fixed split frame.
- **Context action menu**: Secondary actions (open, reveal, copy path, focus window) are returned as
  structured `ActionItem` trees with keybinding metadata. Shells render and filter them as a
  keyboard-navigable overlay without inventing action rules.
- **Schema-driven settings**: Configuration options are described declaratively by `ashley-core`
  (groups, toggles, sliders, hotkey fields, path lists, dictionary sources). Native shells render
  the form from that schema so adding a setting touches Rust once.

## Matching and bilingual discovery

Existing launchers often fail bilingual users in two ways: they drop localised application names,
and they feed flattened pinyin strings into generic fuzzy matchers.

- **Bilingual app records**: On macOS, discovery reads `Info.plist`, modern
  `Contents/Resources/InfoPlist.loctable` binary plists (used by system apps such as Finder and
  Calculator), and classic `<locale>.lproj/InfoPlist.strings` (binary/XML plists or UTF-16/UTF-8
  `.strings`) across English and Chinese locales, storing all distinct names as aliases on one
  record. On Windows, discovery will combine `.lnk` localised names, executable version info, and
  UWP `AppxManifest.xml` resources.
- **Syllable-aware polyphone matching**: Inspired by PinIn's element graph, `ashley-match` compiles
  each candidate character once into a syllable graph carrying deduplicated `(full, initial, final)`
  readings from `pinyin` (`plain` + `heteronym`) plus high-frequency overrides, avoiding exponential
  Cartesian expansion. Memoized DP walks syllable boundaries so contiguous full-pinyin prefixes and
  consecutive initials rank highest, mixed Han/Latin queries and optional fuzzy sounds are
  supported, mid-syllable splits are rejected, and scattered skips are heavily penalised. English
  aliases are scored with `nucleo-matcher` on a calibrated score scale, and each item keeps the
  highest score across its aliases.
- **Transparent frecency**: Local selection frequency and recency break ties deterministically with
  no hidden suggestion feeds.

## Dictionary

`ashley-dict` defines a structured entry model (headword, phonetics, parts of speech, senses,
source) and a `DictionaryProvider` trait.

- On macOS, `MacSystemDictionary` combines private `DictionaryServices` entry points
  (`DCSGetActiveDictionaries`, `DCSCopyActiveDictionaries`, `DCSCopyRecordsForSearchString`,
  `DCSRecordCopyData`, resolved via `dlsym` with fallback to public `DCSCopyTextDefinition`) and
  AppKit's public `NSSpellChecker` (`completions` and `guesses`). Lookups rank candidates across
  four deduplicated tiers: exact match first, frequency-ordered Latin completions from
  `NSSpellChecker`, bilingual trie prefix and phrase matches across active offline dictionaries in
  Dictionary.app priority order (skipping network services), and spelling suggestions when no exact
  match exists. The macOS shell executes dictionary queries with zero debounce on a dedicated serial
  queue using latest-request coalescing, warms active dictionary indices and AppleSpell on startup,
  and suppresses `"No Definitions Found"` while a lookup is still in flight.
- For cross-platform parity on Windows (and optional custom lexicons on macOS), additional providers
  can read local offline databases such as SQLite (ECDICT) or MDX files behind the same trait.

## Calculator and dimensional engine

`ashley-calc` is a pure, zero-I/O leaf crate providing real-time inline evaluation in default mode
without adding a second async or effect runtime:

- **Whitespace-sensitive Pratt parser**: The lexer records a single `preceded_by_space` bit per
  token instead of emitting whitespace tokens. Binding powers separate postfix factorial (`!`,
  highest), right-associative exponentiation (`^` / `**`), unit attachment (`5000 MiB`, `90 deg`),
  tight implicit multiplication (`2pi`), tight `*` / `/` (`pi/2`, `MiB/s`), prefix function
  operators (`sin`, `cos`, `tan`, `ln`, `log`, `exp`, `sqrt`, ...), prefix unary `+`/`-`, spaced `*`
  / `/` and spaced implicit multiplication (`sin 2 pi` -> `sin(2) * pi`, whereas `sin 2pi` ->
  `sin(2 * pi)`), additive operators, and trailing unit conversions (`in` / `to` / `as`).
- **Dimensional algebra and currencies**: Values evaluate to a `Quantity` carrying a stack-allocated
  7-axis `Dimension` exponent vector (`Time`, `Length`, `Mass`, `Data`, `Current`, `Angle`,
  `Currency`). Physical units combine case-sensitive SI decimal and IEC binary prefixes (`5000 MiB /
  50 Mbps` -> `838.8608 s`), while currency codes/aliases (`usd`, `cny`, `rmb`, `$`, `€`, `£`)
  resolve dynamically against an immutable `EvalContext::exchange_rates` snapshot.
- **External-data dependency contract and Frankfurter v2 integration**: Rather than embedding
  networking or a separate effect system inside `ashley-calc`, missing exchange rates return
  `CalcError::MissingExternalData(ExternalDataKind::ExchangeRates)` and expired cached snapshots
  (default 6-hour TTL) still evaluate immediately while flagging `EvalResult::needs_refresh`.
  `ashley-core` deduplicates in-flight fetches (with a 60-second failure retry cooldown and an
  explicit retry action) and emits `Effect::FetchExchangeRates`. The native shell performs the HTTPS
  GET to `https://api.frankfurter.dev/v2/rates?base=USD` via its OS network stack (`URLSession` on
  macOS, respecting system proxies and TLS without adding a Rust HTTP/TLS dependency tree), passes
  the JSON payload back to `ashley-platform::exchange_rates::parse_frankfurter_v2_rates` and atomic
  `exchange_rates.json` caching, and dispatches `InputEvent::ExchangeRatesUpdated`. Cached rates
  load at startup in `LauncherSession::open_persisted` so currency expressions work offline.
- **Launcher guardrails**: `ashley-calc` classifies bare numbers, bare single-letter constants
  (`e`), and bare units (`min`, `s`) as trivial so default-mode app search is not hijacked, while
  non-trivial calculations surface at index `0` with `Copy Result` (`↩`) and `Copy Number Only` /
  `Copy Expression` (`⌘K`) actions.

## Platform windowing and switching

- **macOS (`apps/macos`)**: The launcher window is an `NSPanel` configured with `[.titled,
  .fullSizeContentView, .nonactivatingPanel]`, `canJoinAllSpaces | fullScreenAuxiliary | stationary`
  collection behavior, `LSUIElement = true`, and a window level above `mainMenuWindow`, so summoning
  over fullscreen Spaces never triggers a desktop switch. The title bar and standard window buttons
  are hidden so it still presents as a floating launcher card.
  - **Window rim highlight, rounded clipping, and Liquid Glass**: `.titled`, `.fullSizeContentView`,
    and `isOpaque = true` are required on macOS 15 to preserve the native rim highlight and let the
    window clip a `.behindWindow` `NSVisualEffectView` (`popover` material, matching high-contrast
    floating panels over dark backgrounds) to its own rounded corners. `.borderless` and `isOpaque =
    false` drop the rim highlight, and `layer.cornerRadius` does not clip the behind-window
    material. On macOS 26+, `LauncherPanel` checks `#available(macOS 26.0, *)` at runtime and embeds
    the `NSHostingView` via `NSGlassEffectView.contentView` (with `isOpaque = false`,
    `backgroundColor = .clear`) instead of `addSubview` so glass z-ordering stays intact. Because
    `.fullSizeContentView` makes AppKit report the hidden title bar as a safe-area inset,
    `NSHostingView.safeAreaRegions` must be cleared to `[]` on both OS versions, and
    `NSHostingView.sizingOptions` is cleared to `[]` so SwiftUI constraints never resist dynamic
    panel height shrinks.
  - **LaunchServices and TCC**: Always launch the bundled app via LaunchServices (`open -n`, as
    `make macos-run` does). Running `Ashley.app/Contents/MacOS/Ashley` directly bypasses
    LaunchServices and can silently suppress macOS TCC permission prompts.
  - **Window switching**: Window enumeration combines `CGWindowListCopyWindowInfo` (standard desktop
    layer `0` across Spaces) with Accessibility `AXWindows` (`AXUIElement`) queried concurrently per
    process (with batched `AXSubrole`/`AXTitle` reads and a 200ms per-element messaging timeout)
    when trusted so real window titles and minimised or off-Space windows are discovered without
    requiring Screen Recording permission. On summon, `LauncherController` awaits the full refresh
    for up to a short budget (45ms) before ordering `LauncherPanel` front so the first frame shows
    the current list without background polling; if a busy app exceeds the budget, closed windows
    are synchronously pruned via WindowServer (`CGWindowListCopyWindowInfo` across all layers)
    before display and the full AX snapshot updates asynchronously once ready. Raising a window
    unminimises `AXMinimized`, sets `AXMain`, performs `AXRaise`, and sets `AXFrontmost` on the
    owning process via `_AXUIElementGetWindow` mapping.
  - **Global hotkey and placement**: Global hotkeys use Carbon `RegisterEventHotKey` (fires over
    fullscreen Spaces without Accessibility or Input Monitoring permissions). Summoning anchors the
    panel horizontally centred near the upper third of the `NSScreen` containing
    `NSEvent.mouseLocation`, and resizing keeps the configured `panel_width` fixed (default 720,
    range 500..=1200) across `compact` (height 60), `expanded` content-adaptive list (height capped
    at 440), and `expanded` split detail (height 460) while keeping `frame.maxY` and `frame.midX`
    fixed so the search bar stays put. The `Cmd+K` context action menu runs in a child
    `ActionMenuPanel` (`addChildWindow(..., ordered: .above)`) anchored to the bottom-right of the
    scrollable result area so it floats outside short panels without stretching `LauncherPanel`,
    with `windowDidResignKey` deferred one runloop turn to handle key-window handoffs between the
    parent and child panels cleanly. Because `.nonactivatingPanel` in an inactive `.accessory` app
    does not reliably receive `windowDidResignKey` when clicking another app (especially the
    already-frontmost app or Desktop), `AppDelegate` pairs `windowDidResignKey` with visible-only
    global/local mouse-down monitors and `NSWorkspace.didActivateApplicationNotification`, skipping
    external floating overlays (`kCGWindowLayer > 0`) while a search field has active IME marked
    text so mouse candidate selection never dismisses the panel.
  - **CJK IME safety, input source switching, and settings lifecycle**: Search inputs wrap AppKit
    `NSTextField` via `NSViewRepresentable` rather than SwiftUI `TextField` so
    `control(_:textView:doCommandBy:)` and local key monitors inspect `NSTextView.hasMarkedText()`
    before intercepting `Up`, `Down`, `Return`, `Escape`, or `Backspace` on empty input. When
    `panel_input_source` is configured, `ashley-core` records the pre-open OS input source on
    `PanelShown` and emits `Effect::SelectInputSource`, executed synchronously on the main thread
    via Carbon TIS (`TISCreateInputSourceList`, `TISCopyCurrentKeyboardInputSource`,
    `TISSelectInputSource`, which works reliably inside `.nonactivatingPanel` where
    `NSTextInputContext.current()` may be absent). Because `.nonactivatingPanel` leaves the previous
    application frontmost, `Effect::RestoreInputSource` is emitted before `LaunchApp` /
    `FocusWindow` / `HidePanel` and restores the prior input source only when the active source
    still matches the one Ashley applied, preserving any manual IME switch made while the panel was
    open. The settings window is instantiated only on `Effect::OpenSettingsWindow`, rendered
    declaratively from `SettingsSchema` (populated with enabled OS input sources via
    `InputSourcesUpdated`), and deallocated in `windowWillClose` so it uses zero idle memory. Its
    `NSWindow` includes `.fullSizeContentView`, uses `toolbarStyle = .unified` with an empty
    `NSToolbar`, and hosts `SettingsView` via `NSHostingController` (with minimum size declared on
    the SwiftUI root). The sidebar stays permanently visible via
    `NavigationSplitView(columnVisibility: .constant(.all))` and `.toolbar(removing:
    .sidebarToggle)` (placed before `.navigationSplitViewColumnWidth` so width constraints are
    preserved), keeping the full-height sidebar, split divider, and detail-pane title aligned in the
    unified titlebar. While the settings window is open, the app temporarily switches its activation
    policy from `.accessory` to `.regular` so Settings has a Dock icon, app switcher entry, and
    standard menu bar (`Cmd+W`/`Cmd+M`/`Cmd+H`/`Cmd+Q` and Edit shortcuts), returning to
    `.accessory` once the window closes.
- **Windows (planned)**: A frameless `WS_EX_TOOLWINDOW` window using DWM Acrylic / Mica and rounded
  corners (`DWMWA_WINDOW_CORNER_PREFERENCE`), positioned on the monitor containing the cursor.
  Window enumeration uses `EnumWindows` with `DWMWA_CLOAKED` filtering, activated via `ShowWindow`
  and `SetForegroundWindow`.

## Build and packaging boundary

`apps/macos` uses SwiftPM directly instead of `xtool` or a hand-maintained Xcode project.
`Scripts/build-rust.sh` builds `apps/macos/build/lib/libashley_ffi.a` and runs `uniffi-bindgen`
(`uniffi 0.32.2`, aligning with `NordSecurity/uniffi-bindgen-cs` for future Windows C# bindings)
against the first single-architecture slice to emit `ashley_ffiFFI.h`, `module.modulemap`, and
`ashley_ffi.swift` under `apps/macos/build/generated/`. `Package.swift` declares `ashley_ffiFFI`,
`AshleyFFI` (linking `libashley_ffi.a`), `AshleyBridge`, and the `Ashley` executable target.

Build, assembly, and signing are split into separate scripts:

- `Scripts/build-rust.sh` builds `libashley_ffi.a` and regenerates UniFFI Swift bindings.
- `Scripts/build-swift.sh` compiles the bare unsigned SwiftPM executable.
- `Scripts/bundle.sh` lints `Info.plist` and assembles an unsigned `apps/macos/build/Ashley.app`
  from the built executable.
- `Scripts/sign-app.sh` signs nested Mach-O executables inside-out before signing the outer bundle.
  For local iteration without a paid Apple Developer account, `Scripts/create-signing-cert.sh`
  generates a 100-year self-signed RSA-2048 code-signing certificate. Its Designated Requirement is
  `identifier "com.balthild.ashley" and certificate root = H"<sha1>"` (independent of `cdhash`), so
  macOS Accessibility TCC grants survive rebuilds. When `MACOS_SIGN_IDENTITY=auto`, `sign-app.sh`
  imports the `.p12` into a throwaway keychain, prepends it to the user keychain search list
  (because `codesign --keychain` alone cannot find identities outside the search list), extracts the
  SHA-1 hash with `security find-certificate -a -Z` (self-signed certs do not appear under
  `find-identity -v`), and restores the original search list in an `EXIT HUP INT TERM` trap.

### Deferred: macOS Keychain helper

Ashley does not store secrets in the macOS Login Keychain yet. If secret storage is added later
without a paid Team ID, remember that macOS binds a Keychain item's `partition_id` to `cdhash:` when
no Team ID is present, causing re-prompts on every rebuild even under a self-signed certificate. The
adapted design for this workspace is:

- Keep a tiny standalone C helper under `apps/macos/tools/keychain-helper/main.c` compiled with
  `-Wl,-no_uuid` (do not rewrite in Rust, since nightly `rustc` and `std` upgrades change the
  `cdhash`).
- Expose `packages.macos-keychain-helper` under `isDarwin` in `flake.nix` using
  `pkgs.lib.fileset.toSource` restricted to `main.c` and `dontFixup = true`. Commit the built binary
  and pin its unsigned `cdhash` so routine `nix flake update` runs do not silently drift it.
- Authenticate callers via `audit_token_t`, parent/responsible PID binding, and the helper's own
  signing certificate root (never reading a requirement from the sibling `.app` bundle).
- Invoke the helper from `crates/ashley-platform/src/macos.rs` using `task_info(TASK_AUDIT_TOKEN)`
  behind a cross-platform `SecretStore` trait (with Windows using DPAPI or Credential Manager),
  keeping the Swift shell unaware of Keychain details.

## Testing

- Unit tests in `ashley-match` cover polyphones, initials, full-pinyin prefixes, mixed queries,
  bilingual alias competition, and false-positive penalties.
- Unit tests in `ashley-core` replay `InputEvent` sequences against deterministic state snapshots
  and assert emitted `Effect` lists, covering mode prefixes, split detail toggling, action menus,
  and settings validation.
- Platform discovery, Accessibility window switching, and dictionary lookup are verified on real OS
  installations behind thin integration harnesses.
