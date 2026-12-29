//! Persistent, compact in-memory file index shared across desktop and CLI/TUI.
//!
//! Stores directory trees in a flat parent-pointer arena (`FlatNode`) backed by
//! a contiguous UTF-8 filename pool, persisted as an atomically replaced binary
//! snapshot with a small JSON metadata header and per-volume incremental cursors.
//! Desktop and CLI/TUI processes coordinate via a non-blocking maintainer lease
//! (`file_index.maint.lock`) and short-lived snapshot write lock so either side
//! can build, catch up, and persist the index without clobbering concurrent work.

pub mod model;
pub mod query;
pub mod scan;
pub mod service;
pub mod snapshot;

#[cfg(target_os = "macos")]
pub mod watcher_macos;

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::files::{current_home_dir, expand_tilde_with};

/// Opaque macOS bundle directory suffixes that file indexing treats as leaf
/// boundaries rather than descending into internal bundle files.
pub(crate) const OPAQUE_BUNDLE_SUFFIXES: &[&str] = &[".app", ".framework", ".xcassets"];

/// Normalized configuration driving a persistent [`model::FileIndex`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileIndexConfig {
	/// Expanded root directories to index, deduplicated in configured order.
	pub roots: Vec<PathBuf>,
	/// Exact entry names excluded from indexing and traversal.
	pub excluded_names: Vec<String>,
	/// User home directory used for `~` display shortening.
	pub home_dir: Option<PathBuf>,
}

impl FileIndexConfig {
	/// Normalizes raw config `search_paths` and `excluded_paths` against the current home dir.
	pub fn from_raw(search_paths: &[String], excluded_paths: &[String]) -> Self {
		let home = current_home_dir();
		Self::from_raw_with_home(search_paths, excluded_paths, home)
	}

	/// Normalizes raw config paths using an explicit `home_dir` (deterministic for tests).
	pub fn from_raw_with_home(
		search_paths: &[String],
		excluded_paths: &[String],
		home_dir: Option<PathBuf>,
	) -> Self {
		let mut roots: Vec<PathBuf> = Vec::new();
		for raw in search_paths {
			let trimmed = raw.trim();
			if trimmed.is_empty() {
				continue;
			}
			let expanded = expand_tilde_with(trimmed, home_dir.as_deref());
			if !roots.contains(&expanded) {
				roots.push(expanded);
			}
		}

		let mut excluded_names: Vec<String> = excluded_paths
			.iter()
			.map(|s| s.trim().to_owned())
			.filter(|s| !s.is_empty())
			.collect();
		excluded_names.sort();
		excluded_names.dedup();

		Self {
			roots,
			excluded_names,
			home_dir,
		}
	}

	/// Stable fingerprint string used to invalidate snapshots when indexing config changes.
	pub fn fingerprint(&self) -> String {
		let mut root_strs: Vec<String> = self
			.roots
			.iter()
			.map(|p| p.to_string_lossy().into_owned())
			.collect();
		root_strs.sort();
		serde_json::json!({
			"v": 1,
			"skip_hidden": true,
			"roots": root_strs,
			"excluded": self.excluded_names,
		})
		.to_string()
	}

	/// Returns `true` when `name` should be skipped during scanning and live reconciliation.
	#[inline]
	pub fn is_excluded_name(&self, name: &str, is_dir: bool) -> bool {
		if name.starts_with('.') {
			return true;
		}
		if self.excluded_names.iter().any(|ex| ex == name) {
			return true;
		}
		if is_dir && is_opaque_bundle_name(name) {
			return true;
		}
		false
	}

	/// Returns `true` if `path` falls inside one of the configured roots and no
	/// intermediate component under the root is excluded or hidden.
	pub fn tracks_path(&self, path: &Path) -> bool {
		let Some(root) = self.enclosing_root(path) else {
			return false;
		};
		let Ok(rel) = path.strip_prefix(root) else {
			return false;
		};
		for comp in rel.components() {
			let Some(name) = comp.as_os_str().to_str() else {
				return false;
			};
			if self.is_excluded_name(name, true) {
				return false;
			}
		}
		true
	}

	/// Returns the longest configured root that is a prefix of `path`.
	pub fn enclosing_root(&self, path: &Path) -> Option<&Path> {
		self
			.roots
			.iter()
			.filter(|root| path.starts_with(root))
			.max_by_key(|root| root.as_os_str().len())
			.map(PathBuf::as_path)
	}
}

/// Returns `true` if a directory name matches an opaque macOS bundle suffix.
#[inline]
pub(crate) fn is_opaque_bundle_name(name: &str) -> bool {
	OPAQUE_BUNDLE_SUFFIXES
		.iter()
		.any(|suffix| name.ends_with(suffix))
}

/// Persisted platform-specific incremental synchronization cursor for one mounted volume.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeCursor {
	/// Mounted volume root path (for example `"/"` or `"/Users/alice/Projects"`).
	pub mount_point: String,
	/// Stable OS volume UUID string (from `FSEventsCopyUUIDForDevice` on macOS).
	pub volume_uuid: String,
	/// Last processed monotonic event ID on this volume.
	pub last_event_id: u64,
}

pub use model::{FileIndex, FlatNode};
pub use service::FileIndexService;
