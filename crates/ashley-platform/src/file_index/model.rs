//! Compact parent-pointer flat arena representing an indexed directory tree.
//!
//! Maintains a permanent topological invariant: every non-root node has
//! `parent < self_idx`. Initial construction, incremental additions, and
//! compaction all preserve this invariant, allowing single-pass forward
//! ancestor propagation during multi-term directory queries with zero hash maps.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

use ashley_match::char_mask_for_text;

use crate::file_index::VolumeCursor;

/// Sentinel parent ID denoting an indexed root directory node.
pub const ROOT_PARENT: u32 = u32::MAX;

/// Bit flag: node represents a directory.
pub const FLAG_IS_DIR: u16 = 1 << 0;
/// Bit flag: node filename consists strictly of ASCII bytes.
pub const FLAG_IS_ASCII: u16 = 1 << 1;
/// Bit flag: node was deleted or replaced and awaits compaction.
pub const FLAG_TOMBSTONE: u16 = 1 << 2;
/// Bit flag: node is a top-level configured root directory.
pub const FLAG_IS_ROOT: u16 = 1 << 3;

/// Fixed 16-byte record for a single file or directory in [`FileIndex`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlatNode {
	/// Index of the parent directory node, or [`ROOT_PARENT`] for roots.
	pub parent: u32,
	/// Starting byte offset of this entry's UTF-8 name in [`FileIndex::names`].
	pub name_offset: u32,
	/// Byte length of this entry's UTF-8 name in [`FileIndex::names`].
	pub name_len: u16,
	/// Packed [`FLAG_IS_DIR`] / [`FLAG_IS_ASCII`] / [`FLAG_TOMBSTONE`] / [`FLAG_IS_ROOT`] bits.
	pub flags: u16,
	/// Precomputed 32-bit ASCII/pinyin character presence bitmask from `ashley-match`.
	pub char_mask: u32,
}

impl FlatNode {
	/// Returns `true` if this node represents a directory.
	#[inline]
	pub const fn is_dir(self) -> bool {
		(self.flags & FLAG_IS_DIR) != 0
	}

	/// Returns `true` if this node's name is pure ASCII.
	#[inline]
	pub const fn is_ascii(self) -> bool {
		(self.flags & FLAG_IS_ASCII) != 0
	}

	/// Returns `true` if this node has been tombstoned.
	#[inline]
	pub const fn is_tombstone(self) -> bool {
		(self.flags & FLAG_TOMBSTONE) != 0
	}

	/// Returns `true` if this node is a root directory anchor.
	#[inline]
	pub const fn is_root(self) -> bool {
		(self.flags & FLAG_IS_ROOT) != 0
	}
}

/// Outcome of reconciling a single directory's direct children against live disk entries.
#[derive(Debug, Default)]
pub struct ReconcileOutcome {
	/// Whether any node was added, removed, or replaced.
	pub changed: bool,
	/// Newly added child directories whose subtrees must be scanned and inserted.
	pub added_dirs: Vec<(u32, PathBuf)>,
}

/// Compact in-memory file index with lazy directory-children map for live mutations.
#[derive(Debug, Clone)]
pub struct FileIndex {
	/// Flat arena of nodes satisfying `parent == ROOT_PARENT || (parent as usize) < idx`.
	pub(crate) nodes: Vec<FlatNode>,
	/// Contiguous UTF-8 pool storing root paths (for root nodes) and entry filenames.
	pub(crate) names: Vec<u8>,
	/// Indices of root nodes in [`Self::nodes`].
	pub(crate) root_nodes: Vec<u32>,
	/// Monotonic revision incremented on every mutation (invalidates query narrow caches).
	pub(crate) revision: u64,
	/// Persisted snapshot generation counter.
	pub(crate) generation: u64,
	/// Number of tombstoned nodes currently present in [`Self::nodes`].
	pub(crate) tombstone_count: usize,
	/// Per-volume incremental cursors captured for this index state.
	pub(crate) volume_cursors: Vec<VolumeCursor>,
	/// Lazily populated `dir_node_id -> live child node IDs` map for incremental updates.
	dir_children: Option<HashMap<u32, Vec<u32>>>,
}

impl Default for FileIndex {
	fn default() -> Self {
		Self::new()
	}
}

impl FileIndex {
	/// Creates an empty [`FileIndex`].
	pub fn new() -> Self {
		Self {
			nodes: Vec::new(),
			names: Vec::new(),
			root_nodes: Vec::new(),
			revision: 1,
			generation: 0,
			tombstone_count: 0,
			volume_cursors: Vec::new(),
			dir_children: None,
		}
	}

	/// Creates an empty [`FileIndex`] with preallocated arena capacities.
	pub fn with_capacity(node_cap: usize, names_cap: usize) -> Self {
		Self {
			nodes: Vec::with_capacity(node_cap),
			names: Vec::with_capacity(names_cap),
			root_nodes: Vec::new(),
			revision: 1,
			generation: 0,
			tombstone_count: 0,
			volume_cursors: Vec::new(),
			dir_children: None,
		}
	}

	/// Constructs a [`FileIndex`] directly from validated deserialized buffers.
	pub(crate) fn from_raw_parts(
		nodes: Vec<FlatNode>,
		names: Vec<u8>,
		generation: u64,
		volume_cursors: Vec<VolumeCursor>,
	) -> Self {
		let mut root_nodes = Vec::new();
		let mut tombstone_count = 0usize;
		for (idx, node) in nodes.iter().enumerate() {
			if node.is_tombstone() {
				tombstone_count += 1;
			} else if node.is_root() {
				root_nodes.push(idx as u32);
			}
		}
		Self {
			nodes,
			names,
			root_nodes,
			revision: 1,
			generation,
			tombstone_count,
			volume_cursors,
			dir_children: None,
		}
	}

	/// Total arena length including tombstones.
	#[inline]
	pub fn node_count(&self) -> usize {
		self.nodes.len()
	}

	/// Number of live (non-tombstoned, non-root) indexed entries.
	#[inline]
	pub fn live_entry_count(&self) -> usize {
		self
			.nodes
			.len()
			.saturating_sub(self.tombstone_count)
			.saturating_sub(self.root_nodes.len())
	}

	/// Monotonic mutation revision counter.
	#[inline]
	pub fn revision(&self) -> u64 {
		self.revision
	}

	/// Snapshot generation counter.
	#[inline]
	pub fn generation(&self) -> u64 {
		self.generation
	}

	/// Updates snapshot generation counter.
	pub fn set_generation(&mut self, generation: u64) {
		self.generation = generation;
	}

	/// Per-volume incremental cursors.
	pub fn volume_cursors(&self) -> &[VolumeCursor] {
		&self.volume_cursors
	}

	/// Replaces per-volume incremental cursors.
	pub fn set_volume_cursors(&mut self, cursors: Vec<VolumeCursor>) {
		self.volume_cursors = cursors;
	}

	/// Root directory paths stored in this index.
	pub fn root_paths(&self) -> Vec<String> {
		self
			.root_nodes
			.iter()
			.map(|&id| self.name(id as usize).to_owned())
			.collect()
	}

	/// Returns the UTF-8 filename (or full root path for root nodes) of `idx`.
	#[inline]
	pub fn name(&self, idx: usize) -> &str {
		let node = self.nodes[idx];
		let start = node.name_offset as usize;
		let end = start + node.name_len as usize;
		// SAFETY: only valid UTF-8 slices are appended to `self.names`, and
		// deserialized buffers are validated with `str::from_utf8` + range checks.
		std::str::from_utf8(&self.names[start..end]).expect("validated UTF-8 name slice")
	}

	/// Appends a configured root directory anchor and returns its node ID.
	pub fn push_root(&mut self, root_path: &Path) -> Option<u32> {
		let root_str = root_path.to_str()?;
		let name_len = u16::try_from(root_str.len()).ok()?;
		let name_offset = u32::try_from(self.names.len()).ok()?;
		let node_id = u32::try_from(self.nodes.len()).ok()?;

		self.names.extend_from_slice(root_str.as_bytes());
		let mut flags = FLAG_IS_DIR | FLAG_IS_ROOT;
		if root_str.is_ascii() {
			flags |= FLAG_IS_ASCII;
		}
		self.nodes.push(FlatNode {
			parent: ROOT_PARENT,
			name_offset,
			name_len,
			flags,
			char_mask: 0,
		});
		self.root_nodes.push(node_id);
		if let Some(children) = self.dir_children.as_mut() {
			children.entry(node_id).or_default();
		}
		self.revision = self.revision.wrapping_add(1);
		Some(node_id)
	}

	/// Appends a child entry under `parent` and returns its node ID.
	///
	/// Preserves the topological invariant because `parent` already exists in `self.nodes`.
	pub fn push_child(&mut self, parent: u32, name: &str, is_dir: bool) -> Option<u32> {
		debug_assert!((parent as usize) < self.nodes.len());
		let name_len = u16::try_from(name.len()).ok()?;
		let name_offset = u32::try_from(self.names.len()).ok()?;
		let node_id = u32::try_from(self.nodes.len()).ok()?;

		let is_ascii = name.is_ascii();
		let char_mask = char_mask_for_text(name);
		self.names.extend_from_slice(name.as_bytes());

		let mut flags = 0u16;
		if is_dir {
			flags |= FLAG_IS_DIR;
		}
		if is_ascii {
			flags |= FLAG_IS_ASCII;
		}

		self.nodes.push(FlatNode {
			parent,
			name_offset,
			name_len,
			flags,
			char_mask,
		});

		if let Some(children) = self.dir_children.as_mut() {
			children.entry(parent).or_default().push(node_id);
			if is_dir {
				children.entry(node_id).or_default();
			}
		}
		self.revision = self.revision.wrapping_add(1);
		Some(node_id)
	}

	/// Reconstructs the full filesystem path of node `idx`.
	pub fn full_path(&self, idx: usize) -> PathBuf {
		let mut parts: Vec<&str> = Vec::new();
		let mut cur = idx as u32;
		while cur != ROOT_PARENT {
			let node = self.nodes[cur as usize];
			if node.is_root() {
				let mut path = PathBuf::from(self.name(cur as usize));
				for part in parts.into_iter().rev() {
					path.push(part);
				}
				return path;
			}
			parts.push(self.name(cur as usize));
			cur = node.parent;
		}
		PathBuf::new()
	}

	/// Reconstructs the relative parent directory path beneath the entry's root
	/// (or `None` for direct children of a root).
	pub fn rel_parent_dir(&self, idx: usize) -> Option<String> {
		let mut cur = self.nodes[idx].parent;
		if cur == ROOT_PARENT || self.nodes[cur as usize].is_root() {
			return None;
		}
		let mut parts: Vec<&str> = Vec::new();
		while cur != ROOT_PARENT {
			let node = self.nodes[cur as usize];
			if node.is_root() {
				break;
			}
			parts.push(self.name(cur as usize));
			cur = node.parent;
		}
		if parts.is_empty() {
			return None;
		}
		parts.reverse();
		Some(parts.join("/"))
	}

	/// Ensures the lazy `dir_children` lookup map is built for incremental updates.
	fn ensure_dir_children(&mut self) {
		if self.dir_children.is_some() {
			return;
		}
		let mut map: HashMap<u32, Vec<u32>> = HashMap::new();
		for (idx, node) in self.nodes.iter().enumerate() {
			if node.is_tombstone() {
				continue;
			}
			let id = idx as u32;
			if node.is_dir() {
				map.entry(id).or_default();
			}
			if node.parent != ROOT_PARENT {
				map.entry(node.parent).or_default().push(id);
			}
		}
		self.dir_children = Some(map);
	}

	/// Resolves an absolute filesystem path to its live node ID, if indexed.
	///
	/// Uses exact UTF-8 component equality so case-sensitive volumes (such as
	/// case-sensitive APFS mounts) and case-insensitive volumes are both handled
	/// accurately without colliding distinct entries.
	pub fn resolve_path(&mut self, path: &Path) -> Option<u32> {
		let best_root = self
			.root_nodes
			.iter()
			.copied()
			.filter(|&root_id| path.starts_with(Path::new(self.name(root_id as usize))))
			.max_by_key(|&root_id| self.name(root_id as usize).len())?;

		let root_path = PathBuf::from(self.name(best_root as usize));
		let rel = path.strip_prefix(&root_path).ok()?;
		let mut cur = best_root;

		let mut components: Vec<String> = Vec::new();
		for comp in rel.components() {
			match comp {
				Component::Normal(seg) => components.push(seg.to_str()?.to_owned()),
				Component::CurDir => {}
				_ => return None,
			}
		}
		if components.is_empty() {
			return Some(cur);
		}

		self.ensure_dir_children();
		for seg in &components {
			let children = self.dir_children.as_ref()?.get(&cur)?;
			let next = children.iter().copied().find(|&child_id| {
				let node = self.nodes[child_id as usize];
				!node.is_tombstone() && self.name(child_id as usize) == seg
			})?;
			cur = next;
		}
		Some(cur)
	}

	/// Tombstones `node_id` and all of its descendants recursively.
	pub fn remove_subtree(&mut self, node_id: u32) -> bool {
		let idx = node_id as usize;
		if idx >= self.nodes.len() || self.nodes[idx].is_tombstone() || self.nodes[idx].is_root() {
			return false;
		}

		self.ensure_dir_children();
		let parent = self.nodes[idx].parent;
		if let Some(siblings) = self.dir_children.as_mut().and_then(|m| m.get_mut(&parent)) {
			siblings.retain(|&id| id != node_id);
		}

		let mut stack = vec![node_id];
		while let Some(cur) = stack.pop() {
			let c_idx = cur as usize;
			if self.nodes[c_idx].is_tombstone() {
				continue;
			}
			self.nodes[c_idx].flags |= FLAG_TOMBSTONE;
			self.tombstone_count += 1;
			if let Some(children) = self.dir_children.as_mut().and_then(|m| m.remove(&cur)) {
				stack.extend(children);
			}
		}

		self.revision = self.revision.wrapping_add(1);
		true
	}

	/// Reconciles the direct children of `dir_node_id` against `live_entries`
	/// (`(exact_name, is_dir)`).
	///
	/// Removes missing or type-changed subtrees and inserts new entries. Any
	/// newly added directories are returned in [`ReconcileOutcome::added_dirs`]
	/// so the caller can scan and populate their subtrees.
	pub fn reconcile_directory(
		&mut self,
		dir_node_id: u32,
		dir_path: &Path,
		live_entries: &[(String, bool)],
	) -> ReconcileOutcome {
		let mut outcome = ReconcileOutcome::default();
		let idx = dir_node_id as usize;
		if idx >= self.nodes.len() || self.nodes[idx].is_tombstone() || !self.nodes[idx].is_dir() {
			return outcome;
		}

		self.ensure_dir_children();

		let live_map: HashMap<&str, bool> = live_entries
			.iter()
			.map(|(name, is_dir)| (name.as_str(), *is_dir))
			.collect();

		let existing_children: Vec<u32> = self
			.dir_children
			.as_ref()
			.and_then(|m| m.get(&dir_node_id))
			.cloned()
			.unwrap_or_default();

		let mut kept_names: HashMap<String, bool> = HashMap::with_capacity(existing_children.len());
		let mut to_remove: Vec<u32> = Vec::new();

		for child_id in existing_children {
			let node = self.nodes[child_id as usize];
			if node.is_tombstone() {
				continue;
			}
			let name = self.name(child_id as usize).to_owned();
			match live_map.get(name.as_str()) {
				Some(&live_is_dir) if live_is_dir == node.is_dir() => {
					kept_names.insert(name, live_is_dir);
				}
				_ => {
					to_remove.push(child_id);
				}
			}
		}

		for removed_id in to_remove {
			if self.remove_subtree(removed_id) {
				outcome.changed = true;
			}
		}

		for (name, is_dir) in live_entries {
			if kept_names.contains_key(name.as_str()) {
				continue;
			}
			if let Some(new_id) = self.push_child(dir_node_id, name, *is_dir) {
				outcome.changed = true;
				if *is_dir {
					outcome.added_dirs.push((new_id, dir_path.join(name)));
				}
			}
		}

		outcome
	}

	/// Returns `true` when dead nodes or wasted name bytes warrant compaction.
	pub fn needs_compaction(&self) -> bool {
		if self.tombstone_count == 0 {
			return false;
		}
		self.tombstone_count * 10 >= self.nodes.len().max(1) || self.tombstone_count >= 10_000
	}

	/// Compacts out tombstoned nodes and dead filename bytes while preserving the
	/// `parent < self_idx` topological invariant.
	pub fn compact(&mut self) {
		if self.tombstone_count == 0 {
			return;
		}

		let live_est = self.nodes.len().saturating_sub(self.tombstone_count);
		let mut new_nodes = Vec::with_capacity(live_est);
		let mut new_names = Vec::with_capacity(self.names.len());
		let mut new_roots = Vec::with_capacity(self.root_nodes.len());
		let mut remap = vec![ROOT_PARENT; self.nodes.len()];

		for old_idx in 0..self.nodes.len() {
			let node = self.nodes[old_idx];
			if node.is_tombstone() {
				continue;
			}
			let new_parent = if node.parent == ROOT_PARENT {
				ROOT_PARENT
			} else {
				let mapped = remap[node.parent as usize];
				if mapped == ROOT_PARENT {
					continue;
				}
				mapped
			};

			let start = node.name_offset as usize;
			let end = start + node.name_len as usize;
			let new_offset = new_names.len() as u32;
			new_names.extend_from_slice(&self.names[start..end]);

			let new_idx = new_nodes.len() as u32;
			remap[old_idx] = new_idx;
			if node.is_root() {
				new_roots.push(new_idx);
			}
			new_nodes.push(FlatNode {
				parent: new_parent,
				name_offset: new_offset,
				name_len: node.name_len,
				flags: node.flags,
				char_mask: node.char_mask,
			});
		}

		self.nodes = new_nodes;
		self.names = new_names;
		self.root_nodes = new_roots;
		self.tombstone_count = 0;
		self.dir_children = None;
		self.revision = self.revision.wrapping_add(1);
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn arena_preserves_paths_and_case_sensitive_reconciliation() {
		let mut idx = FileIndex::new();
		let root = idx.push_root(Path::new("/Users/test/Projects")).unwrap();
		let dir = idx.push_child(root, "ashley", true).unwrap();
		let f1 = idx.push_child(dir, "README.md", false).unwrap();
		let f2 = idx.push_child(dir, "readme.md", false).unwrap();

		assert_eq!(
			idx.full_path(f1 as usize),
			PathBuf::from("/Users/test/Projects/ashley/README.md")
		);
		assert_eq!(
			idx.full_path(f2 as usize),
			PathBuf::from("/Users/test/Projects/ashley/readme.md")
		);
		assert_eq!(idx.rel_parent_dir(f1 as usize).as_deref(), Some("ashley"));
		assert_eq!(idx.rel_parent_dir(dir as usize), None);

		// Exact case-sensitive lookup distinguishes README.md from readme.md.
		assert_eq!(
			idx.resolve_path(Path::new("/Users/test/Projects/ashley/README.md")),
			Some(f1)
		);
		assert_eq!(
			idx.resolve_path(Path::new("/Users/test/Projects/ashley/readme.md")),
			Some(f2)
		);

		// Reconcile drops lowercase readme.md, keeps README.md, adds src/ dir.
		let outcome = idx.reconcile_directory(
			dir,
			Path::new("/Users/test/Projects/ashley"),
			&[("README.md".into(), false), ("src".into(), true)],
		);
		assert!(outcome.changed);
		assert_eq!(outcome.added_dirs.len(), 1);
		assert_eq!(
			outcome.added_dirs[0].1,
			PathBuf::from("/Users/test/Projects/ashley/src")
		);
		assert_eq!(
			idx.resolve_path(Path::new("/Users/test/Projects/ashley/readme.md")),
			None
		);
		assert_eq!(
			idx.resolve_path(Path::new("/Users/test/Projects/ashley/README.md")),
			Some(f1)
		);

		// Compaction removes tombstones and preserves topological parent < child invariant.
		idx.compact();
		assert_eq!(idx.tombstone_count, 0);
		for (i, n) in idx.nodes.iter().enumerate() {
			assert!(n.parent == ROOT_PARENT || (n.parent as usize) < i);
		}
		assert!(
			idx
				.resolve_path(Path::new("/Users/test/Projects/ashley/README.md"))
				.is_some()
		);
		assert!(
			idx
				.resolve_path(Path::new("/Users/test/Projects/ashley/src"))
				.is_some()
		);
	}
}
