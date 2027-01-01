# Architecture

## Design Constraints

Four constraints govern the design. When they conflict, earlier constraints win:

1. **Responsive invocation and low idle footprint.** A launcher lives in the background all day and
   is summoned mid-thought. Cold-feeling wakeups, heavy WebView processes, or IME glitches break
   muscle memory.
2. **Design precision and native feel.** Typography, spacing, contrast, and system materials
   (`NSVisualEffectView` / Liquid Glass on macOS, Acrylic / Mica on Windows) are core product
   requirements, not polish added at the end.
3. **One source of truth for UI logic.** Prefix-triggered modes, horizontal split detail panes,
   keyboard-driven context menus, and settings structure must be defined once rather than
   re-implemented per platform.
4. **Transparent, controllable ranking.** Matching and ordering must be explainable and local. There
   are no opaque recommendations.

## State Machine and Native Shell Boundary

Instead of embedding a WebView or betting on a cross-platform GPU toolkit with immature CJK IME
support, Ashley splits **UI logic** from **UI rendering**:

```text
InputEvent ──> ashley-core ──> (ViewState, Vec<Effect>)
```

- `ashley-core` owns modes, query parsing, index lookups, ranking, selection, split-detail layout
  decisions, action menus, and declarative settings schemas.
- Each native shell (SwiftUI + AppKit on macOS, WinUI 3 on Windows later) is a thin renderer over
  `ViewState`. It owns native window materials, global hotkeys, IME composition, focus, and
  rendering a small fixed set of native views. It forwards user and OS events to Rust as
  `InputEvent` values, runs high-level UI, clipboard, workspace, and HTTPS effects directly through
  non-blocking OS APIs (`NSPasteboard`, `NSWorkspace`, and `URLSession` on macOS), and calls
  `ashley-platform` (via `ashley-ffi`) for discovery, accessibility window activation, disk
  ejection, input-source switching, file search, dictionary lookup, exchange-rate parsing/caching,
  and local persistence.

Native shells do not parse mode prefixes, rank items, or decide action availability. Crate
dependencies are strictly one-way (`calc`, `match`, `store`, and `dict` are leaves):

```text
ashley-calc  ──┐
ashley-match ──┼─> ashley-core ────────────────┐
ashley-dict  ──┘   │    │                      ├─> ashley-ffi
     └─────────────┴────┼──> ashley-platform ──┼─> ashley (CLI/TUI)
ashley-store ───────────┘
```

| Crate | Must not |
| - | - |
| `ashley` | Duplicate core algorithms or depend on native desktop GUI frameworks. |
| `ashley-calc` | Perform I/O, network requests, or hold app state. |
| `ashley-match` | Touch OS APIs or hold app state. |
| `ashley-store` | Depend on `ashley-core`, domain models, or native desktop GUI frameworks. |
| `ashley-dict` | Depend on platform UI frameworks. |
| `ashley-core` | Perform I/O or call OS APIs. |
| `ashley-platform` | Own UI interaction state. |
| `ashley-ffi` | Contain business logic. |

## Interaction Model

### Modes and Prefix Switching

- **Default mode (`ModeId::Default`)**: Non-empty queries search installed applications, OS system
  settings, built-in commands (`Ashley Settings`, `Refresh Index`, `Eject All Disks`), and inline
  calculator expressions while excluding open windows and individual disks. Empty input surfaces
  open windows and recent items when enabled.
- **Prefix modes**: Configured mode prefixes are non-empty, whitespace-free, mutually distinct
  keywords (defaults `w` for `Windows`, `f` for `FileSearch`, `d` for `Dictionary`, `e` for
  `Eject`). Typing `<prefix>` followed by an ASCII space in default mode enters the target mode and
  forwards any trailing text after the space as its initial query.
- **Exit and dismissal**: `Backspace` on empty input exits a prefix mode back to default mode.
  `Escape` closes the context action menu when open and otherwise dismisses the panel immediately in
  any mode without clearing input first.

### Mode-Specific Workflows

- **Window switching and quick switcher**: `ModeId::Windows` lists and searches open windows across
  all virtual desktops/Spaces without a split detail pane. Both `ModeId::Windows` (empty and typed
  queries) and default mode's empty-query open-window section group windows by desktop via
  `WindowSpace` metadata: current-desktop windows (including sticky "All Desktops" windows with
  `space: None`) come first with no section header, followed by other desktops in Mission Control
  order (`Desktop N` or fullscreen app name(s)) with non-selectable `ResultRow.section_header`
  labels on each group's first row. Typed queries hide groups with zero matches, and default mode's
  empty query adds a `"Recent"` header when recent apps/commands follow open windows. Within each
  group, empty queries use focus-MRU ordering driven by `InputEvent::WindowFocusChanged` (with
  platform front-to-back z-order as fallback for unobserved windows), while typed queries rank by
  match score plus query-aware frecency. When `general.replace_system_window_switcher` is enabled,
  `InputEvent::WindowSwitcherStep` reuses `ModeId::Windows` with wrap-around list navigation
  (whereas normal summoning clamps navigation) and skips history and frecency recording. Initial
  forward blind activation (`Cmd+Tab`) stays within the current desktop. It highlights index `1`
  only when at least two current-desktop windows exist and the focused window sits at index `0`, and
  otherwise highlights index `0` so a single-window desktop keeps selection on the current window
  rather than jumping across Spaces. Subsequent `Tab` steps cycle across all desktop groups, initial
  backward activation highlights the last window, and confirmation optimistically advances focus MRU
  for rapid blind switching.
- **File search and path navigation**: In `ModeId::FileSearch`, normal queries dispatch
  `Effect::SearchFiles` against `ashley-platform::file_index::FileIndexService` (a peer-writable
  persistent flat parent-pointer arena stored in `file_index.bin`, built via `ignore::WalkParallel`
  without `.gitignore` parsing and filtering hidden entries, `excluded_paths`, and opaque macOS
  bundles, with bounded live walk as a cold-start fallback until the initial scan completes).
  Desktop and CLI/TUI processes coordinate via a non-blocking `file_index.maint.lock` lease and
  short `file_index.write.lock` monotonic atomic swaps so either side can build, catch up, watch,
  and persist the index without clobbering concurrent work (on macOS, peer readers also attach an
  in-memory-only `FSEvents` watcher so search stays real-time even if the lease holder has not
  flushed yet or is suspended, while only the lease holder writes `file_index.bin`). Single-term
  queries pre-filter via a 32-bit ASCII/pinyin `char_mask` and tier ASCII hits before `ashley-match`
  pre-ranking so matching a directory name does not flood results with descendant files, whereas
  multi-term queries exploit the arena's permanent `parent < child` invariant to propagate per-term
  directory hit masks in a single forward pass and rank parent-directory matches at a lower field
  weight than filename matches (only materializing full paths and `stat` metadata for the winning
  candidate pool). Queries starting with `/`, `~` (`~`, `~/...`, and `~\...` expanded against the
  home directory), or a Windows root (`C:\`, `C:/`, `\\...`) switch to direct filesystem path
  matching (`Effect::MatchFilePath` / `InputEvent::FilePathResults`). Existing directories (and
  symlinks to directories) list their contents (`Directory`), existing files and non-directory
  symlinks return that entry (`File`), and nonexistent paths prefix-match entries in their parent
  directory (`Prefix`, including trailing `/.` or `\.` for dotfiles). Pressing `Tab`
  (`InputEvent::CompleteSelection`) fills the selected entry's path for `Directory` and `Prefix`
  results, preserving `~` prefix and separator formatting and appending the matching directory
  separator.
- **Disk ejection**: Entering `ModeId::Eject` emits `Effect::RefreshDisks` and lists or searches
  mounted removable drives, external disks, and virtual disk images without a split detail pane.
  When no ejectable volumes are mounted, `ViewState` stays in `WindowTier::Compact` and overrides
  `placeholder` with `"No ejectable disks"`.

### History, Recent Items, and Input Source State

- **Default query history**: Default mode persists an MRU query history recorded on actionable
  confirmation and on panel dismissal (`Escape` or `PanelHidden`). Consecutive dismissals without
  confirming an item replace the previous dismissed entry instead of stacking cancelled queries,
  while confirming an item promotes or prepends the query so later dismissals do not overwrite it.
  Pressing `Up` on empty input while at selection index `0` enters shell-style `Up`/`Down` recall,
  and stepping `Down` past the newest entry restores empty input. Entering a prefix mode never
  writes the bare prefix keyword into default query history, whereas a default-mode query matching a
  prefix keyword without a trailing space is recorded normally.
- **Prefix-mode recent items**: `FileSearch` and `Dictionary` maintain separate persisted recent
  lists surfaced when their mode query is empty. Missing recent files are pruned on startup load,
  and dictionary history records both confirmed/copied entries and any resolved entry selected when
  dismissing the panel or switching modes. When a selected item in `FileSearch` or `Dictionary`
  exists in that mode's persisted history, the `⌘K` / `Ctrl+K` action menu exposes a destructive
  `Remove from History` action that deletes the entry via the history journal while keeping the
  panel open (and suppressing dismissal re-recording for a removed active dictionary lookup).
- **Per-panel input source restoration**: When `general.panel_input_source` is configured,
  `ashley-core` records the pre-open OS input source on `InputEvent::PanelShown`, emits
  `Effect::SelectInputSource`, clears the pending restore if `InputEvent::InputSourceChanged` /
  `record_input_source_change` observes a different active input source while the panel is open (so
  switching away and later switching back keeps the user's explicit choice), and otherwise emits
  `Effect::RestoreInputSource` ahead of confirmation, settings, or hide effects with a final
  expected-source check at restore time.

### Panel Tiers, Menus, and Settings Schema

- **Panel tiers and split detail pane**: `ViewState.window_tier` snaps between `Compact` (search bar
  only) and `Expanded`. Only `FileSearch` (selected file metadata) and `Dictionary` (structured
  entries or status messages) populate `ViewState.detail_pane`. In `Dictionary` mode, `ashley-core`
  suppresses `"No Definitions Found"` while a lookup is in flight unless the previous query already
  returned zero entries, preventing split-pane flicker across consecutive keystrokes.
- **Context action menu and footer**: `ashley-core` emits the primary (`↩`) and secondary actions
  for the selected item as a flat `ActionItem` list with display shortcut labels, and filters and
  ranks them in Rust on `InputEvent::ActionMenuQueryChanged`. `ViewState.footer_hints` drives
  right-hand footer action buttons (`FooterAction`), whereas native shells own the left-hand
  application menu (`Settings`, `About`, `Quit`).
- **Schema-driven settings**: `ashley-core` describes configuration via a 3-level `SettingsSchema`
  (`SettingGroup` -> `SettingSection` -> `SettingField` across `Toggle`, `Slider`, `Select`, `Text`,
  `Hotkey`, and `StringList`). Native shells render standard groups directly from that schema while
  supplying native views for platform-specific sections (such as macOS TCC `Permissions` inside
  `general` and the `about` group).

## Core Subsystems

### Bilingual Matching and Ranking

Existing launchers often fail bilingual users in two ways: they drop localized application names,
and they feed flattened pinyin strings into generic fuzzy matchers.

- **Locale-aware alias records**: Platform discovery extracts distinct localized names across the
  user's OS preferred languages plus English (at most one best-matching localization per preferred
  language, keeping Simplified, Traditional, and regional variants separate unless explicitly
  configured) and filters curated aliases for apps, system settings, disks, and built-in commands
  through `ashley-core::AliasLanguages`.
- **Syllable-graph polyphone matching**: Inspired by PinIn's element graph, `ashley-match` compiles
  each candidate character once into a syllable graph carrying deduplicated `(full, initial, final)`
  readings from `pinyin` (`plain` + `heteronym`), `ü`/`v` variants, and high-frequency polyphone
  overrides, avoiding exponential Cartesian expansion. Memoized DP walks syllable boundaries so
  contiguous full-pinyin prefixes and consecutive initials rank highest, mixed Han/Latin queries and
  optional fuzzy sounds are supported, mid-syllable splits and runs of more than four consecutive
  internal character skips are rejected, and scattered skips are penalized.
- **Multi-term AND scoring and cross-field alias selection**: Whitespace splits a query into
  independent literal fuzzy terms evaluated with unordered AND semantics. Each term takes its best
  score across `nucleo-matcher` (using literal `AtomKind::Fuzzy` atoms rather than fzf operator
  syntax) and the pinyin DP scorer on a calibrated scale; within a field, term scores sum with an
  in-order bonus, an overlap penalty, and a single merged coverage adjustment. `ashley-match` also
  exposes a zero-span single-term ASCII scoring path (`Matcher::score_text`) and a fuzzy-pinyin-safe
  32-bit character-presence mask (`char_mask_for_text` / `QueryMask`) used by `file_index` to
  pre-filter large filename arenas without dropping valid Han or diacritic-folded matches.
  `Matcher::match_fields` evaluates weighted fields with cross-field AND (so queries like `"zed
  ashley"` can match a window's app alias and title together) while granting a single-field cohesion
  bonus to full-weight fields. When a single secondary alias wins, `ashley-core` prefers
  primary-title highlights if they cover the same case-insensitive text, and suppresses
  `ResultRow.matched_alias` when it duplicates `subtitle`.
- **Transparent frecency**: Local selection frequency and recency break ties deterministically with
  no hidden suggestion feeds. Non-empty queries combine a low-cap global frecency bonus with a
  higher-cap query-affinity bonus (exact match or shared prefix of at least two characters against
  previously confirmed queries) so frequent launches under one query do not override selections
  learned under a different query. Stored global and per-query records are bounded per item and per
  category (`app:`, `setting:`, `cmd:`, `file:`, `win:`, `disk:`) with frecency-preserving eviction
  so high-churn files and ephemeral windows cannot evict long-lived app rankings. Every indexed item
  exposes a `Reset Ranking` action in the `⌘K` / `Ctrl+K` action menu that clears all global and
  per-query frecency records for that item via `FrecencyEvent::ResetItem` (re-ranking in place while
  keeping the panel open, or acting as a silent no-op when the item has no stored frecency).

### Dictionary Model

`ashley-dict` defines a structured entry model (headword, phonetics, parts of speech, senses,
source) and a `DictionaryProvider` trait. The macOS system provider is documented in
[macos.md](macos.md#system-dictionary), and cross-platform offline providers are tracked in
[todo.md](todo.md#deferred-features).

### Calculator and Dimensional Engine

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
- **Zero-I/O external-data contract**: Missing exchange rates return
  `CalcError::MissingExternalData(ExternalDataKind::ExchangeRates)`, while expired cached snapshots
  (default 6-hour TTL) still evaluate immediately and flag `EvalResult::needs_refresh`.
  `ashley-core` deduplicates in-flight fetches (with a 60-second failure retry cooldown), emits
  `Effect::FetchExchangeRates`, and surfaces inline calculator status rows for loading rates,
  unavailable rates (with an explicit `↩` retry action), and incompatible unit dimensions.
- **Native HTTPS fetch and offline cache**: The platform shell fetches
  `https://api.frankfurter.dev/v2/rates?base=USD` via its OS network stack (`URLSession` on macOS,
  respecting system proxies and TLS without adding a Rust HTTP/TLS dependency tree), passes the JSON
  payload to `ashley-platform::exchange_rates::parse_frankfurter_v2_rates` for atomic
  `exchange_rates.json` caching, and dispatches `InputEvent::ExchangeRatesUpdated`. Cached rates
  load at startup in `LauncherSession::open_persisted` so currency expressions work offline.
- **Launcher guardrails and actions**: Bare numbers (including unary `+`/`-`), single-letter
  constant `e`, and bare units or currency codes (`min`, `s`, `usd`, `$`) are suppressed before
  evaluation so default-mode app search is not hijacked and bare currency codes never trigger
  network fetches. ASCII word constants (`pi`, `tau`) are appended after search hits when result
  capacity remains. Non-trivial expressions (and `π`, `τ`) surface at index `0` with `Copy Result`
  (`↩`), `Copy Number Only` (`⌘⇧C`, emitted when the result carries a unit), and `Copy Expression`
  (via `⌘K`, copying `<expression> = <result>`).
