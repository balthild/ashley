//! Compact binary snapshot persistence (`file_index.bin`) with JSON metadata header.
//!
//! Layout:
//! - `[0..4]`   Magic bytes `b"ASHF"`
//! - `[4..8]`   Format version (`u32` LE)
//! - `[8..12]`  JSON header length in bytes (`u32` LE)
//! - `[12..16]` Node count (`u32` LE)
//! - `[16..24]` Names byte-pool length (`u64` LE)
//! - `[24..32]` 64-bit FNV-1a checksum over `(header_json || nodes || names)` (`u64` LE)
//! - `header_json`: UTF-8 JSON [`SnapshotHeader`]
//! - `nodes`: `node_count * 16` little-endian [`FlatNode`] records
//! - `names`: `names_len` valid UTF-8 filename bytes
//!
//! Writes stage to a process-unique temporary file, `sync_all`, verify monotonicity
//! under a short write lock (`file_index.write.lock`), and atomically `rename`.
//! Readers load lock-free via `fs::read`.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::file_index::VolumeCursor;
use crate::file_index::model::{FileIndex, FlatNode, ROOT_PARENT};

const MAGIC: &[u8; 4] = b"ASHF";
const FORMAT_VERSION: u32 = 1;
const PREAMBLE_LEN: usize = 32;
const FLAT_NODE_BYTES: usize = 16;
const MAX_HEADER_BYTES: usize = 4 * 1024 * 1024;

/// Filename of the persisted file-index snapshot inside Ashley's data directory.
pub const SNAPSHOT_FILE_NAME: &str = "file_index.bin";
/// Short-lived lock serializing snapshot replacement and monotonic generation checks.
pub const WRITE_LOCK_FILE_NAME: &str = "file_index.write.lock";

static SNAPSHOT_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Metadata header stored at the front of `file_index.bin` as compact JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotHeader {
	/// Normalized configuration fingerprint; mismatch invalidates the snapshot.
	pub config_fingerprint: String,
	/// Strictly increasing generation counter preventing stale overwrites.
	pub generation: u64,
	/// Unix timestamp (seconds) when this snapshot was written.
	pub saved_at_unix_secs: u64,
	/// Root directory paths stored in this snapshot.
	pub roots: Vec<String>,
	/// Per-volume incremental cursors (e.g., macOS `FSEvents` event IDs).
	pub volume_cursors: Vec<VolumeCursor>,
}

/// Snapshot loaded from disk alongside its parsed metadata header.
#[derive(Debug)]
pub struct LoadedSnapshot {
	/// Parsed snapshot metadata header.
	pub header: SnapshotHeader,
	/// Reconstructed mutable in-memory index.
	pub index: FileIndex,
}

/// Computes a fast 64-bit FNV-1a checksum across sequential byte slices.
struct Fnv1a64(u64);

impl Fnv1a64 {
	fn new() -> Self {
		Self(0xcbf2_9ce4_8422_2325)
	}

	fn update(&mut self, bytes: &[u8]) {
		let mut h = self.0;
		for &b in bytes {
			h ^= u64::from(b);
			h = h.wrapping_mul(0x0000_0100_0000_01b3);
		}
		self.0 = h;
	}

	fn finish(self) -> u64 {
		self.0
	}
}

fn now_unix_secs() -> u64 {
	SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.map(|d| d.as_secs())
		.unwrap_or(0)
}

/// Peeks only the JSON header of `path` without reading the node/name payload.
pub fn peek_header(path: &Path) -> io::Result<Option<SnapshotHeader>> {
	let mut file = match File::open(path) {
		Ok(f) => f,
		Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
		Err(err) => return Err(err),
	};

	let mut preamble = [0u8; PREAMBLE_LEN];
	if file.read_exact(&mut preamble).is_err() {
		return Ok(None);
	}
	if &preamble[0..4] != MAGIC {
		return Ok(None);
	}
	let version = u32::from_le_bytes(preamble[4..8].try_into().unwrap());
	if version != FORMAT_VERSION {
		return Ok(None);
	}
	let header_len = u32::from_le_bytes(preamble[8..12].try_into().unwrap()) as usize;
	if header_len == 0 || header_len > MAX_HEADER_BYTES {
		return Ok(None);
	}

	let mut header_bytes = vec![0u8; header_len];
	if file.read_exact(&mut header_bytes).is_err() {
		return Ok(None);
	}
	Ok(serde_json::from_slice(&header_bytes).ok())
}

/// Loads and validates a complete snapshot lock-free from `path`.
///
/// Returns `Ok(None)` when the file is absent, corrupted, version-mismatched,
/// or fails structural/UTF-8 validation so callers can safely trigger a rebuild.
pub fn load_snapshot(
	path: &Path,
	expected_fingerprint: &str,
) -> io::Result<Option<LoadedSnapshot>> {
	let raw = match fs::read(path) {
		Ok(bytes) => bytes,
		Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
		Err(err) => return Err(err),
	};

	if raw.len() < PREAMBLE_LEN || &raw[0..4] != MAGIC {
		return Ok(None);
	}
	let version = u32::from_le_bytes(raw[4..8].try_into().unwrap());
	if version != FORMAT_VERSION {
		return Ok(None);
	}

	let header_len = u32::from_le_bytes(raw[8..12].try_into().unwrap()) as usize;
	let node_count = u32::from_le_bytes(raw[12..16].try_into().unwrap()) as usize;
	let names_len = u64::from_le_bytes(raw[16..24].try_into().unwrap()) as usize;
	let expected_checksum = u64::from_le_bytes(raw[24..32].try_into().unwrap());

	if header_len == 0 || header_len > MAX_HEADER_BYTES {
		return Ok(None);
	}
	let Some(nodes_bytes_len) = node_count.checked_mul(FLAT_NODE_BYTES) else {
		return Ok(None);
	};
	let Some(expected_total) = PREAMBLE_LEN
		.checked_add(header_len)
		.and_then(|v| v.checked_add(nodes_bytes_len))
		.and_then(|v| v.checked_add(names_len))
	else {
		return Ok(None);
	};
	if raw.len() != expected_total {
		return Ok(None);
	}

	let header_start = PREAMBLE_LEN;
	let nodes_start = header_start + header_len;
	let names_start = nodes_start + nodes_bytes_len;

	let header_bytes = &raw[header_start..nodes_start];
	let nodes_bytes = &raw[nodes_start..names_start];
	let names_bytes = &raw[names_start..];

	let mut hasher = Fnv1a64::new();
	hasher.update(header_bytes);
	hasher.update(nodes_bytes);
	hasher.update(names_bytes);
	if hasher.finish() != expected_checksum {
		return Ok(None);
	}

	let Ok(header) = serde_json::from_slice::<SnapshotHeader>(header_bytes) else {
		return Ok(None);
	};
	if header.config_fingerprint != expected_fingerprint {
		return Ok(None);
	}

	if std::str::from_utf8(names_bytes).is_err() {
		return Ok(None);
	}

	let mut nodes = Vec::with_capacity(node_count);
	let (node_chunks, _) = nodes_bytes.as_chunks::<FLAT_NODE_BYTES>();
	for (idx, chunk) in node_chunks.iter().enumerate() {
		let parent = u32::from_le_bytes(chunk[0..4].try_into().unwrap());
		let name_offset = u32::from_le_bytes(chunk[4..8].try_into().unwrap());
		let name_len = u16::from_le_bytes(chunk[8..10].try_into().unwrap());
		let flags = u16::from_le_bytes(chunk[10..12].try_into().unwrap());
		let char_mask = u32::from_le_bytes(chunk[12..16].try_into().unwrap());

		// Validate topological invariant and UTF-8 slice boundaries so runtime
		// reads never panic or observe invalid UTF-8 boundaries.
		if parent != ROOT_PARENT && (parent as usize) >= idx {
			return Ok(None);
		}
		let start = name_offset as usize;
		let Some(end) = start.checked_add(name_len as usize) else {
			return Ok(None);
		};
		if end > names_len {
			return Ok(None);
		}
		if !is_utf8_boundary(names_bytes, start) || !is_utf8_boundary(names_bytes, end) {
			return Ok(None);
		}

		nodes.push(FlatNode {
			parent,
			name_offset,
			name_len,
			flags,
			char_mask,
		});
	}

	let index = FileIndex::from_raw_parts(
		nodes,
		names_bytes.to_vec(),
		header.generation,
		header.volume_cursors.clone(),
	);

	Ok(Some(LoadedSnapshot { header, index }))
}

#[inline]
fn is_utf8_boundary(bytes: &[u8], pos: usize) -> bool {
	pos == bytes.len() || (bytes[pos] & 0b1100_0000) != 0b1000_0000
}

/// Atomically persists `index` to `data_dir/file_index.bin` using a short-lived
/// write lock (`file_index.write.lock`) to prevent older snapshots from clobbering
/// newer ones written by another process.
///
/// Compacts tombstones before writing so persisted snapshots stay tightly packed.
/// Returns the persisted generation number (or `Ok(None)` if a newer snapshot for
/// the same config already existed on disk).
pub fn save_snapshot(
	data_dir: &Path,
	config_fingerprint: &str,
	index: &mut FileIndex,
) -> io::Result<Option<u64>> {
	fs::create_dir_all(data_dir)?;
	if index.tombstone_count > 0 {
		index.compact();
	}

	let snapshot_path = data_dir.join(SNAPSHOT_FILE_NAME);
	let lock_path = data_dir.join(WRITE_LOCK_FILE_NAME);
	let lock_file = OpenOptions::new()
		.read(true)
		.write(true)
		.create(true)
		.truncate(false)
		.open(&lock_path)?;

	// Hold the short write lock only while checking disk generation and swapping.
	// To avoid holding the lock during full disk serialization, first compute the
	// next generation from a quick unlocked peek, stage and fsync the temp file,
	// then acquire the lock to verify no newer generation landed in the meantime.
	let disk_peek = peek_header(&snapshot_path).ok().flatten();
	let next_gen = match disk_peek.as_ref() {
		Some(existing) if existing.config_fingerprint == config_fingerprint => {
			existing.generation.max(index.generation()) + 1
		}
		_ => index.generation().max(1) + 1,
	};

	let header = SnapshotHeader {
		config_fingerprint: config_fingerprint.to_owned(),
		generation: next_gen,
		saved_at_unix_secs: now_unix_secs(),
		roots: index.root_paths(),
		volume_cursors: index.volume_cursors().to_vec(),
	};
	let header_bytes =
		serde_json::to_vec(&header).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;

	let (tmp_path, tmp_file) = create_unique_temp_file(data_dir, SNAPSHOT_FILE_NAME)?;
	let write_res = write_snapshot_stream(tmp_file, &header_bytes, index);
	if let Err(err) = write_res {
		let _ = fs::remove_file(&tmp_path);
		return Err(err);
	}

	lock_file.lock()?;
	let result = (|| -> io::Result<Option<u64>> {
		if let Ok(Some(existing)) = peek_header(&snapshot_path)
			&& existing.config_fingerprint == config_fingerprint
			&& existing.generation >= next_gen
		{
			let _ = fs::remove_file(&tmp_path);
			return Ok(None);
		}
		rename_atomic(&tmp_path, &snapshot_path)?;
		index.set_generation(next_gen);
		Ok(Some(next_gen))
	})();
	let _ = lock_file.unlock();

	if result.is_err() {
		let _ = fs::remove_file(&tmp_path);
	}
	result
}

fn write_snapshot_stream(file: File, header_bytes: &[u8], index: &FileIndex) -> io::Result<()> {
	let node_count = u32::try_from(index.nodes.len())
		.map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "too many index nodes"))?;
	let header_len = u32::try_from(header_bytes.len())
		.map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "snapshot header too large"))?;
	let names_len = index.names.len() as u64;

	// Compute checksum sequentially over header + serialized nodes + names without
	// allocating a second full copy of `nodes`.
	let mut hasher = Fnv1a64::new();
	hasher.update(header_bytes);
	for node in &index.nodes {
		hasher.update(&encode_node(*node));
	}
	hasher.update(&index.names);
	let checksum = hasher.finish();

	let mut w = BufWriter::with_capacity(256 * 1024, file);
	w.write_all(MAGIC)?;
	w.write_all(&FORMAT_VERSION.to_le_bytes())?;
	w.write_all(&header_len.to_le_bytes())?;
	w.write_all(&node_count.to_le_bytes())?;
	w.write_all(&names_len.to_le_bytes())?;
	w.write_all(&checksum.to_le_bytes())?;
	w.write_all(header_bytes)?;
	for node in &index.nodes {
		w.write_all(&encode_node(*node))?;
	}
	w.write_all(&index.names)?;
	let file = w.into_inner().map_err(io::IntoInnerError::into_error)?;
	file.sync_all()
}

#[inline]
fn encode_node(node: FlatNode) -> [u8; FLAT_NODE_BYTES] {
	let mut buf = [0u8; FLAT_NODE_BYTES];
	buf[0..4].copy_from_slice(&node.parent.to_le_bytes());
	buf[4..8].copy_from_slice(&node.name_offset.to_le_bytes());
	buf[8..10].copy_from_slice(&node.name_len.to_le_bytes());
	buf[10..12].copy_from_slice(&node.flags.to_le_bytes());
	buf[12..16].copy_from_slice(&node.char_mask.to_le_bytes());
	buf
}

fn create_unique_temp_file(dir: &Path, base_name: &str) -> io::Result<(PathBuf, File)> {
	let pid = std::process::id();
	loop {
		let seq = SNAPSHOT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
		let candidate = dir.join(format!(".{base_name}.{pid}.{seq}.tmp"));
		match OpenOptions::new()
			.write(true)
			.create_new(true)
			.open(&candidate)
		{
			Ok(file) => return Ok((candidate, file)),
			Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
			Err(err) => return Err(err),
		}
	}
}

fn rename_atomic(src: &Path, dst: &Path) -> io::Result<()> {
	#[cfg(not(windows))]
	{
		fs::rename(src, dst)
	}
	#[cfg(windows)]
	{
		const MAX_ATTEMPTS: u32 = 10;
		let mut delay = std::time::Duration::from_millis(1);
		let mut attempt = 1;
		loop {
			match fs::rename(src, dst) {
				Ok(()) => return Ok(()),
				Err(err) if err.kind() == io::ErrorKind::PermissionDenied && attempt < MAX_ATTEMPTS => {
					std::thread::sleep(delay);
					delay = (delay * 2).min(std::time::Duration::from_millis(50));
					attempt += 1;
				}
				Err(err) => return Err(err),
			}
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn temp_dir(label: &str) -> PathBuf {
		let seq = SNAPSHOT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
		let dir = std::env::temp_dir().join(format!(
			"ashley-file-index-snap-{label}-{}-{seq}",
			std::process::id()
		));
		fs::create_dir_all(&dir).unwrap();
		dir
	}

	#[test]
	fn roundtrip_and_corruption_rejection() {
		let dir = temp_dir("roundtrip");
		let fp = "cfg-v1";

		let mut idx = FileIndex::new();
		let root = idx.push_root(Path::new("/tmp/root")).unwrap();
		let sub = idx.push_child(root, "docs", true).unwrap();
		let _ = idx.push_child(sub, "设计文档.md", false).unwrap();
		idx.set_volume_cursors(vec![VolumeCursor {
			mount_point: "/".into(),
			volume_uuid: "UUID-1".into(),
			last_event_id: 42,
		}]);

		let generation = save_snapshot(&dir, fp, &mut idx).unwrap().unwrap();
		assert!(generation >= 2);

		let snap_path = dir.join(SNAPSHOT_FILE_NAME);
		let loaded = load_snapshot(&snap_path, fp)
			.unwrap()
			.expect("valid snapshot");
		assert_eq!(loaded.header.generation, generation);
		assert_eq!(loaded.index.live_entry_count(), 2);
		assert_eq!(loaded.index.volume_cursors().len(), 1);
		assert_eq!(loaded.index.volume_cursors()[0].last_event_id, 42);

		// Different config fingerprint invalidates snapshot cleanly.
		assert!(load_snapshot(&snap_path, "cfg-v2").unwrap().is_none());

		// Flipping a byte triggers checksum mismatch and returns Ok(None).
		let mut corrupted = fs::read(&snap_path).unwrap();
		let last = corrupted.len() - 1;
		corrupted[last] ^= 0xFF;
		fs::write(&snap_path, &corrupted).unwrap();
		assert!(load_snapshot(&snap_path, fp).unwrap().is_none());

		let _ = fs::remove_dir_all(&dir);
	}
}
