//! Crash-safe atomic file helpers and a multi-process JSONL journal store.
//!
//! This crate provides platform-independent local persistence primitives with zero
//! C dependencies:
//!
//! - [`app_data_dir`]: resolves the OS-standard per-user application data directory.
//! - [`write_atomic`], [`read_json`], [`write_json`], and [`write_json_pretty`]:
//!   race-free file replacement using unique per-process temporary filenames.
//! - [`JournalStore`]: a multi-process, crash-tolerant append-only JSONL event log
//!   paired with generation-versioned JSON snapshots and automatic compaction.

#![forbid(unsafe_code)]

mod atomic;
mod error;
mod journal;

pub use atomic::{app_data_dir, read_json, write_atomic, write_json, write_json_pretty};
pub use error::StoreError;
pub use journal::{
	DEFAULT_COMPACT_AFTER_BYTES, DEFAULT_COMPACT_AFTER_EVENTS, JournalOptions, JournalStore,
};
