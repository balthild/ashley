# Working in This Repository

Conventions for agents working in this repository. `ashley` is a cross-platform application launcher
with a unified Rust state machine and thin native platform shells. Project knowledge (plan, settled
decisions, architecture, pitfalls) lives in [docs/internal/](docs/internal/). Read the relevant docs
before changing anything, and point to them instead of duplicating them here.

## 1. The User Decides

- **After measuring or investigating, show the user the data first and wait for confirmation before
  deciding.** Do not declare a conclusion immediately, record it as adopted/rejected in docs, or
  take irreversible actions without confirmation.
- Share interpretations and recommendations clearly labeled as suggestions. Final decisions belong
  to the user.
- Voice disagreements plainly instead of silently complying, then follow the user's final decision.
- **Respect settled decisions**: Do not re-propose rejected alternatives recorded in
  [docs/internal/](docs/internal/) without new evidence.

## 2. Evidence

- Only facts readable from code, real command output, and measured numbers count. **Label inferences
  as inferences.**
- **Before citing "this project's convention", grep this repository.** Do not assume conventions
  from other projects or ecosystems apply here.

## 3. Where Knowledge Lands

- Project knowledge (architecture, constraints, pitfalls, rejected approaches, roadmap) goes into
  [docs/internal/](docs/internal/). `README.md` stays short and user-facing.
- Keep machine- or developer-specific details (local paths, Xcode quirks, signing identities,
  credentials) in memory, never in git-tracked files. Record the general engineering lesson in docs
  with personal details stripped.
- **When new evidence overturns a record, update it in place.** Do not leave contradictory
  conclusions.
- **Structure over append**: place new content in the conceptually appropriate section rather than
  appending to the end of a file.
- **After changing architecture, design, or behavior, re-read affected docs before committing** and
  fix stale descriptions in the same commit.
- **Write only what is worth preserving**: constraints, design reasons, pitfalls, rejected
  approaches, and non-obvious facts. Skip cosmetic tweaks and routine bugs.

Current files in `docs/internal/`:

- [architecture.md](docs/internal/architecture.md): Core design constraints, state-machine and shell
  boundary, interaction model, and pure Rust subsystems.
- [macos.md](docs/internal/macos.md): macOS windowing, Liquid Glass, CJK IME, Accessibility
  switching, system dictionary, signing quirks, and deferred Keychain helper design.
- [decisions.md](docs/internal/decisions.md): Settled architectural decisions, rejected
  alternatives, and explicit non-goals.
- [todo.md](docs/internal/todo.md): Planned Windows support and deferred features.

## 4. Layout and Toolchain

| Path | Responsibility |
| - | - |
| `crates/ashley` | Cross-platform terminal launcher (TUI) and CLI (`calc`, `match`, `pick`). |
| `crates/ashley-calc` | Whitespace-sensitive Pratt expression evaluator, math functions, dimensional/currency algebra (`MPL-2.0`). |
| `crates/ashley-match` | Bilingual fuzzy matching, polyphone pinyin graphs, boundary scoring (`MPL-2.0`). |
| `crates/ashley-store` | Crash-safe atomic files and multi-process JSONL journal store with snapshot compaction (`MPL-2.0`). |
| `crates/ashley-dict` | Structured dictionary entry model and provider trait. |
| `crates/ashley-core` | Pure state machine: modes, index, frecency, view state, effects, settings schema. |
| `crates/ashley-platform` | OS integrations: discovery, window switching, system dictionary, icons, effects. |
| `crates/ashley-ffi` | UniFFI `0.32.2` `staticlib`: events in, view state and effects out. |
| `apps/macos` | SwiftPM executable package bundled into `Ashley.app` via `Scripts/bundle.sh`. |

- **One-way dependencies**: `calc`, `match`, `store`, and `dict` are leaves, `core` depends on
  `calc`, `match`, and `dict`, `platform` depends on `core`, `dict`, `match`, and `store`, `ashley`
  depends on `calc`, `match`, `store`, `dict`, `core`, and `platform`, and `ffi` depends on `core`
  and `platform`. Workspace `unused_dependencies` is allowed because layering edges are declared
  ahead of code. Do not remove them.
- **Nightly Rust**: Selected by `rust-toolchain.toml`. Enable unstable features per crate with
  `#![feature(..)]` where genuinely helpful. Do not add `.cargo/config.toml` for this.
- **Dev environment**: `flake.nix` (loaded by `direnv`) provides `dprint`, `rustup`, `cargo-deny`,
  `cargo-release`, and `jq`. SwiftPM and `codesign` come from Xcode.

## 5. Build, Signing, and Verification

- **Use `make`**: Run `make help` for targets. Key overrides: `MACOS_CONFIG` (`Debug`),
  `MACOS_ARCHS` (`arm64`), `MACOS_SIGN_IDENTITY` (`-` ad-hoc, `auto`, or `<name|hash>`),
  `MACOS_SIGNING_SOURCE` (`op` or `env`), `MACOS_OP_ITEM_REF` (`Ashley-Signing`),
  `MACOS_SIGN_OPTIONS` (empty), `SEMVER` (`Cargo.toml`), `BUILD_NUMBER` (git commit count), `MKDMG`
  (PATH `mkdmg` or Nix flake fallback), `CARGO` (`cargo`).
- **macOS packaging**: `apps/macos/Package.swift` is the single source of truth (no `.xcodeproj`, no
  XcodeGen, no `xtool`). `make macos-rust` builds `apps/macos/build/lib/libashley_ffi.a`. `make
  macos-build` runs `Scripts/build-swift.sh` to compile the bare unsigned SwiftPM executable. `make
  macos-app` runs `Scripts/bundle.sh` to assemble unsigned `apps/macos/build/Ashley.app`
  (`Info.plist` stamps `Cargo.toml`'s version and git commit count and sets `LSUIElement = true` and
  `CFBundleIconFile = AppIcon`; `Scripts/make-icns.swift` compiles `assets/icon.png` into
  `Contents/Resources/AppIcon.icns` and `Scripts/make-status-icon.swift` compiles
  `assets/symbol.svg` into `Contents/Resources/StatusBarIcon.pdf`). `make macos-sign` runs
  `Scripts/sign-app.sh` and verifies the bundle. `make macos-package` runs `Scripts/package-dmg.sh`
  (with `Scripts/dmg-background.swift` and `mkdmg`) to build
  `apps/macos/build/dist/Ashley-v<version>.dmg`. Bare `swift build` does not rebuild Rust.
- **Releases**: Run `cargo release <level|version> --execute` locally to bump `Cargo.toml` (shared
  workspace version and exact `=X` workspace dependencies for `ashley-calc`, `ashley-match`,
  `ashley-store`, `ashley-dict`, `ashley-core`, and `ashley-platform`), create a single release
  commit and `v<version>` tag, and push. `.github/workflows/release.yml` builds and signs the
  `arm64` macOS DMG on `macos-26` (using `SIGNING_P12_BASE64` / `SIGNING_P12_PASSWORD`) in parallel
  with 6-target `ashley` CLI binaries (`ashley-<target>[.exe]` for zero-config `cargo-binstall`),
  creates the GitHub Release with `SHA256SUMS.txt`, and then in parallel publishes the 7 public
  crates (`ashley-calc`, `ashley-match`, `ashley-store`, `ashley-dict`, `ashley-core`,
  `ashley-platform`, `ashley`) to crates.io in lockstep via `cargo publish --workspace --locked`
  using OIDC Trusted Publishing (`rust-lang/crates-io-auth-action@v1`, no GitHub Environment) and
  dispatches `balthild/homebrew-tap`'s `update-cask.yml` via `HOMEBREW_TAP_GITHUB_PAT` for stable
  releases.
- **LaunchServices**: `make macos-run` launches via `open -n`. Running the binary directly bypasses
  LaunchServices and can suppress macOS TCC prompts.
- **TCC and signing**: Window switching requires macOS Accessibility permission, and native window
  titles (`kCGWindowName`) optionally use Screen Recording permission. Ad-hoc signing changes the
  `cdhash` on every build and resets TCC grants. Run `apps/macos/Scripts/create-signing-cert.sh`
  once and sign with `MACOS_SIGN_IDENTITY=auto` for a stable Designated Requirement. Run `make
  macos-reset-permissions` to clear Accessibility, Screen Recording, and Full Disk Access grants
  deliberately.
- **Static library frameworks**: `ashley-ffi` is a `staticlib` and runs no linker. When
  `ashley-platform` calls Apple frameworks (`CoreServices`, `ApplicationServices`), ensure
  `Package.swift` links them if autolinking does not pick up `#[link]` attributes.
- **Verification**: `cargo clippy --all-targets`, `cargo fmt --all --check`, `cargo test
  --workspace`, `dprint check`, and `make macos-build` must all pass cleanly. Run `make macos-app`
  or `make macos-sign` (with `MACOS_SIGN_IDENTITY=-` in non-interactive environments) only when
  changing packaging, signing scripts, `Info.plist`, entitlements, or nested bundle binaries,
  because overwriting `apps/macos/build/Ashley.app` in place with an ad-hoc bundle while a signed
  instance is running poisons prompting TCC entries (see
  [docs/internal/macos.md](docs/internal/macos.md)).

## 6. Formatting and Commits

- **Keep commits atomic**: Do not mix multiple unrelated changes in a single commit. Commit size is
  not an absolute criterion: if a large change is highly cohesive, do not artificially split it.
- **Run `make format` before committing**: `dprint` formats TOML, JSON, Markdown, shell scripts, and
  Swift (`swift format`), and `cargo fmt --all` formats Rust. Include formatter diffs in the same
  commit when they relate closely to the edited area, and put unrelated formatting diffs in a
  separate commit.
- **Ask before mixing with uncommitted changes**: When asked to modify something while unrelated
  prior changes remain uncommitted in the working tree, use `ask_question` to ask the user whether
  to commit them first instead of deciding on your own. The user often simply forgot to commit, but
  sometimes intends the changes as a single unit.
