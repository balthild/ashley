# Roadmap and Deferred Work

Unimplemented roadmap items and deferred features. Implemented architecture and macOS platform
details live in [architecture.md](architecture.md) and [macos.md](macos.md).

## macOS Performance and Platform Fixes

Planned improvements from auditing Ashley's macOS shell and platform layer against real
WindowServer, AppKit, and Accessibility measurements. When benchmarking any of these items, launch
via `make macos-run` (LaunchServices) rather than executing the binary directly, avoid tight-loop
microbenchmarks for `setFrame` / `CGWindowList` / AX calls, and use `getrusage` plus wall-clock
timing with cross-process alternating A/B runs (since `xctrace` Running samples undercount blocking
IPC and subprocess waits).

### 1. Non-blocking Confirmation Effects and Bounded AX Focus Timeout

- Replace `/usr/bin/pbcopy` subprocess spawning for `Effect::CopyText` with native pasteboard access
  (`NSPasteboard.general`).
- Replace synchronous `/usr/bin/open` subprocess waits in
  `crates/ashley-platform/src/macos/effects.rs` (`LaunchApp`, `OpenFile`, `OpenUrl`, `RevealFile`)
  with native `NSWorkspace` APIs or background `Task.detached` execution in
  `LauncherController.handleEffect` so `Effect::HidePanel` is never delayed behind subprocess exit.
- Set `set_messaging_timeout(AX_MESSAGING_TIMEOUT_SECS)` on `app_ax` and `win_el` in
  `crates/ashley-platform/src/macos/windows.rs::focus_window` and execute window focusing off
  `@MainActor` (preserving `NSRunningApplication.activate()` fallback) so a hung target app cannot
  freeze the launcher for Apple's 6-second default AX timeout.

### 2. Off-main-thread `IconCache` I/O and Thumbnail Encoding

- Move PNG encoding and atomic disk-cache writes off `@MainActor` in
  `apps/macos/Sources/Ashley/IconCache.swift`, replacing deprecated `NSImage.lockFocus()` and
  `tiffRepresentation` conversion with direct `NSBitmapImageRep` / `CGContext` rendering.
- Move uncached `stat`, disk reads, and `NSWorkspace.shared.icon(forFile:)` calls off the SwiftUI
  `body` render path so `f ` file search and initial list scrolling render immediately with cached
  or placeholder icons and hydrate asynchronously.

### 3. Reduce Redundant `setFrame` Calls and Per-event `Config` FFI Copies

- Stop calling `session.config()` on every `LauncherController.dispatch(_:)` event. Refresh `config`
  only on configuration-changing transitions (or carry updated config explicitly).
- Eliminate the duplicate `panel.applyLayout` call during panel summon (`AshleyApp.swift` and
  `LauncherController.presentPanel`) and combine initial sizing with `positionOnCursorScreen()` into
  a single frame update before ordering front.
- Skip redundant `ListLayoutKey` allocations on updates that do not change row membership or layout
  metrics (such as selection-only navigation).

### 4. Trim `windows.rs` Enumeration Overhead

- In `crates/ashley-platform/src/macos/windows.rs::collect_cg_windows`, avoid duplicating
  `kCGWindowName` between the `titles` map and `CgWindowInfo` and avoid repeatedly copying
  `kCGWindowOwnerName` for multiple windows belonging to the same PID when Accessibility is trusted.
- Measure thread-creation overhead in `collect_ax_windows_parallel` (up to 12 fresh OS threads per
  summon) and replace `thread::scope` with a reusable worker pool if it is a measurable share of the
  45 ms summon budget.

### 5. Tighten Default File-search Traversal and Reuse Metadata

- Exclude `Library` by default in `Config::excluded_paths` (`crates/ashley-core/src/config.rs`,
  without overriding existing user configs) so default `~` searches do not exhaust
  `MAX_VISITED_ENTRIES` in `~/Library/Caches` or `Containers` or stall on File Provider trees under
  `~/Library/CloudStorage`.
- Reuse `ignore::DirEntry::metadata()` in `crates/ashley-platform/src/files.rs::path_to_record`
  before falling back to `std::fs::metadata(path)` to cut redundant `stat` syscalls.

### 6. CoreFoundation Direct Reads in `isExternalFloatingOverlay`

- Rewrite `AppDelegate.isExternalFloatingOverlay(at:)` in
  `apps/macos/Sources/Ashley/AshleyApp.swift` to read `CFArray` / `CFDictionary` / `CFNumber`
  directly instead of bridging `CGWindowListCopyWindowInfo` via `as? [[String: Any]]` and calling
  `CGRect(dictionaryRepresentation:)`, removing bridging overhead and preventing ObjC exception
  crashes when a bounds dictionary value has an unexpected type.

### 7. Bilingual Aliases for Open Windows

- Stop relying solely on localized `kCGWindowOwnerName` for `ItemKind::Window` aliases in
  `crates/ashley-platform/src/macos/windows.rs`.
- Resolve the owning app's bundle identity from PID and merge bilingual aliases from the discovered
  `.app` index (or bundle localization fallback) so English and Chinese app names both match open
  windows regardless of system locale.

### 8. Single-Space Panel Behavior Matching Raycast

- Remove `.canJoinAllSpaces` from `LauncherPanel` and `ActionMenuPanel`, keeping single-Space
  placement (`.moveToActiveSpace`, `.fullScreenAuxiliary`, and `.stationary`) so the panel stays on
  the Space where it was summoned and never slides into the destination Space during transitions.
- Observe `NSWorkspace.activeSpaceDidChangeNotification` to dismiss a visible panel after a Space
  change (noting that macOS delivers this notification roughly 1 s after a transition).
- Handle hotkey presses arriving before the delayed notification: when `viewState.visible` is true
  and `!panel.isOnActiveSpace`, re-summon on the active Space rather than hiding off-Space.
- Verify manually on macOS across normal Spaces, fullscreen Spaces, and trackpad Space swipes that
  summoning never triggers an unwanted desktop switch, then update [macos.md](macos.md) in the same
  commit.

## Windows Support (P4)

- **`ashley-platform::windows`**:
  - Bilingual application discovery combining `.lnk` localised names, executable version info, and
    UWP `AppxManifest.xml` resources.
  - Windows Settings discovery (`ms-settings:` URIs) feeding `InputEvent::SystemSettingsUpdated` and
    `Effect::OpenUrl`.
  - Window enumeration via `EnumWindows` with `DWMWA_CLOAKED` filtering, activated via `ShowWindow`
    and `SetForegroundWindow`.
  - Removable drive and virtual disk image discovery and safe ejection (`CM_Request_Device_Eject` /
    `IOCTL_STORAGE_EJECT_MEDIA`) feeding `InputEvent::DisksUpdated` and `Effect::EjectDisk` /
    `Effect::EjectAllDisks`.
  - Application and file icon extraction.
- **WinUI 3 shell**:
  - Thin native shell over `ViewState` / `InputEvent` / `Effect` using
    `NordSecurity/uniffi-bindgen-cs`.
  - Frameless `WS_EX_TOOLWINDOW` window with DWM Acrylic / Mica and rounded corners
    (`DWMWA_WINDOW_CORNER_PREFERENCE`), positioned on the monitor containing the cursor.

## Deferred Features

- **Cross-platform offline dictionary**: SQLite (ECDICT) or MDX provider behind `DictionaryProvider`
  alongside macOS `MacSystemDictionary` (required for Windows parity and optional custom lexicons on
  macOS).
- **Dedicated calculator card UI**: Default mode currently renders inline `RowKind::Calculator`
  results using standard `ResultRow` cells. A dedicated Raycast-style split expression/result card
  can be layered on later without changing `ashley-calc`.
- **macOS Keychain secret storage**: Deferred until Ashley stores secrets. Follow the standalone C
  helper design in [macos.md](macos.md#deferred-keychain-helper).
- **Third-party transparent overlays vs. IME outside-click guard**:
  `AppDelegate.isExternalFloatingOverlay(at:)` treats any external window under the cursor with
  `alpha > 0` and `kCGWindowLayer > 0` as an IME candidate popup during active composition. Keep an
  eye on whether desktop pets or screen-annotation overlays cause noticeable missed outside-click
  dismissals in practice before adding process or bounds heuristics.
