# ashley

Cross-platform CLI for [Ashley](https://github.com/balthild/ashley), exposing Ashley's dimensional
calculator (`ashley-calc`) and bilingual polyphone-aware pinyin fuzzy matcher (`ashley-match`) for
terminal workflows.

## Installation

```sh
cargo binstall ashley
# or build from source:
cargo install ashley
```

## Usage

### Terminal Launcher (`ashley`)

Run `ashley` with no subcommand inside a terminal to launch the standalone TUI shell powered by
`ashley-core` and `ashley-platform`:

- Bilingual app launching, OS system settings, window switching (`w `), system dictionary (`d `),
  and removable disk ejection (`e `) on macOS (cross-platform engines expand as platform backends
  land)
- Inline dimensional and currency calculator (sharing `exchange_rates.json` with Ashley desktop)
- `f <query>` cross-platform file search, `f ~/` / `f /` path navigation with `Tab` completion, and
  `Ctrl+O` to edit the selected file in `$VISUAL` / `$EDITOR`
- Horizontal split detail pane, `Ctrl+K` context action menu, `↑`/`↓` query history recall, and
  `Ashley Settings` editing in `$VISUAL` / `$EDITOR` with live config reload
- Shared multi-process `frecency/` and `history/` journals (`ashley-store`) and `config.toml`

```sh
ashley
```

### Calculator (`ashley calc`)

Evaluate mathematical, SI/IEC unit, currency, and whitespace-sensitive expressions, or launch an
interactive REPL when called without arguments. Currency conversions share `exchange_rates.json`
with the Ashley desktop app and refresh from Frankfurter on demand when missing or stale (6h TTL):

```sh
ashley calc "5000 MiB / 50 Mbps"
ashley calc "100 usd in cny"
ashley calc --offline "100 usd in cny"
ashley calc --refresh-rates
ashley calc "sin 2pi"
ashley calc -d "sin 90"
ashley calc -n "100 km/h in m/s"
printf "2^3!\n100 km/h in m/s\n" | ashley calc
ashley calc
```

### Interactive Picker (`ashley pick`)

Interactively filter and pick one or more lines from `stdin` (similar to `fzf`, with polyphone-aware
Mandarin pinyin matching and shared `[fuzzy_pinyin]` settings from `config.toml`):

```sh
vim "$(fd | ashley pick --path)"
git branch | ashley pick | xargs git checkout
fd | ashley pick --multi
find . -print0 | ashley pick -0 -m
```

### Bilingual Fuzzy Filter (`ashley match`)

Filter and rank lines from `stdin` using Latin fuzzy matching and polyphone-aware Mandarin pinyin
syllable graphs. Reads `[fuzzy_pinyin]` read-only from Ashley's shared `config.toml` by default
(override with `--fuzzy`, `--no-fuzzy`, `--no-config`, or `--config <PATH>`):

```sh
printf "系统设置\n重启电脑\nSafari\n" | ashley match chongqi
fd | ashley match --path --fuzzy zongwen
find . -print0 | ashley match -0 --limit 10 wz
```

## License

Licensed under the GNU General Public License, version 3 or later. See [LICENSE](LICENSE) for the
full text.
