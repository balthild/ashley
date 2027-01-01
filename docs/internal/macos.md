# macOS Platform Internals

OS mechanisms, AppKit/SwiftUI quirks, and packaging/signing constraints for `apps/macos` and
`ashley-platform::macos`. Routine build commands live in [AGENTS.md](../../AGENTS.md).

## Floating Panel and Windowing

### Panel Configuration and Spaces

- **Floating panel style**: `LauncherPanel` is an `NSPanel` with `[.titled, .fullSizeContentView,
  .nonactivatingPanel]`, a window level above `mainMenuWindow`, hidden titlebar and traffic-light
  buttons, and `isMovableByWindowBackground = true`, paired with `LSUIElement = true` in
  `Info.plist` and `.accessory` activation policy.
- **Spaces and fullscreen behavior**: `moveToActiveSpace | fullScreenAuxiliary | stationary` moves
  the panel onto the active fullscreen or desktop Space when summoned without triggering a Space
  switch, while leaving it behind on manual Space transitions. `AppDelegate` observes
  `NSWorkspace.activeSpaceDidChangeNotification` and dismisses only when `!panel.isOnActiveSpace`
  (avoiding false dismissal if a delayed ~1 s notification arrives after re-summoning onto the
  destination Space), and `LauncherController.togglePanel` re-summons immediately when invoked while
  `!panel.isOnActiveSpace`.

### Materials, Liquid Glass, and Hosting View Overrides

- **macOS 15 vibrancy vs. macOS 26 Liquid Glass**: On macOS 15, `.titled`, `.fullSizeContentView`,
  and `isOpaque = true` preserve the native rim highlight and let the window clip a `.behindWindow`
  `NSVisualEffectView` (`.popover` material) to its rounded corners (`.borderless` and `isOpaque =
  false` drop the rim highlight, and `layer.cornerRadius` does not clip behind-window vibrancy). On
  macOS 26+, `#available(macOS 26.0, *)` sets `isOpaque = false` and `backgroundColor = .clear` and
  embeds `NSHostingView` via `NSGlassEffectView.contentView` rather than `addSubview` so glass
  z-ordering stays intact.
- **Hosting view and scroll drag overrides**: `NSHostingView.safeAreaRegions` is cleared to `[]` on
  both OS versions so AppKit's hidden `.fullSizeContentView` titlebar adds no top inset, and
  `sizingOptions` is cleared to `[]` so SwiftUI constraints never resist dynamic panel height
  shrinks. Because SwiftUI's backing `HostingScrollView` defaults to `mouseDownCanMoveWindow ==
  true`, `ResultListView` places a pass-through `NonDraggableView` (`mouseDownCanMoveWindow ==
  false`) behind the `ScrollView` so dragging inside results never drags the window.

### Placement and Adaptive Height Stabilization

- **Cursor-screen placement and top-edge pinning**: Summoning coalesces initial sizing and
  positioning into a single `setFrame`, centering horizontally on the `NSScreen` containing
  `NSEvent.mouseLocation` with the top edge anchored 22% down from `visibleFrame.maxY`
  (`topAnchorRatio = 0.22`). Subsequent resizes keep `panel_width`, `frame.maxY`, and `frame.midX`
  fixed across compact (`60` pt), content-adaptive expanded list (`440` pt total panel ceiling), and
  fixed split-detail (`460` pt) frames so the search bar stays put.
- **List measurement stability**: `ResultListView` uses eager `VStack` for short lists (`<= 16`
  rows, covering every list below the `440` pt panel ceiling) and `LazyVStack` above `16` rows
  because `LazyVStack` emits unstable intermediate heights during row transitions.
  `ResultListMetrics` caches single-line heights measured from SwiftUI `Text` via
  `NSHostingView.fittingSize` rather than raw `NSFont` metrics (which under-report SwiftUI `Text` by
  1-2 pt). `ContentView` gates expanded content on `view.visible`, and `LauncherPanel` and
  `ActionMenuPanel` retain the latest `(key, height)` `.onGeometryChange` report so measurements
  emitted before `updateLayoutMetrics` runs are never lost.

### Child Menu Panels and Outside-Click Dismissal

- **Floating child menu panels**: `ActionMenuPanel` (`Cmd+K`, anchored bottom-right above the
  footer) and `FooterMenuPanel` (bottom-left app menu above the footer, including a `#if DEBUG`
  `Restart to Release` handoff item) attach via `addChildWindow(..., ordered: .above)` so both can
  float outside short panels without stretching `LauncherPanel`. `windowDidResignKey` is deferred
  one runloop turn for clean parent/child key handoffs, and `AppDelegate`'s local mouse-down monitor
  snapshots child-menu open state before `.leftMouseDown` closes the child panel so clicking a
  parent footer toggle button closes the menu rather than re-opening it on `.leftMouseUp`.
- **Outside-click monitors**: Because `.nonactivatingPanel` in an inactive `.accessory` app does not
  reliably receive `windowDidResignKey` when clicking the already-frontmost app or Desktop,
  `AppDelegate` pairs `windowDidResignKey` with visible-only global/local mouse-down monitors and
  `NSWorkspace.didActivateApplicationNotification`. Do not replace these monitors with a full-screen
  transparent click-catcher window: WindowServer still decodes and delivers the full mouse-move
  stream on `NSEventThread` even when `ignoresMouseEvents = true`.
- **Hidden 28 pt titlebar band and IME candidate overlays**: Because `LauncherPanel` uses `.titled`
  - `.fullSizeContentView`, AppKit retains a 28 pt hidden titlebar (`NSTitlebarContainerView` /
    `_titlebarActivationRegion`) whose mouse-downs WindowServer surfaces through the global monitor
    rather than the local monitor. `handleGlobalMouseDown()` resolves the frontmost window under
    `NSEvent.mouseLocation` via `NSWindow.windowNumber(at:belowWindowWithWindowNumber:)` and
    `NSApp.window(withWindowNumber:)` and ignores clicks hitting Ashley's panels, status item, or
    child/popup windows. While a search field has active IME marked text,
    `isExternalFloatingOverlay(at:)` inspects `CGWindowListCopyWindowInfo` directly via unbridged
    CoreFoundation collections (avoiding `CGRect(dictionaryRepresentation:)`, which throws an
    Objective-C exception on unexpected bounds field types) and ignores external floating overlays
    (`alpha > 0`, `kCGWindowLayer > 0`) so clicking an IME candidate window never dismisses the
    panel (caveat tracked in [todo.md](todo.md#deferred-features)).

## Input, Effects, and Settings Window

### CJK IME and Carbon TIS Input Sources

- **IME-safe search input, `NSTextInputClient` proxy isolation, and persistent field editors**:
  `SearchField` wraps AppKit `NSTextField` via `NSViewRepresentable` so
  `control(_:textView:doCommandBy:)` inspects `NSTextView.hasMarkedText()` before intercepting `Up`,
  `Down`, `Return`, `Tab`, `Escape`, or empty-input `Backspace`, and mutates the live field editor's
  `string` directly rather than `NSTextField.stringValue` (which triggers `NSControl.abortEditing`
  and tears down `NSTextInputContext`). `LauncherPanel`'s local key monitor likewise checks
  `hasMarkedText()` before intercepting modifier shortcuts (`Cmd+K`, `Ctrl+N`/`P`, `Cmd+,`,
  `Cmd+Return`, `Cmd+Shift+C`) and discards stray keys reaching the panel after dismissal starts.
  `LauncherPanel` and `ActionMenuPanel` each supply a dedicated `LauncherFieldEditor` (`NSTextView`)
  via `windowWillReturnFieldEditor(_:to:)` whose `inputContext` wraps a non-`NSView`
  `TextInputClientProxy` (`NSObject: NSTextInputClient`). On macOS 14+, `-[NSTextInputContext
  activate]` unconditionally calls `-[TUINSCursorUIController activate:]` with `self.client`. When
  `client` is an `NSView`, `TextInputUIMacHelper` attaches `TUINSWindow` (backed by a `ViewBridge`
  `NSRemoteView` to `CursorUIViewService`) and registers KVO on the window's `"visible"` keypath,
  stalling `orderOut(nil)`, `CA::Transaction::commit()`, and `-[TUINSWindow close]` behind 500 ms
  `SLSCATransaction` fences on `.nonactivatingPanel` (even when `TISSelectInputSource` ran before
  show, because `SystemUIServer` replies asynchronously 15-110 ms later). Because
  `-[TUINSCursorUIController activate:]` checks `[client isKindOfClass:[NSView class]]`, forwarding
  through `TextInputClientProxy` prevents `TUINSWindow` and `ViewBridge` from attaching while
  preserving IME marked text and candidate-window positioning (`firstRect`). On dismissal,
  `LauncherPanel.hidePanel()` calls `orderOut(nil)` immediately and clears marked text (only when
  `hasMarkedText()` is true), editor text, and undo history on the next runloop turn without calling
  `makeFirstResponder(nil)` or destroying `NSTextInputContext`. Keeping the field editor attached
  preserves HIToolbox's deactivated `TSMDocument` slot across `TSMSimulateAppDeactivated` and
  `TSMSimulateAppActivated` so subsequent summons reactivate immediately instead of arming
  HIToolbox's 250 ms `InstallActivateTSMDocument_Timer` (which buffers early IME keystrokes on
  `.nonactivatingPanel`), while a one-shot post-key-focus `inputContext?.activate()` (on a 15 ms
  post-show task or the first `keyDown`, whichever comes first) cancels that 250 ms timer on the
  initial cold summon.
- **Carbon TIS input source switching, restore deferral, and change observation**:
  `ashley-platform::macos::input_source` implements `SelectInputSource` and `RestoreInputSource` on
  `@MainActor` via Carbon TIS (`TISCreateInputSourceList`, `TISCopyCurrentKeyboardInputSource`,
  `TISGetInputSourceProperty`, `TISSelectInputSource`), which works reliably inside
  `.nonactivatingPanel` where `NSTextInputContext.current()` may be absent. `LauncherController`
  runs `Effect::SelectInputSource` synchronously before `showOnCursorScreen` and defers
  `Effect::RestoreInputSource` until `LauncherPanel` has ordered out and completed its post-hide
  editor cleanup (coalescing an unexecuted restore back into `currentInputSource` if re-summoned
  before that turn, and flushing synchronously on app termination) so `IMKServer` and
  `SystemUIServer` IPC stay off the synchronous dismissal frame. While an auto-switched panel
  session is visible, `LauncherController` observes both
  `kTISNotifySelectedKeyboardInputSourceChanged` on `DistributedNotificationCenter` (registered with
  `.deliverImmediately` so inactive `.accessory` delivery is never coalesced) and
  `NSTextInputContext.keyboardSelectionDidChangeNotification` on `NotificationCenter.default`,
  forwarding the live TIS source ID via `recordInputSourceChange` and stopping observation once a
  divergence clears the pending restore or the panel dismisses.

### Shell Effect Dispatch and Icon Cache

- **Non-blocking effect split**: Confirmation side effects avoid blocking `@MainActor` ahead of
  `Effect::HidePanel`: `LauncherController` runs `CopyText` (`NSPasteboard.general`) and
  app/file/URL/reveal actions (`NSWorkspace.shared`) directly in Swift, performs
  `FetchExchangeRates` via `URLSession`, debounces in-memory `SearchFiles` (`session.searchFiles`)
  by 15ms while running `MatchFilePath` (`~` or `/`) immediately, and dispatches `FocusWindow` (on
  `WindowFocusExecutor`, falling back to `NSRunningApplication.activate()` on error) and `EjectDisk`
  / `EjectAllDisks` off `@MainActor` via `platformExecuteEffect`.
- **`IconCache`**: Resolves `NSCache` memory hits, `symbol:`, and `pid:` keys synchronously on
  `@MainActor`, while moving filesystem `stat`, disk PNG cache I/O, 128 px CoreGraphics thumbnail
  rendering, and ImageIO PNG encoding off `@MainActor`. Volume icons (`volume:`) stay memory-only
  and are invalidated on mount/unmount/rename notifications, and app icons (`app:`) invalidate in
  memory when live app-directory events report affected bundles (or all `app:` keys on root/symlink
  changes and manual index refreshes).

### Settings Window Lifecycle and Chrome

- **Zero-idle lifecycle and custom views**: Instantiated only on `Effect::OpenSettingsWindow` and
  deallocated in `windowWillClose`. Renders standard `SettingsSchema` groups declaratively while
  appending a native macOS `Permissions` section (Accessibility, Screen Recording, and Full Disk
  Access) to `general` and rendering a native `AboutSettingsView` for the `about` group.
- **Unified titlebar and permanent sidebar**: Uses `.fullSizeContentView` and `toolbarStyle =
  .unified` with an empty `NSToolbar`, hosting `SettingsView` via `NSHostingController` (with
  minimum size declared on the SwiftUI root). `NavigationSplitView(columnVisibility:
  .constant(.all))` and `.toolbar(removing: .sidebarToggle)` (placed before
  `.navigationSplitViewColumnWidth` so width constraints survive) keep the sidebar permanently
  visible and aligned with the unified titlebar.
- **Activation policy switching**: While Settings is open, the app switches from `.accessory` to
  `.regular` (re-activating on the next runloop turn after WindowServer promotes the policy) so
  Settings gets a Dock icon, App Switcher entry, and standard menu bar (`Cmd+W`/`Cmd+M`/`Cmd+H` and
  Edit shortcuts, with `validateMenuItem` disabling `Cmd+H` whenever launcher panels are key),
  returning to `.accessory` when Settings closes. `Quit Ashley` intentionally omits the `Cmd+Q` key
  equivalent in both the app menu and `StatusBarController` so `Cmd+Q` cannot accidentally terminate
  the background launcher.

## Hotkeys, Discovery, Window Switching, and Disks

### Global Hotkey and Cmd+Tab Takeover

- **Primary hotkey**: Uses Carbon `RegisterEventHotKey`, firing over fullscreen Spaces without
  Accessibility or Input Monitoring permissions.
- **Optional `Cmd+Tab` takeover**: Because Carbon cannot intercept macOS Dock's reserved `Cmd+Tab`,
  enabling `general.replace_system_window_switcher` activates `CmdTabInterceptor`, a session-level
  active `CGEventTap` (`.cgSessionEventTap` / `.headInsertEventTap`, requiring Accessibility) hosted
  on a dedicated `.userInteractive` background `CFRunLoop` thread (`EventTapThread`, lazily spawned
  only when enabled) so main-thread layout work cannot trigger `tapDisabledByTimeout`. It strictly
  intercepts `Cmd+Tab` and `Cmd+Shift+Tab` (leaving `Cmd+Option+Tab`, `Cmd+Control+Tab`, and
  `Cmd+Backtick` untouched), re-enables itself on both `tapDisabledByTimeout` and
  `tapDisabledByUserInput`, and listens for `NSWorkspace.didWakeNotification`,
  `NSWorkspace.screensDidWakeNotification` (with a +3s follow-up check), and
  `com.apple.screenIsUnlocked` to recover from sleep/lock tap disables and refresh window state. It
  tracks hold state synchronously in the tap callback for FIFO confirmation on `Cmd` release and
  delays showing `LauncherPanel` by 100ms on the initial press (revealing immediately if a second
  step arrives) so single blind switches complete via a synchronous WindowServer snapshot
  (`platform_quick_window_snapshot` / `WindowsSynced`, which uses `CGWindowListCreate` for all-layer
  pruning without plist serialization, `SLSCopyManagedDisplaySpaces` for live `active_space_ids` so
  cached windows flip `WindowSpace.is_current` immediately across Space transitions,
  `OptionOnScreenOnly` for topmost layer-0 checks and on-screen backfill of uncached MRU windows
  newly focused since the last full `WindowsUpdated` refresh so ordered-out background windows and
  off-Space windows never flash into the list, on-demand `CGWindowListCreateDescriptionFromArray`
  only when a freshly probed focused window is absent from the on-screen list filtered to opaque
  `layer == 0` surfaces, a 15 ms-capped `AXFocusedWindow` probe only on a frontmost mismatch, and
  strictly verified focused/MRU plus allowlisted self windows so unverified layer-0 XPC/view-service
  helpers never flash into the list) and `WindowFocusExecutor` without flashing UI, while keeping
  the background full AX refresh running after confirmation so authoritative titles and bilingual
  aliases settle silently. Under macOS Secure Event Input, the OS bypasses third-party event taps
  and falls back to the native App Switcher.

### Application and System Settings Discovery

- **App roots, aliases, and bundle layouts**: Scans `/Applications`, `/System/Applications`,
  `/System/Applications/Utilities`, `~/Applications`, `/System/Library/CoreServices/Applications`,
  and `Finder.app` (up to depth 2), resolving both POSIX symlinks and Finder Aliases (`CFURL`
  bookmark resolution with `WithoutUIMask | WithoutMountingMask` so offline volumes never prompt or
  hang) across folders and `.app` bundles with link-cycle guards. For each discovered `.app` bundle,
  non-recursively inspects standard nested companion app subdirectories (`Contents/Applications` and
  `Contents/Developer/Applications`, surfacing tools such as Xcode's `Instruments.app` and
  `Simulator.app`) while skipping `LSUIElement` helpers inside nested subdirectories and
  `/System/Library/CoreServices/Applications` (top-level user roots keep `LSUIElement` menu-bar
  apps). Resolved target `.app` paths are stored in `payload.path` and `icon_key` so icons load
  without alias badges. Bundle inspection supports standard deep bundles (`Contents/Info.plist`),
  Apple Silicon wrapped iOS/iPadOS bundles (`WrappedBundle/Info.plist`), and shallow root bundles
  (`Info.plist` at the bundle root).
- **Locale-aware app naming**: Localization reads `Info.plist`, binary `InfoPlist.loctable`, and
  `<locale>.lproj/InfoPlist.strings` (binary/XML plists or UTF-16/UTF-8 `.strings`) across
  `CFLocaleCopyPreferredLanguages` plus an English baseline. Primary `title` resolves from explicit
  `loctable` / `.strings` entries matching the user's preferred languages, respects
  `CFBundleDevelopmentRegion` when base localizations are omitted, and otherwise falls back to the
  `.app` filename stem (or English localized name) rather than raw `Info.plist` short names such as
  VS Code's `Code`. `subtitle` carries the English name only when it differs from `title`, while
  aliases collect at most one best-matching bundle localization per preferred language (avoiding
  cross-script leakage such as `zh-Hant` terms on a `zh-Hans` system) alongside script-filtered
  curated `CFBundleIdentifier` aliases (historical renames such as `System Preferences` / `iTunes`
  and cross-platform terms such as `Task Manager` / `Notepad`) without ingesting noisy Spotlight
  `MDItemKeywords`.
- **Live application directory watching**: `ashley-platform::macos::app_watcher::AppWatcher`
  monitors `watched_app_roots()` (`/Applications`, `/System/Applications`,
  `/System/Library/CoreServices/Applications`, `~/Applications` even before it exists, and resolved
  symlink/alias targets) via `CoreServices` `FSEvents` (`kFSEventStreamCreateFlagFileEvents |
  kFSEventStreamCreateFlagWatchRoot`) scheduled on a serial `QOS_CLASS_UTILITY` GCD queue with
  `FSEventStreamSetDispatchQueue` (zero idle threads, safe on File Provider paths where `open()` +
  `DispatchSource` hangs). Event filtering ignores dot-prefixed entries (`.DS_Store`, `.localized`,
  hidden staging bundles), entries deeper than `max_depth = 2`, and irrelevant bundle internals
  while retaining `.app` bundle create/remove/rename/replace events (including Finder Trash
  `Renamed` events and APFS `/System/Volumes/Data` prefixes), `Info.plist`, `InfoPlist.loctable`,
  `*.lproj/InfoPlist.strings`, `Icon\r`, nested companion app subdirs, vendor subfolders, symlinks,
  Finder Aliases, and stream-level rescan flags (`MustScanSubDirs`, `RootChanged`, `Mount`,
  `Unmount`). Relevant batches coalesce behind a 400ms trailing debounce, invalidate
  `BUNDLE_ALIAS_CACHE` in `windows.rs`, and notify both `apps/macos` (via UniFFI
  `AppDirectoryWatcher` / `AppChangeObserver`, invalidating affected `IconCache` entries and
  triggering `refreshApps()`) and the `ashley` TUI.
- **Persistent multi-volume file-index watching**:
  `ashley-platform::file_index::watcher_macos::MacFileIndexWatcher` uses per-device
  `FSEventStreamCreateRelativeToDevice` scheduled on a serial `QOS_CLASS_UTILITY` GCD queue (never
  `open()` + `DispatchSource`, which hangs on File Provider directories such as iCloud Drive and
  `~/Library/CloudStorage`). Because user roots can span nested mount points (for example a
  dedicated case-sensitive APFS volume mounted under a case-insensitive home volume), target
  discovery enumerates `getfsstat` local mounts under `search_paths`, attaches one device-relative
  stream per `(dev_t, relative_path)` (Apple's `FSEventStreamCreateRelativeToDevice` accepts a
  single path per stream), and captures conservative pre-scan cursors via
  `FSEventsGetLastEventIdForDeviceBeforeTime` + `FSEventsCopyUUIDForDevice`. On restart, persisted
  `(mount_point, volume_uuid, last_event_id)` cursors pass directly into `sinceWhen` to replay
  offline changes up to `kFSEventStreamEventFlagHistoryDone` for both the desktop app and
  short-lived CLI/TUI sessions (peer readers also run an in-memory-only `FSEvents` watcher so they
  stay real-time without rewriting `file_index.bin` or re-reading snapshots, and cursor-only
  `last_event_id` advances without tree or volume-topology changes skip redundant disk rewrites).
  Canonical device-relative callback paths remap back to configured indexed roots (handling `/var`
  -> `/private/var` symlinks and `/System/Volumes/Data` prefixes), reconcile affected directories by
  exact UTF-8 name equality (preserving case-sensitive APFS siblings), and fall back to subtree or
  full rescans on `MustScanSubDirs`, dropped/wrapped event flags, UUID rotation, or
  `Mount`/`Unmount` topology changes.
- **Optional Full Disk Access**: Because macOS has no public preflight API for
  `kTCCServiceSystemPolicyAllFiles`,
  `ashley-platform::macos::permissions::is_full_disk_access_granted` probes FDA-only non-prompting
  paths via `open(O_RDONLY)` (`~/Library/Application Support/com.apple.TCC/TCC.db` first, falling
  back to `/Library/Preferences/com.apple.TimeMachine.plist` and Safari's `CloudTabs.db` /
  `Bookmarks.plist` only when a prior candidate is missing or hits POSIX `EACCES`, short-circuiting
  on TCC `EPERM`). In Settings under `General` -> `Permissions`, `Grant…` opens
  `x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles`, and
  `LauncherController.refreshPermissions()` triggers `session.refreshFileIndex()` whenever Full Disk
  Access transitions from ungranted to granted so previously blocked directories are indexed.
- **System Settings discovery**: Scans `com.apple.Settings.extension.ui` `.appex` bundles
  (`allowsXAppleSystemPreferencesURLScheme`) under `/System/Library/ExtensionKit/Extensions` and
  `System Settings.app/Contents/PlugIns` (skipping internal `FollowUpSettingsExtension` and
  `HeadphoneSettings`), plus third-party `.prefPane` bundles in `/Library/PreferencePanes` and
  `~/Library/PreferencePanes`. Resolves primary `title` in `CFLocaleCopyPreferredLanguages` order
  (honoring `CFBundleDevelopmentRegion` when base localizations are omitted) and extracts
  English-baseline plus per-preferred-language aliases from `InfoPlist.loctable`,
  `.lproj/InfoPlist.strings`, and `Localizable.loctable` (`alt_name`, polymorphic `representations`
  sidebar keys, and `GeneralSettings.appex` `hosted_bundles`) via the shared `LocaleQuery` with
  ASCII hyphen/whitespace normalization, augments them with script-filtered curated aliases and
  localized deep anchors (Privacy & Security, Network, Keyboard, Desktop & Dock, Sharing), and opens
  panes via `Effect::OpenUrl` (`x-apple.systempreferences:<bundle_id>[?<anchor>]`) or
  `Effect::OpenFile`.

### Window Enumeration, Focus MRU, and Activation

- **Hybrid CG + AX + SkyLight cross-Space enumeration**: Combines `CGWindowListCopyWindowInfo` (cold
  start) and `CGWindowListCreate` + `CGWindowListCreateDescriptionFromArray` (warm snapshots that
  cache confirmed excluded-helper `CGWindowID`s, pruned against live IDs on every call, so thousands
  of leaked `0x0` `CursorUIViewService` windows are skipped before plist serialization while
  preserving exact global z-order and live metadata for every non-helper window). It filters to
  opaque `layer == 0` entries before reading `kCGWindowName`, owner names, or z-order,
  batch-verifies any remaining `AXWindows` `CGWindowID`s via
  `CGWindowListCreateDescriptionFromArray`, and runs concurrent per-process `AXWindows` queries via
  GCD `dispatch_apply_f` (batched `AXSubrole`/`AXTitle` reads and a 200ms per-element messaging
  timeout) when Accessibility is trusted. Process seeding skips system UI daemons (`Window Server`,
  `WindowManager`, `Dock`, `Control Center`, `Notification Center`, `Spotlight`) and XPC service
  processes (`processType == 'XPC!'` via `GetProcessInformation` with `#pragma pack(push, 2)` 64-bit
  `ProcessInfoRec`, cached per `(pid, owner_name)`, with narrow user-facing exceptions for
  `Passwords.app` and Android Emulator `qemu-system*`). Per-window filtering also deduplicates
  repeated `AXWindows` entries per PID and rejects transparent (`alpha == 0`, such as Outlook
  reminder phantoms) or non-zero-layer (`layer != 0`, such as floating HUDs/toasts or desktop
  replacements) CG entries that still carry `AXStandardWindow` / `AXDialog` subroles. Because
  `kCGWindowOwnerName` follows the active display locale, `windows.rs` resolves each PID's enclosing
  `.app` bundle via `proc_pidpath` and caches bilingual names from `apps::inspect_app_bundle`.
- **Cross-Space topology, naming, and off-Space AX resolution**: Because AppKit's `AXWindows`
  filters non-minimized, non-hidden windows to active managed Spaces, `enumerate_windows` queries
  SkyLight `SLSCopyManagedDisplaySpaces`, `SLSCopyWindowsWithOptionsAndTags`, and
  `SLSWindowQueryWindows` / `SLSWindowIterator*` to build the Mission Control Space topology and
  discover active off-Space windows (`level == 0`, `parent == 0`, document tag `0x1`, ordered-in
  attribute `0x2`, opaque, `>= 50x50`, non-excluded PID). Regular desktops (`type == 0`) receive
  Mission Control's 1-based English names (`Desktop 1`, `Desktop 2`, ...) and Fullscreen Spaces
  (`type == 4`) are named from their owning app(s) (joining Split View pairs with `" & "`, fallback
  `"Fullscreen"`). Windows assigned to multiple Spaces including an active Space ("All Desktops"
  sticky windows) keep `space: None` so they stay pinned to the current desktop group even across
  immediate fast-snapshot Space transitions, whereas single-Space active windows retain their
  `WindowSpace` so `WindowsSynced` (`active_space_ids`) flips `is_current` immediately on Space
  changes. When an off-Space window lacks `kCGWindowName` (Screen Recording ungranted), `windows.rs`
  resolves its `AXTitle` via `AXFocusedWindow`/`AXMainWindow` and a time-bounded cached
  `_AXUIElementCreateWithRemoteToken` scan (20-byte `(pid, 0, 'coco', element_id)` token gated on
  `AXRole == "AXWindow"`), falling back to the app owner name.
- **Screen Recording window titles**: When optional Screen Recording permission
  (`CGPreflightScreenCaptureAccess` / `CGRequestScreenCaptureAccess` in Settings under `General` ->
  `Permissions`) is granted, native `kCGWindowName` titles override `AXTitle` so Chromium browsers
  report clean page titles without screen-reader memory alerts or app suffixes, falling back to
  `AXTitle` when ungranted or empty.
- **Event-driven focus MRU and 45ms summon budget**: `WindowFocusTracker` observes app activation
  and Space notifications plus a single dynamic `AXObserver` (`kAXFocusedWindowChangedNotification`,
  `kAXMainWindowChangedNotification`, and `kAXWindowCreatedNotification`) attached only to the
  frontmost PID on a coalesced serial queue (re-probing focus once attached to catch newly launched
  apps whose first window appears after activation) so typing and tab switches produce zero wakeups.
  Intra-app `AXObserver` callbacks coalesce behind a 60ms quiet settle window so multi-window raise
  bursts commit only their final resting window to MRU instead of scrambling order with intermediate
  siblings, while cross-app activations and Space transitions probe immediately (Space transitions
  also trigger a background `refreshWindows()` when no summon or quick-switcher session is active so
  cached windows stay aligned with the destination Space). `focused_window_id_for_pid` reads
  `AXFocusedWindow` (rejecting non-window/non-sheet roles and negative desktop `kCGWindowLayer` so
  Finder Desktop resolves to `None`, while resolving modal sheets, positive-layer modal/floating
  panels such as `NSModalPanelWindowLevel = 8`, transparent surfaces, untitled/child dialogs, and
  helper panels back to an opaque `layer == 0` host window via `AXParent`, `AXMainWindow`, or the
  process's topmost on-screen `layer == 0` `CGWindow` so `Cmd+Tab` skips the focused host window)
  and falls back to the topmost on-screen layer-0 `CGWindow` owner PID when Accessibility is
  untrusted. On summon, `LauncherController` awaits full enumeration and focus calibration for up to
  45ms, falling back to `platform_quick_window_snapshot` (`WindowsSynced`) before display with async
  completion if a busy app exceeds the budget.
- **Self-owned Settings window inclusion**: Ashley never queries its own PID over Accessibility IPC
  (avoiding self-IPC deadlocks, floating launcher panels, and AppKit's layer-0 Space menu-bar
  backdrop windows). Instead, the shell passes open allowlisted `SelfWindow` descriptors (currently
  `SettingsWindow`) to `platform_enumerate_windows`, appends their IDs during `windowsPruned`,
  tracks `SettingsWindow` focus directly on `@MainActor` via `WindowFocusTracker` and
  `SettingsWindowController`, and handles self-PID `Effect::FocusWindow` on `@MainActor` (deferred
  one runloop turn via `WindowFocusExecutor` so `Effect::HidePanel` orders `LauncherPanel` out first
  and shares the generation counter with external AX switches).
- **Window activation (`FocusWindow`)**: For external PIDs,
  `ashley-platform::macos::windows::focus_window` locates the target `AXUIElement` via `AXWindows`
  and `_AXUIElementGetWindow` (with synthetic ID fallback), falling back to
  `AXFocusedWindow`/`AXMainWindow` and cached/scanned `_AXUIElementCreateWithRemoteToken` for
  off-Space windows, applies the 200ms messaging timeout, clears `AXMinimized`, fronts the single
  target window via dynamically loaded SkyLight `_SLPSSetFrontProcessWithOptions` (`mode = 0x200`,
  `userGenerated`) paired with `SLPSPostEventRecordTo` (`makeKeyWindow`), then sets `AXMain` and
  performs `AXRaise`. If an off-Space window cannot be resolved via AX (such as a non-Cocoa app
  without remote tokens), `focus_window` still attempts SkyLight single-window fronting directly by
  `CGWindowID` before returning `WindowNotFound`. Sending the paired `SLPSPostEventRecordTo`
  synthetic mouse-down (`0x01`) and mouse-up (`0x02`) records is mandatory alongside `mode = 0x200`:
  without it, WindowServer makes the process frontmost (menu bar and keyboard routing switch) while
  leaving the AppKit `NSWindow` out of `keyWindow` state (gray traffic lights, unfocused terminal
  cursors, and key-window shortcuts such as Zed's `Cmd+N` falling back to opening a new window
  instead of a new tab). The 256-byte (`0xf8` declared length, 8 zero padding bytes) packet keeps
  both global (`0x10`) and window-relative (`0x20`) coordinates at a finite off-content point
  (avoiding `(0, 0)` screen-origin clicks, `NaN` sanitization into window content, and resize
  borders), preserves the live left mouse button state from `CGEventSourceButtonState` in CGEvent
  field 108 (`0xc4`) so mid-drag switches do not cancel file drags, and always emits the matching up
  event after down so SDL clients never get stuck in a pending focus-click state. If either SkyLight
  symbol is unavailable or returns an error, `focus_window` falls back to setting `AXFrontmost` on
  the owning application `AXUIElement`. `LauncherController` then records the focused window ID in
  MRU state. See [decisions.md](decisions.md) for the rationale behind this choice and the
  clean-room research rules for `alt-tab-macos` and `DockDoor`.

### Removable Disk Discovery and Ejection

- **Enumeration**: `ashley-platform::macos::disks` enumerates mounted local browsable `/dev/disk*`
  volumes via `getfsstat` (`MNT_LOCAL` without `MNT_DONTBROWSE`, skipping system paths,
  `/Library/Developer` CoreSimulator runtimes, and hidden `/Volumes/.*` entries) and inspects both
  the volume and its whole disk via `DiskArbitration` (`DADiskCopyDescription`), including external
  drives (`DADeviceInternal == false`), removable/ejectable media, and virtual disk images.
- **Catalog refresh and whole-disk ejection**: `LauncherController` refreshes the disk catalog on
  `NSWorkspace` mount/unmount/rename notifications and `Effect::RefreshDisks`, and dispatches
  `Effect::EjectDisk` / `Effect::EjectAllDisks` off `@MainActor` via `platformExecuteEffect` into
  `ashley-platform::macos::disks`. In Rust, `eject_all_disks` deduplicates sibling volumes sharing a
  `DADiskCopyWholeDisk` whole disk and re-checks mount status before invoking `/usr/sbin/diskutil
  eject` (which resolves APFS synthesized containers back to their physical store or backing disk
  image).

## System Dictionary

- `MacSystemDictionary` (`crates/ashley-platform/src/macos/dictionary.rs`) resolves private
  `DictionaryServices` entry points (`DCSGetActiveDictionaries`, `DCSCopyActiveDictionaries`,
  `DCSDictionaryIsNetworkService`, `DCSCopyRecordsForSearchString`, `DCSRecordCopyData`, and
  headword accessors) via `dlsym` with fallback to public `DCSCopyTextDefinition`, and calls AppKit
  `NSSpellChecker` (`completions` and `guesses`) directly from Rust via the Objective-C runtime.
- Lookups deduplicate candidates across four ranked tiers: exact match first, frequency-ordered
  single-word Latin completions from `NSSpellChecker` verified against offline entries, bilingual
  trie prefix matches across active offline dictionaries in Dictionary.app priority order (skipping
  network services), and spelling suggestions when no exact match exists.
- `LauncherController` executes dictionary queries with zero debounce on a dedicated serial
  `DictionaryLookupWorker` queue using latest-request coalescing, and calls
  `MacSystemDictionary::warm_up()` at startup to prime active offline dictionary indices and
  AppleSpell. In-flight `"No Definitions Found"` suppression lives in `ashley-core` (see
  [architecture.md](architecture.md)).

## Packaging, Signing, and TCC

### UniFFI Static Archive and DMG Packaging

- `Scripts/build-rust.sh` builds `apps/macos/build/lib/libashley_ffi.a` (`lipo` across `ARCHS`) and
  runs `uniffi-bindgen` (`0.32.2`, aligned with `NordSecurity/uniffi-bindgen-cs` for Windows C#
  bindings) against the first single-architecture slice to emit `CAshley` (`ashley_ffiFFI.h`,
  `module.modulemap`) and `AshleyFFI` (`ashley_ffi.swift`) under `apps/macos/build/generated/`.
  `Package.swift` links `libashley_ffi.a` and required Apple frameworks into `AshleyFFI`, wrapped by
  `AshleyBridge` and the `Ashley` executable target.
- `Scripts/bundle.sh` generates `Contents/Resources/AppIcon.icns` from `assets/icon.png` via
  `Scripts/make-icns.swift` (cached in `apps/macos/build/AppIcon.icns` and referenced by
  `CFBundleIconFile = AppIcon` in `Info.plist`) and `Contents/Resources/StatusBarIcon.pdf` from
  `assets/symbol.svg` via `Scripts/make-status-icon.swift` (cached in
  `apps/macos/build/StatusBarIcon.pdf`, mapped 1:1 from `viewBox` up to macOS's `22 pt` status bar
  thickness and horizontally trimmed to artwork bounds for `NSStatusItem.variableLength`). Both
  scripts render directly via CoreGraphics rather than invoking `iconutil` or `actool`, keeping
  bundle assembly self-contained and working in sandboxed build environments.
- `Scripts/package-dmg.sh` generates a Retina drag-to-install background via
  `Scripts/dmg-background.swift` and invokes `mkdmg` to build
  `apps/macos/build/dist/Ashley-v<semver>.dmg`.

### Self-Signed Certificate, Keychain Quirks, and CI Releases

- `Scripts/create-signing-cert.sh` generates a 100-year self-signed RSA-2048 code-signing
  certificate whose Designated Requirement is `identifier "com.balthild.ashley" and certificate
  root = H"<sha1>"` (independent of `cdhash`), so TCC grants survive both local rebuilds and
  `.github/workflows/release.yml` DMG upgrades without a paid Apple Developer account.
- `Scripts/sign-app.sh` signs flat Mach-O executables in `Contents/MacOS/*` before signing the outer
  `.app` bundle. When `MACOS_SIGN_IDENTITY=auto`, it materializes the `.p12` from 1Password
  (`SIGNING_SOURCE=op`, item `Ashley-Signing`) or environment variables (`SIGNING_SOURCE=env`,
  `SIGNING_P12_BASE64` / `SIGNING_P12_PASSWORD` in CI), imports it into a throwaway keychain, runs
  `security set-key-partition-list -S apple-tool:,apple:,codesign: -s` so `codesign` never blocks on
  a GUI authorization prompt, prepends the keychain to the user search list (because `codesign
  --keychain` alone cannot locate identities outside the search list), extracts the SHA-1 hash with
  `security find-certificate -a -Z` (self-signed certificates are omitted by `find-identity -v`),
  and restores the original search list and deletes the keychain in an `EXIT HUP INT TERM` trap.

### TCC `csreq` Poisoning from Ad-Hoc Overwrites

- On Apple Silicon, `swift build` emits a linker-ad-hoc-signed executable (`designated => cdhash
  H"..."`). Running `make macos-app` (`Scripts/bundle.sh`) replaces `apps/macos/build/Ashley.app` in
  place with that ad-hoc bundle without stopping a running signed instance or running `sign-app.sh`
  (running `make macos-run` without `MACOS_SIGN_IDENTITY=auto` produces the same ad-hoc bundle).
- Because `tccd` validates static code requirements against the bundle on disk (logging `-67034`
  when disk and running code diverge), any subsequent prompting TCC check from the running app (for
  example, `kTCCServiceMediaLibrary` during `f ` file search walking `~/Music`) sees the ad-hoc
  `cdhash` and re-prompts. Approving that prompt overwrites the stored TCC `csreq` with the ad-hoc
  `cdhash`, causing a second re-prompt after the next self-signed `make macos-run` restores the
  `certificate root` requirement.
- `kTCCServiceAccessibility` also fails validation while the on-disk bundle is ad-hoc, but it never
  auto-prompts or overwrites its stored `csreq`, so it recovers once the self-signed bundle is
  restored. Routine verification therefore runs `make macos-build` instead of `make macos-app`.

## Deferred macOS Designs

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
