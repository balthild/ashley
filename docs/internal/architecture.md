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
  `ViewState`. It handles native window materials, global hotkeys, IME composition, focus, and
  rendering a small fixed set of native views. It forwards user events back to Rust and executes
  emitted `Effect` commands via `ashley-platform`.

Native shells do not parse mode prefixes, rank items, or decide action availability. Crate
dependencies are strictly one-way (`calc`, `match`, and `dict` are leaves):

```text
ashley-calc  ──┐
ashley-match ──┼─> ashley-core ──┬─> ashley-platform ──┐
ashley-dict  ──┴─────────────────┴─────────────────────┴─> ashley-ffi
```

| Crate | Must not |
| - | - |
| `ashley-calc` | Perform I/O, network requests, or hold app state. |
| `ashley-match` | Touch OS APIs or hold app state. |
| `ashley-dict` | Depend on platform UI frameworks. |
| `ashley-core` | Perform I/O or call OS APIs. |
| `ashley-platform` | Own UI interaction state. |
| `ashley-ffi` | Contain business logic. |

## Interaction Model

- **Prefix modes and history**: Configured mode prefixes are whitespace-free keywords (defaults `w`
  for window switching, `f` for file search, `d` for dictionary lookup, `e` for disk ejection)
  triggered by a trailing Space in default mode. Typed queries in default mode search applications,
  system settings, commands (including `Eject All Disks`), and inline calculator expressions while
  excluding open windows and individual disks, whereas empty default input still surfaces open
  windows and recent items when enabled. Window switching mode lists and searches open windows
  directly without a split detail pane. Empty queries in both window switching mode and the default
  mode's open-window section share pure MRU focus ordering (driven by
  `InputEvent::WindowFocusChanged`, with platform-supplied z-order as fallback for unobserved
  windows). Typed window queries continue ranking by match score plus frecency. An optional quick
  window switcher session (`general.replace_system_window_switcher`, driven by
  `InputEvent::WindowSwitcherStep`) reuses `ModeId::Windows` directly without recording history or
  frecency, highlights index `1` when the currently focused window is at index `0` (or index `0`
  when focus is outside standard windows such as Finder Desktop), optimistically advances MRU on
  confirmation for rapid blind switching, and enables wrap-around list navigation while normal
  summoning keeps list navigation clamped. Eject mode lists and searches mounted removable drives,
  external disks, and virtual disk images without a split detail pane (showing `"No ejectable
  disks"` when none are mounted). `ViewState` emits the active mode pill, placeholder text, scoped
  providers, and footer hints. `Escape` closes the context action menu when open and otherwise
  dismisses the panel directly in any mode without clearing input first. `Backspace` on empty input
  exits prefix modes. Default mode keeps a persisted MRU query history (recorded on confirm and on
  panel dismissal via `Escape` or `PanelHidden`) for shell-style `Up`/`Down` recall on empty input.
  Special prefix modes never write bare mode prefixes into default query history, though a
  default-mode query whose text matches a prefix keyword is still recorded normally. File and
  dictionary modes surface their own persisted recent items when their query is empty. In file mode,
  queries starting with `~` or `/` switch from recursive file search (`Effect::SearchFiles`) to
  direct filesystem path matching (`Effect::MatchFilePath` / `InputEvent::FilePathResults`):
  existing directories (and symlinks to directories) list their contents, existing files show only
  that file itself, nonexistent paths prefix-match entries in their parent directory, and `Tab`
  (`InputEvent::CompleteSelection`) fills the selected entry's path into the input (preserving `~`
  prefix style and appending `/` for directories).
- **Horizontal split detail pane**: When the active mode or selected item supplies detail content
  (such as structured dictionary entries or file metadata), `ViewState` enables a master-detail
  split. Shells render compact mode, an adaptive list height capped at the expanded ceiling, and
  split detail at a fixed split frame.
- **Context action menu**: Secondary actions (open, reveal, copy path, focus window) are emitted as
  structured `ActionItem` trees with keybinding metadata. Shells render and filter them as a
  keyboard-navigable overlay without inventing action rules.
- **Schema-driven settings**: Configuration options are described declaratively by `ashley-core`
  (groups, toggles, sliders, hotkey fields, path lists). Native shells render the form from that
  schema so adding a setting touches Rust once.

## Core Subsystems

### Bilingual Matching and Ranking

Existing launchers often fail bilingual users in two ways: they drop localised application names,
and they feed flattened pinyin strings into generic fuzzy matchers.

- **Bilingual alias records**: Platform discovery extracts distinct localised names across English
  and Chinese locales and stores them as aliases on a single record.
- **Syllable-aware polyphone matching**: Inspired by PinIn's element graph, `ashley-match` compiles
  each candidate character once into a syllable graph carrying deduplicated `(full, initial, final)`
  readings from `pinyin` (`plain` + `heteronym`) plus high-frequency overrides, avoiding exponential
  Cartesian expansion. Memoized DP walks syllable boundaries so contiguous full-pinyin prefixes and
  consecutive initials rank highest, mixed Han/Latin queries and optional fuzzy sounds are
  supported, mid-syllable splits are rejected, and scattered skips are heavily penalised. English
  aliases are scored with `nucleo-matcher` on a calibrated score scale, and each item keeps the
  highest score across its aliases while preferring primary-title highlights when the title
  highlights the same case-insensitive characters as the winning alias.
- **Transparent frecency**: Local selection frequency and recency break ties deterministically with
  no hidden suggestion feeds. Non-empty queries combine a low-cap global frecency bonus with a
  higher-cap query-affinity bonus (exact match or shared prefix of at least two characters against
  previously confirmed queries, bounded per item and overall) so frequent launches under one query
  do not override selections learned under a different query.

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
- **External-data contract and Frankfurter v2**: Rather than embedding networking or a separate
  effect system inside `ashley-calc`, missing exchange rates return
  `CalcError::MissingExternalData(ExternalDataKind::ExchangeRates)` and expired cached snapshots
  (default 6-hour TTL) still evaluate immediately while flagging `EvalResult::needs_refresh`.
  `ashley-core` deduplicates in-flight fetches (with a 60-second failure retry cooldown and an
  explicit retry action) and emits `Effect::FetchExchangeRates`. The native shell performs the HTTPS
  GET to `https://api.frankfurter.dev/v2/rates?base=USD` via its OS network stack (`URLSession` on
  macOS, respecting system proxies and TLS without adding a Rust HTTP/TLS dependency tree), passes
  the JSON payload to `ashley-platform::exchange_rates::parse_frankfurter_v2_rates` and atomic
  `exchange_rates.json` caching, and dispatches `InputEvent::ExchangeRatesUpdated`. Cached rates
  load at startup in `LauncherSession::open_persisted` so currency expressions work offline.
- **Launcher guardrails**: `ashley-calc` classifies bare numbers, bare single-letter constants
  (`e`), and bare units (`min`, `s`) as trivial so default-mode app search is not hijacked, while
  non-trivial calculations surface at index `0` with `Copy Result` (`↩`) and `Copy Number Only` /
  `Copy Expression` (`⌘K`) actions.
