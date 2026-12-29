# Roadmap and Deferred Work

Unimplemented roadmap items and deferred features. Implemented architecture and macOS platform
details live in [architecture.md](architecture.md) and [macos.md](macos.md).

## Cross-Platform CLI and TUI (`crates/ashley`)

Staged roadmap targeting an interactive terminal shell while starting with composable CLI tools:

- **Stage 1 (CLI companion)**:
  - `ashley calc`: single-shot expression evaluation, `--number-only`, shared `exchange_rates.json`
    with on-demand `ureq` refresh, and interactive REPL backed by `ashley-calc` (implemented).
  - `ashley match`: stdin bilingual polyphone-aware fuzzy filter with shared `config.toml`
    `fuzzy_pinyin` reuse, scoring, and highlighting backed by `ashley-match` (implemented).
  - `ashley pick`: streaming interactive single/multi-select picker (`fzf`-style) backed by
    `ashley-match`, `ratatui`, and `crossterm` (implemented).
  - Optional companion subcommands (`dict`, `explain`, `config`) once the core commands settle.
- **Stage 2 (Interactive TUI shell)**:
  - Standalone terminal launcher (`ashley`) driving `ashley-core` (`InputEvent` -> `(ViewState,
    Vec<Effect>)`) and `ashley-platform` with prefix modes, cross-platform file search and `Tab`
    path completion, split detail panes, `Ctrl+K` action menus, `$VISUAL`/`$EDITOR` integration,
    shared `exchange_rates.json`, shared `ashley-store` journals, and macOS apps, system settings,
    windows, system dictionary, and removable disks (implemented; non-macOS offline dictionary
    follows the cross-platform dictionary provider below).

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
- **Non-macOS live file-index watching**: Persistent file indexing (`file_index.bin`, peer-writable
  desktop/CLI lease coordination, and `ignore::WalkParallel` scans) is implemented cross-platform
  with live multi-volume `FSEvents` + `sinceWhen` catch-up on macOS
  ([macos.md](macos.md#application-and-system-settings-discovery)). Non-macOS platforms currently
  refresh stale snapshots on a background TTL; native Windows `ReadDirectoryChangesW` (plus optional
  elevated NTFS MFT / USN Journal via `usn-journal-rs` / `ntfs-reader`) and Linux `inotify` live
  watchers (alongside Windows `ReadDirectoryChangesW` app-directory parity) remain future platform
  adapters.
- **macOS Keychain secret storage**: Deferred until Ashley stores secrets. Follow the standalone C
  helper design in [macos.md](macos.md#deferred-keychain-helper).
- **Third-party transparent overlays vs. IME outside-click guard**:
  `AppDelegate.isExternalFloatingOverlay(at:)` treats any external window under the cursor with
  `alpha > 0` and `kCGWindowLayer > 0` as an IME candidate popup during active composition. Keep an
  eye on whether desktop pets or screen-annotation overlays cause noticeable missed outside-click
  dismissals in practice before adding process or bounds heuristics.
