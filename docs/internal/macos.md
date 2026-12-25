# macOS Platform Internals

OS mechanisms, AppKit/SwiftUI quirks, and packaging/signing constraints for `apps/macos` and
`ashley-platform::macos`. Routine build commands live in [AGENTS.md](../../AGENTS.md).

## Panel Windowing, Materials, and Liquid Glass

- **Panel configuration**: `LauncherPanel` is an `NSPanel` with `[.titled, .fullSizeContentView,
  .nonactivatingPanel]`, `moveToActiveSpace | fullScreenAuxiliary | stationary` collection behavior,
  `LSUIElement = true`, and a window level above `mainMenuWindow`, so summoning over fullscreen
  Spaces moves the panel onto the active Space without triggering a desktop switch, while Space
  transitions leave the panel behind on its original Space until summoned again. `AppDelegate`
  observes `NSWorkspace.activeSpaceDidChangeNotification` to dismiss a visible panel when
  `!panel.isOnActiveSpace` (avoiding false dismissal if a delayed ~1 s notification arrives after
  the panel was already re-summoned onto the destination Space), and
  `LauncherController.togglePanel` re-summons immediately when the hotkey fires while
  `!panel.isOnActiveSpace`. The title bar and standard window buttons are hidden so it presents as a
  floating launcher card.
- **Rim highlight, rounded clipping, and Liquid Glass**: `.titled`, `.fullSizeContentView`, and
  `isOpaque = true` are required on macOS 15 to preserve the native rim highlight and let the window
  clip a `.behindWindow` `NSVisualEffectView` (`popover` material, matching high-contrast floating
  panels over dark backgrounds) to its own rounded corners. `.borderless` and `isOpaque = false`
  drop the rim highlight, and `layer.cornerRadius` does not clip the behind-window material. On
  macOS 26+, `LauncherPanel` checks `#available(macOS 26.0, *)` at runtime and embeds the
  `NSHostingView` via `NSGlassEffectView.contentView` (with `isOpaque = false`, `backgroundColor =
  .clear`) instead of `addSubview` so glass z-ordering stays intact. Because `.fullSizeContentView`
  makes AppKit report the hidden title bar as a safe-area inset, `NSHostingView.safeAreaRegions`
  must be cleared to `[]` on both OS versions, and `NSHostingView.sizingOptions` is cleared to `[]`
  so SwiftUI constraints never resist dynamic panel height shrinks.
- **Placement and resizing**: Summoning coalesces initial sizing and cursor-screen positioning into
  a single `setFrame` anchored horizontally centred near the upper third of the `NSScreen`
  containing `NSEvent.mouseLocation`. Subsequent resizing keeps the configured `panel_width` fixed
  across compact, content-adaptive expanded list, and fixed split-detail heights while keeping
  `frame.maxY` and `frame.midX` fixed so the search bar stays put. `ResultListView` uses `VStack`
  for short lists (`<= 16` rows, covering every list below the 440 pt ceiling) and `LazyVStack`
  above that threshold, because `LazyVStack` emits unstable intermediate heights during row
  transitions. `ResultListMetrics` caches measured SwiftUI `Text` single-line heights rather than
  raw `NSFont` metrics (which under-report SwiftUI `Text` by 1–2 pt at sizes such as default 15 pt).
  `ContentView` gates expanded content on `view.visible`, and `LauncherPanel` / `ActionMenuPanel`
  retain the latest reported `(key, height)` measurement so `.onGeometryChange` callbacks emitted
  before `updateLayoutMetrics` runs are never lost.
- **Non-blocking shell effects and icon cache**: Confirmation side effects avoid blocking
  `@MainActor` ahead of `Effect::HidePanel`: `Effect::CopyText` writes directly to
  `NSPasteboard.general`, app/file/URL/reveal actions use non-blocking `NSWorkspace.shared` APIs,
  and `Effect::FocusWindow` runs off `@MainActor`. `IconCache` resolves memory hits, `symbol:`, and
  `pid:` keys synchronously and moves filesystem `stat`, disk PNG cache I/O, CoreGraphics thumbnail
  rendering, and ImageIO PNG encoding off `@MainActor`.
- **Floating menu child panels**: The `Cmd+K` context action menu runs in a child `ActionMenuPanel`
  (`addChildWindow(..., ordered: .above)`) anchored to the bottom-right of the scrollable result
  area, and the bottom-left footer app menu runs in a matching child `FooterMenuPanel` anchored to
  the bottom-left above the footer bar, so both float outside short panels without stretching
  `LauncherPanel`. `windowDidResignKey` is deferred one runloop turn to handle key-window handoffs
  between the parent and child panels cleanly.
- **Outside-click dismissal and IME candidates**: Because `.nonactivatingPanel` in an inactive
  `.accessory` app does not reliably receive `windowDidResignKey` when clicking another app
  (especially the already-frontmost app or Desktop), `AppDelegate` pairs `windowDidResignKey` with
  visible-only global/local mouse-down monitors and
  `NSWorkspace.didActivateApplicationNotification`. Do not replace these monitors with a full-screen
  transparent click-catcher window: WindowServer still delivers and decodes the full mouse-move
  stream on `NSEventThread` even when `ignoresMouseEvents = true`. Because `LauncherPanel` keeps
  `.titled` + `.fullSizeContentView`, AppKit retains a 28 pt hidden titlebar
  (`NSTitlebarContainerView` / `_titlebarActivationRegion`) along the top edge. WindowServer
  intercepts mouse-downs in that titlebar drag band and surfaces them through the global monitor
  rather than the local monitor, so `handleGlobalMouseDown()` resolves the frontmost window under
  `NSEvent.mouseLocation` via `NSWindow.windowNumber(at:belowWindowWithWindowNumber:)` and
  `NSApp.window(withWindowNumber:)` and ignores clicks hitting `LauncherPanel`, `ActionMenuPanel`,
  `FooterMenuPanel`, the status item, or child/popup windows. The mouse monitor also skips external
  floating overlays (`kCGWindowLayer > 0`, inspected directly via CoreFoundation collections rather
  than bridged dictionaries or `CGRect(dictionaryRepresentation:)`, which throws an Objective-C
  exception on unexpected bounds field types) while a search field has active IME marked text so
  clicking a candidate window never dismisses the panel. As a known caveat (tracked in
  [todo.md](todo.md)), any third-party transparent click-through overlay with `alpha > 0` and
  `kCGWindowLayer > 0` under the pointer can also match this check during active IME composition.

## CJK IME, Input Sources, and Settings Window

- **IME-safe search input**: Search inputs wrap AppKit `NSTextField` via `NSViewRepresentable`
  rather than SwiftUI `TextField` so `control(_:textView:doCommandBy:)` and local key monitors
  inspect `NSTextView.hasMarkedText()` before intercepting `Up`, `Down`, `Return`, `Escape`, or
  `Backspace` on empty input.
- **Input source switching**: When `panel_input_source` is configured, `ashley-core` records the
  pre-open OS input source on `PanelShown` and emits `Effect::SelectInputSource`. The macOS shell
  executes it synchronously on the main thread via Carbon TIS (`TISCreateInputSourceList`,
  `TISCopyCurrentKeyboardInputSource`, `TISSelectInputSource`), which works reliably inside
  `.nonactivatingPanel` where `NSTextInputContext.current()` may be absent. Because
  `.nonactivatingPanel` leaves the previous application frontmost, `Effect::RestoreInputSource` is
  emitted before `LaunchApp` / `FocusWindow` / `HidePanel` and restores the prior input source only
  when the active source still matches the one Ashley applied, preserving any manual IME switch made
  while the panel was open.
- **Settings window lifecycle**: The settings window is instantiated only on
  `Effect::OpenSettingsWindow`, rendered declaratively from `SettingsSchema` (populated with enabled
  OS input sources via `InputSourcesUpdated`), and deallocated in `windowWillClose` so it uses zero
  idle memory. Its `NSWindow` includes `.fullSizeContentView`, uses `toolbarStyle = .unified` with
  an empty `NSToolbar`, and hosts `SettingsView` via `NSHostingController` (with minimum size
  declared on the SwiftUI root). The sidebar stays permanently visible via
  `NavigationSplitView(columnVisibility: .constant(.all))` and `.toolbar(removing: .sidebarToggle)`
  (placed before `.navigationSplitViewColumnWidth` so width constraints are preserved), keeping the
  full-height sidebar, split divider, and detail-pane title aligned in the unified titlebar. While
  the settings window is open, the app temporarily switches its activation policy from `.accessory`
  to `.regular` so Settings has a Dock icon, app switcher entry, and standard menu bar
  (`Cmd+W`/`Cmd+M`/`Cmd+H`/`Cmd+Q` and Edit shortcuts), returning to `.accessory` once the window
  closes.

## Hotkey, App Discovery, and Window Switching

- **Global hotkey and optional `Cmd+Tab` takeover**: The primary launcher hotkey uses Carbon
  `RegisterEventHotKey`, which fires over fullscreen Spaces without requiring Accessibility or Input
  Monitoring permissions. Because Carbon cannot intercept macOS Dock's reserved `Cmd+Tab` shortcut,
  enabling `general.replace_system_window_switcher` activates `CmdTabInterceptor`, a session-level
  active `CGEventTap` (`.cgSessionEventTap` / `.headInsertEventTap`, requiring Accessibility) that
  strictly intercepts `Cmd+Tab` and `Cmd+Shift+Tab` (leaving `Cmd+Option+Tab`, `Cmd+Control+Tab`,
  and `Cmd+Backtick` untouched), re-enables itself on `tapDisabledByTimeout`, tracks hold state
  synchronously in the tap callback for FIFO blind-switch confirmation on `Cmd` release, and skips
  showing `LauncherPanel` for 100ms on the first press so quick blind switches complete via
  synchronous `CGWindowList` pruning (~1ms) and a serialized coalescing `WindowFocusExecutor`
  without flashing UI. Under macOS Secure Event Input (password fields or Terminal Secure Keyboard
  Entry), the OS bypasses third-party event taps and falls back to the native App Switcher.
- **Bilingual app discovery**: Discovery scans `/Applications`, `/System/Applications`,
  `/System/Applications/Utilities`, `~/Applications`, and `Finder.app`, resolving both POSIX
  symlinks and macOS Finder Aliases (`CFURL` bookmark resolution with `WithoutUIMask |
  WithoutMountingMask` so offline volumes never prompt or hang) for both `.app` bundles and
  subfolders while guarding against link cycles. Resolved target `.app` paths are stored in
  `payload.path` and `icon_key` so icons load without alias badges. Bundle inspection handles all
  three macOS `.app` layouts: standard deep bundles (`Contents/Info.plist` + `Contents/Resources`),
  Apple Silicon wrapped iOS/iPadOS bundles (`WrappedBundle/Info.plist` + `WrappedBundle/`), and
  shallow iOS-style bundles (`Info.plist` and `.lproj` at the bundle root, such as PlayCover apps).
  Localization reads `Info.plist`, modern `InfoPlist.loctable` binary plists (used by system apps
  such as Finder and Calculator), and classic `<locale>.lproj/InfoPlist.strings` (binary/XML plists
  or UTF-16/UTF-8 `.strings`) across the system's preferred languages
  (`CFLocaleCopyPreferredLanguages`) plus English and Chinese locales. The primary `title` resolves
  to the user's preferred localized name when an explicit `InfoPlist.loctable` or
  `.lproj/InfoPlist.strings` entry matches, and otherwise falls back to the on-disk `.app` filename
  stem (matching Finder and Launchpad instead of raw `Info.plist` `CFBundleDisplayName` /
  `CFBundleName` short names such as VS Code's `Code`, while still respecting
  `CFBundleDevelopmentRegion` when a bundle omits its base language from `loctable`). `subtitle`
  carries the English name (from explicit English localizations or the `.app` stem) only when it
  differs from `title` (otherwise `None`), and all distinct names (including `Info.plist`
  `CFBundleDisplayName` and `CFBundleName`) remain searchable as aliases (suppressing duplicate
  `matched_alias` labels in `ashley-core` when the matched alias already matches `subtitle`).
  Curated bilingual aliases keyed by `CFBundleIdentifier` augment macOS system apps for historical
  renames (`System Preferences`, `iTunes`, `Address Book`, `iCal`, `Grab`) and common cross-platform
  names (`Task Manager`, `Notepad`, `File Manager`) without ingesting noisy Spotlight
  `MDItemKeywords`.
- **System Settings discovery**: Scans `com.apple.Settings.extension.ui` `.appex` bundles under
  `/System/Library/ExtensionKit/Extensions` and `System Settings.app/Contents/PlugIns` (requiring
  `allowsXAppleSystemPreferencesURLScheme`), plus third-party `.prefPane` bundles under
  `/Library/PreferencePanes` and `~/Library/PreferencePanes`, skipping internal dynamic extensions
  (`FollowUpSettingsExtension`, `HeadphoneSettings`). Bilingual names come from `InfoPlist.loctable`
  and `Localizable.loctable` (including `alt_name` and polymorphic `representations` sidebar keys
  such as Battery/Energy and Siri/Apple Intelligence), with typographic hyphens/spaces normalized to
  ASCII, plus curated per-extension bilingual aliases for historical pane names (`Apple ID`,
  `Profiles`, `Do Not Disturb`, `Security & Privacy`) and everyday terms (`Dark Mode`, `Volume`,
  `壁纸`, `存储空间`). `GeneralSettings.appex`'s `hosted_bundles` labels General sub-panes, and
  curated deep anchors (Privacy & Security permissions, Network, Keyboard, Desktop & Dock, Sharing)
  are emitted when their parent `.appex` exists. Panes open via `Effect::OpenUrl`
  (`x-apple.systempreferences:<bundle_id>[?<anchor>]`) or `Effect::OpenFile` for `.prefPane`
  bundles, and `NSWorkspace.shared.icon(forFile:)` resolves native extension and pane icons via
  `IconCache`.
- **Window switching**: Enumeration combines `CGWindowListCopyWindowInfo` (standard desktop layer
  `0` across Spaces for process discovery, plus all-layer `kCGWindowName` titles keyed by
  `CGWindowID`) with Accessibility `AXWindows` (`AXUIElement`) queried concurrently per process via
  GCD `dispatch_apply_f` (batched `AXSubrole`/`AXTitle` reads and a 200ms per-element messaging
  timeout) when trusted, so minimised and off-Space windows are discovered and helper windows are
  filtered out. When Screen Recording permission is granted (optional, exposed via
  `CGPreflightScreenCaptureAccess` / `CGRequestScreenCaptureAccess` in Settings under
  `Permissions`), native WindowServer `kCGWindowName` titles take precedence over `AXTitle` so
  Chromium browsers report clean Mission-Control page titles instead of screen-reader `AXTitle`
  strings carrying memory alerts or app-name suffixes, and missing or ungranted `kCGWindowName`
  entries fall back to `AXTitle`. Because `kCGWindowOwnerName` is localized to the active display
  language, `windows.rs` resolves each PID's enclosing `.app` bundle via `proc_pidpath` and caches
  bilingual names from `apps::inspect_app_bundle` so English and Chinese app names both match open
  windows on any locale. Enumeration preserves WindowServer front-to-back z-order (layer-0 windows
  before higher-layer dialogs) as the fallback order for windows not yet observed in focus history.
  `WindowFocusTracker` tracks global focus MRU via `NSWorkspace.didActivateApplicationNotification`,
  `activeSpaceDidChangeNotification`, and a single dynamic `AXObserver` attached only to the
  frontmost process (`kAXFocusedWindowChangedNotification` and `kAXMainWindowChangedNotification`),
  running all AX IPC off `@MainActor` on a coalesced serial queue so tab switches and typing produce
  zero wakeups. `focused_window_id_for_pid` reads `AXFocusedWindow` (filtering non-window roles,
  non-standard subroles, and negative desktop `kCGWindowLayer` so Finder Desktop resolves to `None`
  while real Finder folder windows resolve normally) and falls back to matching the topmost
  on-screen layer-0 `CGWindow` owner PID when Accessibility is untrusted. On summon,
  `LauncherController` awaits both the full window refresh and a focused-window calibration for up
  to a 45ms budget before ordering `LauncherPanel` front so the first frame shows the current list
  and calibrated MRU order without background polling or whole-system `AXTitleChanged` observers. If
  a busy app exceeds the budget, closed windows are synchronously pruned via WindowServer
  (`CGWindowListCopyWindowInfo` across all layers) before display and any slower snapshot updates
  asynchronously once ready. Raising a window sets the 200ms per-element messaging timeout,
  unminimises `AXMinimized`, sets `AXMain`, performs `AXRaise`, and sets `AXFrontmost` on the owning
  process via `_AXUIElementGetWindow` mapping, then records the focused window ID upon success.
- **Removable disk discovery and ejection**: `ashley-platform::macos::disks` enumerates mounted
  local browsable block volumes via `getfsstat` (`MNT_LOCAL` without `MNT_DONTBROWSE`, skipping
  system paths, CoreSimulator runtimes, and hidden `/Volumes/.*` entries) and inspects both the
  volume and its whole disk through `DiskArbitration` (`DADiskCopyDescription`). It includes
  external drives (`DADeviceInternal == false`), removable media (USB flash drives and SD cards),
  and virtual disk images (`Disk Image` / `Virtual Interface`), resolving native volume icons via
  `NSWorkspace.shared.icon(forFile:)` without persistent disk caching. `LauncherController` keeps
  the catalog fresh via `NSWorkspace` mount/unmount/rename notifications and `Effect::RefreshDisks`,
  and executes `Effect::EjectDisk` / `Effect::EjectAllDisks` off the main thread via
  `/usr/sbin/diskutil eject` (which resolves APFS containers back to their physical store or disk
  image and deduplicates sibling volumes sharing a whole disk).
- **Directory monitoring constraint (future watchers)**: Ashley does not run live filesystem
  watchers yet. Any future directory watcher (for example, auto-refreshing `/Applications` or a
  persistent file index) must use `FSEvents` rather than `open()` + `DispatchSource`, because
  `open()` + `DispatchSource` hangs on File Provider directories (such as iCloud Drive or
  `~/Library/CloudStorage`). Account for `FSEvents` semantics when designing watchers: `rename(2)`
  emits `Renamed` on both old and new paths, moves to Trash emit a single `Renamed` whose target no
  longer exists on disk (batched for multi-file drags), and callbacks arrive after `rename(2)` has
  already completed on disk.

## System Dictionary

`MacSystemDictionary` combines private `DictionaryServices` entry points
(`DCSGetActiveDictionaries`, `DCSCopyActiveDictionaries`, `DCSCopyRecordsForSearchString`,
`DCSRecordCopyData`, resolved via `dlsym` with fallback to public `DCSCopyTextDefinition`) and
AppKit's public `NSSpellChecker` (`completions` and `guesses`).

- Lookups rank candidates across four deduplicated tiers: exact match first, frequency-ordered Latin
  completions from `NSSpellChecker`, bilingual trie prefix and phrase matches across active offline
  dictionaries in Dictionary.app priority order (skipping network services), and spelling
  suggestions when no exact match exists.
- The macOS shell executes dictionary queries with zero debounce on a dedicated serial queue using
  latest-request coalescing, warms active dictionary indices and AppleSpell on startup, and
  suppresses `"No Definitions Found"` while a lookup is still in flight.

## Packaging, Signing, and Deferred Keychain Helper

- **UniFFI binding pipeline**: `Scripts/build-rust.sh` builds `apps/macos/build/lib/libashley_ffi.a`
  and runs `uniffi-bindgen` (`0.32.2`, aligning with `NordSecurity/uniffi-bindgen-cs` for future
  Windows C# bindings) against the first single-architecture slice to emit `ashley_ffiFFI.h`,
  `module.modulemap`, and `ashley_ffi.swift` under `apps/macos/build/generated/`. `Package.swift`
  declares `ashley_ffiFFI`, `AshleyFFI` (linking `libashley_ffi.a`), `AshleyBridge`, and the
  `Ashley` executable target.
- **Self-signed certificate and keychain quirks**: `Scripts/sign-app.sh` signs nested Mach-O
  executables inside-out before signing the outer bundle. `Scripts/create-signing-cert.sh` generates
  a 100-year self-signed RSA-2048 code-signing certificate whose Designated Requirement is
  `identifier "com.balthild.ashley" and certificate root = H"<sha1>"` (independent of `cdhash`), so
  macOS TCC grants survive rebuilds without a paid Apple Developer account. When
  `MACOS_SIGN_IDENTITY=auto`, `sign-app.sh` imports the `.p12` into a throwaway keychain, prepends
  it to the user keychain search list (because `codesign --keychain` alone cannot find identities
  outside the search list), extracts the SHA-1 hash with `security find-certificate -a -Z`
  (self-signed certs do not appear under `find-identity -v`), and restores the original search list
  in an `EXIT HUP INT TERM` trap.
- **TCC `csreq` poisoning from in-place ad-hoc bundle overwrites**: On Apple Silicon, `swift build`
  emits a linker-ad-hoc-signed executable (`designated => cdhash H"..."`). Running `make macos-app`
  (`Scripts/bundle.sh`) replaces `apps/macos/build/Ashley.app` in place with that ad-hoc bundle
  without stopping a running signed instance or running `sign-app.sh` (running `make macos-run`
  without `MACOS_SIGN_IDENTITY=auto` produces the same ad-hoc bundle). Because `tccd` validates
  static code requirements against the bundle on disk (logging `-67034` when disk and running code
  diverge), any subsequent prompting TCC check from the running app (for example,
  `kTCCServiceMediaLibrary` during `f ` file search) sees the ad-hoc `cdhash` and re-prompts.
  Approving that prompt overwrites the stored TCC `csreq` with the ad-hoc `cdhash`, causing a second
  re-prompt after the next self-signed `make macos-run` restores the `certificate root` requirement.
  `kTCCServiceAccessibility` also fails validation while the on-disk bundle is ad-hoc, but it never
  auto-prompts or overwrites its stored `csreq`, so it recovers once the self-signed bundle is
  restored. Routine verification therefore runs `make macos-build` instead of `make macos-app`.

### Deferred: Keychain Helper

Ashley does not store secrets in the macOS Login Keychain yet. If secret storage is added later
without a paid Team ID, note that macOS binds a Keychain item's `partition_id` to `cdhash:` when no
Team ID is present, causing re-prompts on every rebuild even under a self-signed certificate. The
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
