# ashley-store

Crash-safe atomic file utilities and a pure-Rust, multi-process JSONL event journal with
generation-based snapshot compaction, extracted from [Ashley](https://github.com/balthild/ashley).

- **Zero native/C dependencies**: relies only on `std::fs::File::lock`, `serde`, and `serde_json`.
- **Safe atomic writes**: uses process- and counter-unique temporary files in the target directory
  before renaming into place.
- **Multi-process journal (`JournalStore<S, E>`)**: coordinates concurrent readers and writers with
  cross-platform file locks, incremental byte-offset catch-up, truncated-tail recovery, and atomic
  generation-switched snapshot compaction.

> Note: This crate is versioned and released in lockstep with `ashley` and does not follow SemVer
> stability guarantees between releases.

## License

Licensed under the Mozilla Public License, version 2.0. See [LICENSE](LICENSE) for the full text.
