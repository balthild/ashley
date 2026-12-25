# Roadmap and Deferred Work

Unimplemented roadmap items, planned performance optimizations, and deferred features. Implemented
architecture and macOS platform details live in [architecture.md](architecture.md) and
[macos.md](macos.md).

## Performance Optimizations

### macOS Shell, Window Snapshot, and Discovery

- **WindowServer ID and on-screen snapshots (`crates/ashley-platform/src/macos/windows.rs`)**:
  `CGWindowListCopyWindowInfo(ExcludeDesktopElements, kCGNullWindowID)` without `OptionOnScreenOnly`
  serializes and deserializes binary-plist dictionaries for every off-screen WindowServer backing
  surface in the user session, stalling `@MainActor` during `quick_window_snapshot` (`Cmd+Tab`
  initial press and `showPanel` budget fallback) and contending on WindowServer's serialization lock
  against concurrent `cg_window_meta` and `enumerate_windows` calls:
  - Use `CGWindowListCreate(ExcludeDesktopElements, kCGNullWindowID)` in `live_window_ids` and
    `quick_window_snapshot` to fetch live `CGWindowID` values without plist dictionary
    serialization, preserving minimized and hidden-app windows during pruning.
  - Use `CGWindowListCopyWindowInfo(ExcludeDesktopElements | OptionOnScreenOnly, kCGNullWindowID)`
    in `quick_window_snapshot` to inspect topmost on-screen `layer == 0` windows, reading string
    fields only on candidate matches and calling `CGWindowListCreateDescriptionFromArray` on demand
    only when backfilling metadata for `1..2` uncached verified window IDs absent from the on-screen
    list.
  - In `collect_cg_windows`, filter `kCGWindowLayer` and `kCGWindowAlpha` before extracting string
    properties or populating lookup maps for irrelevant off-screen surfaces (or batch
    `CGWindowListCreateDescriptionFromArray` for the actual `CGWindowID`s returned by `AXWindows`).
  - Rewrite `cf_dict_string` to try `CFStringGetCStringPtr` (`kCFStringEncodingUTF8`) first and fall
    back to a single pre-sized `CFStringGetBytes` buffer instead of `CFString::to_string()`'s
    incremental `Display::fmt` allocations.
- **Allocation-free window pruning (`crates/ashley-core/src/index.rs`)**: Avoid allocating and
  hashing all session `live_window_ids` into a `HashSet<u64>` inside `SearchIndex::prune_windows`
  when pruning a small cached window list (sort `live_window_ids` in place and binary-search, or
  scan directly for small counts).
- **Typing layout invalidations, view caching, and panel resizing (`apps/macos/Sources/Ashley`)**:
  - Remove non-rendering `@State` writes (`scrollGeometry`, `measuredFramesKey`, `rowRanges`) and
    per-row `.onGeometryChange` (which embeds the whole-list `ListLayoutKey` and invalidates
    `ResultListView.body` a second time after every keystroke layout pass) in `ResultListView.swift`
    by targeting scroll offsets via `ResultListMetrics.estimatedRowRange` or storing imperative
    scroll metrics in a non-`@Observable` reference box without per-row whole-list keys.
  - Render plain SwiftUI `Text` directly in `highlightedText` when `spans`, `prefix`, and `suffix`
    are empty instead of constructing a `Foundation.AttributedString`, and isolate row content from
    `isSelected` and `isHovered` background fills so selection and hover moves do not rebuild text
    and icon views across all visible rows.
  - Cache the `"externaldrive"`, `"doc"`, and `"app"` placeholder `NSImage` assets as `static let`
    constants in `IconCache.swift` instead of calling `NSImage(systemSymbolName:)` on misses, and
    cache SF Symbol existence checks in `SymbolBadgeIconView` outside `body`.
  - Track the last applied `(fontSize, placeholder)` in `SearchField.Coordinator` to skip redundant
    `nsView.font` assignments and `NSAttributedString` allocations on keystrokes, and guard the
    async `window.makeFirstResponder(nsView)` call on `nsView.currentEditor() == nil` so summon does
    not tear down and recreate an already-active field editor.
  - Short-circuit `ListLayoutKey` allocation and `ResultListMetrics.estimatedHeight` traversal in
    `LauncherPanel.updateLayoutMetrics` when the row count already guarantees clamping to
    `maxExpandedListHeight`.
- **Application bundle localization scanning (`crates/ashley-platform/src/macos/apps.rs`)**:
  Precompute `query_locales` and `wanted_keys` once per `ScanContext` instead of rebuilding them per
  `.app` bundle. In `collect_localized_entries`, inspect existing `.lproj` subdirectories via a
  single `fs::read_dir(resources_dir)` (or skip `.lproj` probing when `InfoPlist.loctable` already
  resolved localizations and no `.lproj` directories exist) instead of issuing ~24
  `<locale>.lproj/InfoPlist.strings` `stat` calls per bundle.
- **Outside-click global monitor setup (`apps/macos/Sources/Ashley/AshleyApp.swift`)**: Defer
  `startOutsideDismissMonitoring()` (`NSEvent.addGlobalMonitorForEvents`, which performs synchronous
  HIToolbox `SyncEventMonitorMask` / `SLSNewConnection` WindowServer IPC on `@MainActor`) until the
  runloop turn after `showOnCursorScreen` (or retain a lightweight click-only monitor gated on panel
  visibility) so monitor registration stays off the initial presentation frame.

### Matching, State Machine, File Search, and Storage

- **Per-query compilation and DP scratch reuse (`crates/ashley-match`, `crates/ashley-core`)**:
  - Cache the compiled query state (`nucleo_matcher::pattern::Pattern` and normalized pinyin query)
    inside `Matcher` so a single search parses the query once per keystroke rather than re-parsing
    `Pattern::parse` and `normalize_query` across every candidate title and alias.
  - Reuse a `Vec<MemoEntry>` scratch buffer on `Matcher` across pinyin DP evaluations instead of
    allocating and freeing a fresh table per Han candidate, and narrow `MemoEntry`'s `next_node` and
    `next_q` indices from `usize` to `u16` (with safe bounds fallback) to shrink each cell from 24
    bytes to 8 bytes.
  - Leave `TextGraph.nodes` empty (`Vec::new()`) when a candidate contains no Han characters
    (`!has_han`, with an `O(1)` `text.is_ascii()` fast path), since `TextGraph::nodes()` is only
    read when `has_han()` is true.
  - Pre-normalize the frecency query once per search rather than inside `FrecencyStore::query_bonus`
    per hit, and sort lightweight hit descriptors before truncating to `limit` so
    `SearchIndex::search` only clones `IndexRecord` for the final top `limit` results.
- **Hidden-panel background updates (`crates/ashley-core/src/state.rs`, `crates/ashley-ffi`,
  `LauncherController.swift`)**: Skip `recompute_entries()` in `LauncherState::step` while
  `!self.visible` on background catalog and focus events (`WindowFocusChanged`, `AppsUpdated`,
  `SystemSettingsUpdated`, `WindowsUpdated`, `DisksUpdated`), since `PanelShown` and
  `WindowSwitcherStep` already recompute entries on summon. Expose a dedicated lightweight
  `LauncherSession::record_window_focus` FFI method for hidden-panel focus tracking so background
  window switches do not construct, serialize, and discard full `ViewState` snapshots over UniFFI.
- **File search prefilter alignment (`crates/ashley-platform/src/files.rs`)**: Remove the full-path
  `path.to_string_lossy().to_lowercase()` subsequence fallback in `passes_prefilter`, which
  allocates lowercased full-path strings across up to `25,000` non-matching entries and fills the
  candidate cap with parent-directory matches that `SearchIndex::rank_files` discards (because
  `rank_files` scores `title` only). Use allocation-free case-insensitive ASCII subsequence matching
  on `file_name`.
- **Compact JSON persistence (`crates/ashley-platform/src/storage.rs`)**: Serialize machine-managed
  JSON files (`frecency.json`, `history.json`, `exchange_rates.json`) with compact
  `serde_json::to_vec` instead of `to_string_pretty`, keeping pretty formatting exclusively for
  user-edited `config.toml`.

## Windows Support

- **`ashley-platform::windows`**:
  - Bilingual application discovery combining `.lnk` localized names, executable version info, and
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
- **Live filesystem and catalog watching**: Background auto-refresh for application directories or a
  persistent file index. On macOS, use `FSEvents` rather than `open()` + `DispatchSource`. See
  [macos.md](macos.md#deferred-live-directory-watching).
- **macOS Keychain secret storage**: Deferred until Ashley stores secrets. Follow the standalone C
  helper design in [macos.md](macos.md#deferred-keychain-helper).
- **Third-party transparent overlays vs. IME outside-click guard**:
  `AppDelegate.isExternalFloatingOverlay(at:)` treats any external window under the cursor with
  `alpha > 0` and `kCGWindowLayer > 0` as an IME candidate popup during active composition. Keep an
  eye on whether desktop pets or screen-annotation overlays cause noticeable missed outside-click
  dismissals in practice before adding process or bounds heuristics.
