//! Parallel full-tree scanning and single-directory incremental reconciliation
//! backed by `ignore::WalkParallel` without `.gitignore` parsing.

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use ignore::WalkBuilder;

use crate::file_index::FileIndexConfig;
use crate::file_index::model::FileIndex;

/// Walks all configured roots in parallel and constructs a compact [`FileIndex`]
/// whose nodes strictly satisfy the `parent < child` topological invariant.
///
/// Returns `None` if `cancel` becomes `true` before scanning finishes.
pub fn full_scan(config: &FileIndexConfig, cancel: &AtomicBool) -> Option<FileIndex> {
	let threads = std::thread::available_parallelism()
		.map(|n| n.get().clamp(2, 6))
		.unwrap_or(4);

	let mut index = FileIndex::with_capacity(64 * 1024, 2 * 1024 * 1024);

	for root in &config.roots {
		if cancel.load(Ordering::Relaxed) {
			return None;
		}
		if !root.is_dir() {
			continue;
		}

		let dir_map = scan_root_to_dir_map(root, config, threads, cancel)?;
		let Some(root_id) = index.push_root(root) else {
			continue;
		};
		populate_bfs(&mut index, root_id, root, &dir_map, cancel)?;
	}

	Some(index)
}

/// Reads the immediate, non-excluded children of a single directory for incremental diffing.
pub fn scan_dir_immediate(
	dir: &Path,
	config: &FileIndexConfig,
) -> std::io::Result<Vec<(String, bool)>> {
	let mut entries = Vec::new();
	for item in fs::read_dir(dir)? {
		let Ok(entry) = item else {
			continue;
		};
		let file_name = entry.file_name();
		let Some(name) = file_name.to_str() else {
			continue;
		};
		let is_dir = entry.file_type().is_ok_and(|ft| ft.is_dir());
		if config.is_excluded_name(name, is_dir) {
			continue;
		}
		entries.push((name.to_owned(), is_dir));
	}
	Ok(entries)
}

/// Scans a newly appeared directory subtree and appends all descendants under `dir_node_id`.
pub fn populate_subtree(
	index: &mut FileIndex,
	dir_node_id: u32,
	dir_path: &Path,
	config: &FileIndexConfig,
	cancel: &AtomicBool,
) -> bool {
	if cancel.load(Ordering::Relaxed) || !dir_path.is_dir() {
		return false;
	}
	let Some(dir_map) = scan_root_to_dir_map(dir_path, config, 2, cancel) else {
		return false;
	};
	populate_bfs(index, dir_node_id, dir_path, &dir_map, cancel).is_some()
}

/// Reconciles `dir_path` (which must already exist in `index`, or whose nearest
/// existing ancestor will be reconciled) against live disk state.
///
/// Returns `true` if the index changed.
pub fn reconcile_path(
	index: &mut FileIndex,
	path: &Path,
	config: &FileIndexConfig,
	cancel: &AtomicBool,
) -> bool {
	if !config.tracks_path(path) {
		return false;
	}

	// If the path itself is an indexed directory, reconcile its direct children.
	// If it disappeared on disk (or is a file), reconcile its parent directory.
	let target_dir = if path.is_dir() {
		path
	} else {
		match path.parent() {
			Some(p) => p,
			None => return false,
		}
	};

	if !config.tracks_path(target_dir) {
		return false;
	}

	// Walk up until we find an ancestor currently present in `index`.
	let mut anchor_path = target_dir;
	let anchor_id = loop {
		if let Some(id) = index.resolve_path(anchor_path) {
			break id;
		}
		match anchor_path.parent() {
			Some(parent) if config.enclosing_root(parent).is_some() => {
				anchor_path = parent;
			}
			_ => return false,
		}
	};

	if !anchor_path.is_dir() {
		// The previously indexed directory was deleted or replaced by a file;
		// reconcile its parent instead.
		let Some(parent_path) = anchor_path.parent() else {
			return index.remove_subtree(anchor_id);
		};
		let Some(parent_id) = index.resolve_path(parent_path) else {
			return index.remove_subtree(anchor_id);
		};
		let Ok(live) = scan_dir_immediate(parent_path, config) else {
			return index.remove_subtree(anchor_id);
		};
		let outcome = index.reconcile_directory(parent_id, parent_path, &live);
		let mut changed = outcome.changed;
		for (new_dir_id, new_dir_path) in outcome.added_dirs {
			if populate_subtree(index, new_dir_id, &new_dir_path, config, cancel) {
				changed = true;
			}
		}
		return changed;
	}

	let Ok(live) = scan_dir_immediate(anchor_path, config) else {
		return false;
	};
	let outcome = index.reconcile_directory(anchor_id, anchor_path, &live);
	let mut changed = outcome.changed;
	for (new_dir_id, new_dir_path) in outcome.added_dirs {
		if populate_subtree(index, new_dir_id, &new_dir_path, config, cancel) {
			changed = true;
		}
	}
	changed
}

struct ThreadLocalFlusher<'a> {
	local: HashMap<PathBuf, Vec<(String, bool)>>,
	merged: &'a Mutex<HashMap<PathBuf, Vec<(String, bool)>>>,
}

impl Drop for ThreadLocalFlusher<'_> {
	fn drop(&mut self) {
		if self.local.is_empty() {
			return;
		}
		if let Ok(mut guard) = self.merged.lock() {
			for (dir, mut items) in self.local.drain() {
				guard.entry(dir).or_default().append(&mut items);
			}
		}
	}
}

fn scan_root_to_dir_map(
	root: &Path,
	config: &FileIndexConfig,
	threads: usize,
	cancel: &AtomicBool,
) -> Option<HashMap<PathBuf, Vec<(String, bool)>>> {
	let excluded_names = config.excluded_names.clone();
	let mut builder = WalkBuilder::new(root);
	builder
		.threads(threads)
		.hidden(true)
		.git_ignore(false)
		.git_global(false)
		.git_exclude(false)
		.ignore(false)
		.parents(false)
		.follow_links(false)
		.filter_entry(move |entry| {
			if entry.depth() == 0 {
				return true;
			}
			let Some(name) = entry.file_name().to_str() else {
				return false;
			};
			if name.starts_with('.') {
				return false;
			}
			if excluded_names.iter().any(|ex| ex == name) {
				return false;
			}
			let is_dir = entry.file_type().is_some_and(|ft| ft.is_dir());
			!(is_dir && crate::file_index::is_opaque_bundle_name(name))
		});

	let merged: Mutex<HashMap<PathBuf, Vec<(String, bool)>>> = Mutex::new(HashMap::new());
	let walker = builder.build_parallel();

	walker.run(|| {
		let mut flusher = ThreadLocalFlusher {
			local: HashMap::new(),
			merged: &merged,
		};
		Box::new(move |entry_res| {
			if cancel.load(Ordering::Relaxed) {
				return ignore::WalkState::Quit;
			}
			if let Ok(entry) = entry_res
				&& entry.depth() > 0
				&& let Some(parent) = entry.path().parent()
				&& let Some(name) = entry.file_name().to_str()
			{
				let is_dir = entry.file_type().is_some_and(|ft| ft.is_dir());
				flusher
					.local
					.entry(parent.to_path_buf())
					.or_default()
					.push((name.to_owned(), is_dir));
			}
			ignore::WalkState::Continue
		})
	});

	if cancel.load(Ordering::Relaxed) {
		return None;
	}
	Some(merged.into_inner().expect("scan dir map mutex poisoned"))
}

fn populate_bfs(
	index: &mut FileIndex,
	root_id: u32,
	root_path: &Path,
	dir_map: &HashMap<PathBuf, Vec<(String, bool)>>,
	cancel: &AtomicBool,
) -> Option<()> {
	let mut queue: VecDeque<(u32, PathBuf)> = VecDeque::new();
	queue.push_back((root_id, root_path.to_path_buf()));

	while let Some((dir_id, dir_path)) = queue.pop_front() {
		if cancel.load(Ordering::Relaxed) {
			return None;
		}
		let Some(children) = dir_map.get(&dir_path) else {
			continue;
		};
		for (name, is_dir) in children {
			let Some(child_id) = index.push_child(dir_id, name, *is_dir) else {
				continue;
			};
			if *is_dir {
				queue.push_back((child_id, dir_path.join(name)));
			}
		}
	}
	Some(())
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn full_scan_respects_exclusions_and_ignores_gitignore() {
		let nanos = std::time::SystemTime::now()
			.duration_since(std::time::UNIX_EPOCH)
			.unwrap()
			.as_nanos();
		let root = std::env::temp_dir().join(format!(
			"ashley-file-index-scan-{}-{nanos}",
			std::process::id()
		));
		fs::create_dir_all(root.join("src")).unwrap();
		fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
		fs::create_dir_all(root.join("MyApp.app/Contents")).unwrap();
		fs::create_dir_all(root.join(".hidden_dir")).unwrap();
		// Put a `.gitignore` that ignores `ignored_by_git.txt`; the index must still include it.
		fs::write(root.join(".gitignore"), "ignored_by_git.txt\n").unwrap();
		fs::write(root.join("ignored_by_git.txt"), "kept").unwrap();
		fs::write(root.join("src/main.rs"), "fn main() {}").unwrap();
		fs::write(root.join("node_modules/pkg/index.js"), "").unwrap();
		fs::write(root.join("MyApp.app/Contents/Info.plist"), "").unwrap();
		fs::write(root.join(".hidden_dir/secret.txt"), "").unwrap();

		let config = FileIndexConfig::from_raw_with_home(
			&[root.to_string_lossy().into_owned()],
			&["node_modules".into()],
			None,
		);
		let cancel = AtomicBool::new(false);
		let mut idx = full_scan(&config, &cancel).expect("scan completes");

		assert!(idx.resolve_path(&root.join("ignored_by_git.txt")).is_some());
		assert!(idx.resolve_path(&root.join("src/main.rs")).is_some());
		assert!(idx.resolve_path(&root.join("node_modules")).is_none());
		assert!(idx.resolve_path(&root.join("MyApp.app")).is_none());
		assert!(idx.resolve_path(&root.join(".hidden_dir")).is_none());

		// Add a new file and verify incremental reconcile picks it up.
		let new_file = root.join("src/added.rs");
		fs::write(&new_file, "").unwrap();
		assert!(reconcile_path(&mut idx, &new_file, &config, &cancel));
		assert!(idx.resolve_path(&new_file).is_some());

		// Remove the file and verify reconcile tombstones it.
		fs::remove_file(&new_file).unwrap();
		assert!(reconcile_path(&mut idx, &new_file, &config, &cancel));
		assert!(idx.resolve_path(&new_file).is_none());

		let _ = fs::remove_dir_all(&root);
	}
}
