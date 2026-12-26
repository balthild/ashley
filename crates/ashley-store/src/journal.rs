use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::atomic::{read_json, write_atomic_inner};
use crate::error::StoreError;

/// Default number of appended journal events before automatic snapshot compaction triggers.
pub const DEFAULT_COMPACT_AFTER_EVENTS: usize = 256;

/// Default journal file size in bytes before automatic snapshot compaction triggers (64 KiB).
pub const DEFAULT_COMPACT_AFTER_BYTES: u64 = 64 * 1024;

const MANIFEST_VERSION: u32 = 1;
const LOCK_FILE_NAME: &str = "lock";
const MANIFEST_FILE_NAME: &str = "manifest.json";

/// Tuning options for [`JournalStore`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JournalOptions {
	/// Trigger compaction once the active generation's journal reaches this many events.
	pub compact_after_events: usize,
	/// Trigger compaction once the active generation's journal reaches this many bytes.
	pub compact_after_bytes: u64,
	/// Call `sync_data`/`sync_all` on journal appends and snapshot writes.
	///
	/// Defaults to `false` (flush only) for sub-millisecond interactive latency while
	/// remaining safe against process crashes. Enable when power-loss durability is required.
	pub sync_writes: bool,
}

impl Default for JournalOptions {
	fn default() -> Self {
		Self {
			compact_after_events: DEFAULT_COMPACT_AFTER_EVENTS,
			compact_after_bytes: DEFAULT_COMPACT_AFTER_BYTES,
			sync_writes: false,
		}
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Manifest {
	version: u32,
	generation: u64,
}

/// Multi-process, crash-tolerant event-sourced store backed by JSON snapshots and a JSONL log.
///
/// Each store owns a directory containing:
/// - `lock`: sidecar file locked via `std::fs::File::lock` / `lock_shared` to serialize writers
///   and coordinate compaction across processes.
/// - `manifest.json`: small atomically replaced pointer recording the active `generation`.
/// - `snapshot.<generation>.json`: baseline serialized state `S` for `generation` (generation `0`
///   implicitly starts from `S::default()` when no snapshot file is present).
/// - `events.<generation>.jsonl`: append-only newline-delimited JSON events `E` applied on top of
///   the active snapshot.
///
/// Long-lived processes can call [`JournalStore::sync`] to incrementally replay only newly
/// appended bytes from other processes without re-reading the full snapshot unless a compaction
/// advanced the generation.
pub struct JournalStore<S, E> {
	dir: PathBuf,
	lock_file: File,
	options: JournalOptions,
	apply: fn(&mut S, E),
	generation: u64,
	offset: u64,
	event_count: usize,
	state: S,
}

impl<S, E> JournalStore<S, E>
where
	S: Default + Serialize + DeserializeOwned,
	E: Serialize + DeserializeOwned,
{
	/// Opens or initializes a journal store inside `dir`.
	///
	/// Loads the active generation's snapshot (if any) and replays all complete JSONL event lines
	/// using `apply`. An incomplete or corrupted trailing line left by a crashed writer is ignored.
	pub fn open(
		dir: impl Into<PathBuf>,
		apply: fn(&mut S, E),
		options: JournalOptions,
	) -> Result<Self, StoreError> {
		let dir = dir.into();
		fs::create_dir_all(&dir).map_err(|e| StoreError::io(dir.clone(), e))?;
		let lock_path = dir.join(LOCK_FILE_NAME);
		let lock_file = OpenOptions::new()
			.read(true)
			.write(true)
			.create(true)
			.truncate(false)
			.open(&lock_path)
			.map_err(|e| StoreError::io(lock_path, e))?;

		let mut store = Self {
			dir,
			lock_file,
			options,
			apply,
			generation: 0,
			offset: 0,
			event_count: 0,
			state: S::default(),
		};

		store.lock_shared()?;
		let load_result = store.reload_from_disk_locked();
		let unlock_result = store.unlock();
		load_result?;
		unlock_result?;

		Ok(store)
	}

	/// Returns the store directory path.
	pub fn dir(&self) -> &Path {
		&self.dir
	}

	/// Returns a reference to the current in-memory projected state.
	pub fn state(&self) -> &S {
		&self.state
	}

	/// Returns the active snapshot generation number.
	pub fn generation(&self) -> u64 {
		self.generation
	}

	/// Returns the number of replayed events in the active generation's journal.
	pub fn event_count(&self) -> usize {
		self.event_count
	}

	/// Atomically seeds an uninitialized store with `initial_state`, returning `true` if seeded.
	///
	/// If another process has already written a manifest or events before this call acquires the
	/// lock, this reloads the existing store instead of overwriting it and returns `false`.
	/// Intended for race-free one-time migration from legacy single-file storage.
	pub fn seed_if_empty(&mut self, initial_state: S) -> Result<bool, StoreError> {
		self.lock_exclusive()?;
		let result = (|| -> Result<bool, StoreError> {
			if self.manifest_path().exists() || self.events_path(0).exists() {
				self.sync_locked()?;
				return Ok(false);
			}

			let next_gen = 1;
			self.write_snapshot_and_manifest(next_gen, &initial_state)?;
			self.generation = next_gen;
			self.offset = 0;
			self.event_count = 0;
			self.state = initial_state;
			Ok(true)
		})();
		let unlock_result = self.unlock();
		let seeded = result?;
		unlock_result?;
		Ok(seeded)
	}

	/// Catches the in-memory state up with any writes or compactions performed by other processes.
	///
	/// Returns `Ok(true)` if the in-memory state was updated.
	pub fn sync(&mut self) -> Result<bool, StoreError> {
		self.lock_shared()?;
		let result = self.sync_locked();
		let unlock_result = self.unlock();
		let changed = result?;
		unlock_result?;
		Ok(changed)
	}

	/// Appends a single event to the journal and applies it to the in-memory state.
	///
	/// Automatically syncs any concurrent writes from other processes before appending so no
	/// updates are lost, and compacts the journal when configured thresholds are reached.
	pub fn append(&mut self, event: E) -> Result<(), StoreError> {
		self.append_batch(std::iter::once(event))
	}

	/// Appends a batch of events under a single exclusive lock acquisition.
	pub fn append_batch<I>(&mut self, events: I) -> Result<(), StoreError>
	where
		I: IntoIterator<Item = E>,
	{
		let events: Vec<E> = events.into_iter().collect();
		if events.is_empty() {
			return Ok(());
		}

		let mut serialized = Vec::new();
		for event in &events {
			serde_json::to_writer(&mut serialized, event)
				.map_err(|err| StoreError::format(err.to_string()))?;
			serialized.push(b'\n');
		}

		self.lock_exclusive()?;
		let result = (|| -> Result<(), StoreError> {
			self.sync_locked()?;

			if !self.manifest_path().exists() {
				let manifest = Manifest {
					version: MANIFEST_VERSION,
					generation: self.generation,
				};
				self.write_manifest(&manifest)?;
			}

			let events_path = self.events_path(self.generation);
			let mut file = OpenOptions::new()
				.read(true)
				.write(true)
				.create(true)
				.truncate(false)
				.open(&events_path)
				.map_err(|e| StoreError::io(events_path.clone(), e))?;

			let current_len = file
				.metadata()
				.map_err(|e| StoreError::io(events_path.clone(), e))?
				.len();
			if current_len > self.offset {
				// Trim any incomplete or malformed trailing crash fragment left past the last valid event.
				file
					.set_len(self.offset)
					.map_err(|e| StoreError::io(events_path.clone(), e))?;
			}
			file
				.seek(SeekFrom::Start(self.offset))
				.map_err(|e| StoreError::io(events_path.clone(), e))?;
			file
				.write_all(&serialized)
				.map_err(|e| StoreError::io(events_path.clone(), e))?;
			file
				.flush()
				.map_err(|e| StoreError::io(events_path.clone(), e))?;
			if self.options.sync_writes {
				file
					.sync_data()
					.map_err(|e| StoreError::io(events_path.clone(), e))?;
			}
			// Close the active generation's handle before compaction removes superseded files.
			drop(file);

			for event in events {
				(self.apply)(&mut self.state, event);
				self.event_count += 1;
			}
			self.offset += serialized.len() as u64;

			if self.should_compact() {
				self.compact_locked()?;
			}

			Ok(())
		})();
		let unlock_result = self.unlock();
		result?;
		unlock_result?;
		Ok(())
	}

	/// Forces snapshot compaction into a new generation and cleans up obsolete files.
	pub fn compact(&mut self) -> Result<(), StoreError> {
		self.lock_exclusive()?;
		let result = (|| -> Result<(), StoreError> {
			self.sync_locked()?;
			self.compact_locked()
		})();
		let unlock_result = self.unlock();
		result?;
		unlock_result?;
		Ok(())
	}

	fn should_compact(&self) -> bool {
		(self.options.compact_after_events > 0 && self.event_count >= self.options.compact_after_events)
			|| (self.options.compact_after_bytes > 0 && self.offset >= self.options.compact_after_bytes)
	}

	fn compact_locked(&mut self) -> Result<(), StoreError> {
		let next_gen = self.generation.saturating_add(1);
		self.write_snapshot_and_manifest(next_gen, &self.state)?;
		let prev_gen = self.generation;
		self.generation = next_gen;
		self.offset = 0;
		self.event_count = 0;
		self.cleanup_older_generations(prev_gen);
		Ok(())
	}

	fn sync_locked(&mut self) -> Result<bool, StoreError> {
		let disk_gen = self.read_manifest_generation()?;
		if disk_gen != self.generation {
			self.reload_generation_locked(disk_gen)?;
			return Ok(true);
		}
		self.replay_tail_locked()
	}

	fn reload_from_disk_locked(&mut self) -> Result<(), StoreError> {
		let disk_gen = self.read_manifest_generation()?;
		self.reload_generation_locked(disk_gen)
	}

	fn reload_generation_locked(&mut self, generation: u64) -> Result<(), StoreError> {
		let snapshot_path = self.snapshot_path(generation);
		let state = match read_json::<S>(&snapshot_path)? {
			Some(loaded) => loaded,
			None if generation == 0 => S::default(),
			None => {
				return Err(StoreError::format(format!(
					"missing snapshot for generation {generation} at {}",
					snapshot_path.display()
				)));
			}
		};

		self.generation = generation;
		self.offset = 0;
		self.event_count = 0;
		self.state = state;
		let _ = self.replay_tail_locked()?;
		Ok(())
	}

	fn replay_tail_locked(&mut self) -> Result<bool, StoreError> {
		let events_path = self.events_path(self.generation);
		let file = match File::open(&events_path) {
			Ok(file) => file,
			Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
			Err(err) => return Err(StoreError::io(events_path, err)),
		};

		let file_len = file
			.metadata()
			.map_err(|e| StoreError::io(events_path.clone(), e))?
			.len();
		if file_len < self.offset {
			// File was truncated externally without advancing generation; reload cleanly.
			drop(file);
			self.reload_generation_locked(self.generation)?;
			return Ok(true);
		}
		if file_len == self.offset {
			return Ok(false);
		}

		let mut reader = BufReader::new(file);
		reader
			.seek(SeekFrom::Start(self.offset))
			.map_err(|e| StoreError::io(events_path.clone(), e))?;

		let mut line = Vec::new();
		let mut cursor = self.offset;
		let mut applied_any = false;

		loop {
			line.clear();
			let read = reader
				.read_until(b'\n', &mut line)
				.map_err(|e| StoreError::io(events_path.clone(), e))?;
			if read == 0 {
				break;
			}
			// Ignore an unterminated trailing fragment written by a crashed process.
			if line.last() != Some(&b'\n') {
				break;
			}

			let next_cursor = cursor + read as u64;
			let trimmed = trim_ascii_whitespace(&line);
			if trimmed.is_empty() {
				cursor = next_cursor;
				continue;
			}

			match serde_json::from_slice::<E>(trimmed) {
				Ok(event) => {
					(self.apply)(&mut self.state, event);
					self.event_count += 1;
					cursor = next_cursor;
					applied_any = true;
				}
				Err(_) if next_cursor == file_len => {
					// Tolerate a corrupted final line from a partial crash write.
					break;
				}
				Err(err) => {
					return Err(StoreError::format(format!(
						"invalid journal event at byte {cursor} in {}: {err}",
						events_path.display()
					)));
				}
			}
		}

		self.offset = cursor;
		Ok(applied_any)
	}

	fn read_manifest_generation(&self) -> Result<u64, StoreError> {
		match read_json::<Manifest>(&self.manifest_path())? {
			Some(manifest) if manifest.version == MANIFEST_VERSION => Ok(manifest.generation),
			Some(manifest) => Err(StoreError::format(format!(
				"unsupported journal manifest version {}",
				manifest.version
			))),
			None => Ok(0),
		}
	}

	fn write_snapshot_and_manifest(&self, generation: u64, state: &S) -> Result<(), StoreError> {
		let snapshot_bytes =
			serde_json::to_vec(state).map_err(|err| StoreError::format(err.to_string()))?;
		write_atomic_inner(
			&self.snapshot_path(generation),
			&snapshot_bytes,
			self.options.sync_writes,
		)?;

		let manifest = Manifest {
			version: MANIFEST_VERSION,
			generation,
		};
		self.write_manifest(&manifest)
	}

	fn write_manifest(&self, manifest: &Manifest) -> Result<(), StoreError> {
		let bytes = serde_json::to_vec(manifest).map_err(|err| StoreError::format(err.to_string()))?;
		write_atomic_inner(&self.manifest_path(), &bytes, self.options.sync_writes)
	}

	fn cleanup_older_generations(&self, max_old_gen: u64) {
		let Ok(entries) = fs::read_dir(&self.dir) else {
			return;
		};
		for entry in entries.flatten() {
			let name = entry.file_name();
			let Some(name) = name.to_str() else {
				continue;
			};
			let old_gen = parse_generation_file(name, "snapshot.", ".json")
				.or_else(|| parse_generation_file(name, "events.", ".jsonl"));
			if let Some(generation) = old_gen
				&& generation <= max_old_gen
			{
				let _ = fs::remove_file(entry.path());
			}
		}
	}

	fn manifest_path(&self) -> PathBuf {
		self.dir.join(MANIFEST_FILE_NAME)
	}

	fn snapshot_path(&self, generation: u64) -> PathBuf {
		self.dir.join(format!("snapshot.{generation}.json"))
	}

	fn events_path(&self, generation: u64) -> PathBuf {
		self.dir.join(format!("events.{generation}.jsonl"))
	}

	fn lock_exclusive(&self) -> Result<(), StoreError> {
		self
			.lock_file
			.lock()
			.map_err(|e| StoreError::io(self.dir.join(LOCK_FILE_NAME), e))
	}

	fn lock_shared(&self) -> Result<(), StoreError> {
		self
			.lock_file
			.lock_shared()
			.map_err(|e| StoreError::io(self.dir.join(LOCK_FILE_NAME), e))
	}

	fn unlock(&self) -> Result<(), StoreError> {
		self
			.lock_file
			.unlock()
			.map_err(|e| StoreError::io(self.dir.join(LOCK_FILE_NAME), e))
	}
}

fn parse_generation_file(name: &str, prefix: &str, suffix: &str) -> Option<u64> {
	let mid = name.strip_prefix(prefix)?.strip_suffix(suffix)?;
	mid.parse::<u64>().ok()
}

fn trim_ascii_whitespace(mut bytes: &[u8]) -> &[u8] {
	while let Some((&first, rest)) = bytes.split_first() {
		if first.is_ascii_whitespace() {
			bytes = rest;
		} else {
			break;
		}
	}
	while let Some((&last, rest)) = bytes.split_last() {
		if last.is_ascii_whitespace() {
			bytes = rest;
		} else {
			break;
		}
	}
	bytes
}

#[cfg(test)]
mod tests {
	use std::collections::BTreeMap;
	use std::sync::atomic::{AtomicU64, Ordering};
	use std::thread;
	use std::time::{SystemTime, UNIX_EPOCH};

	use super::*;

	static DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

	#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
	struct CounterState {
		counts: BTreeMap<String, u64>,
	}

	#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
	enum CounterEvent {
		Inc { key: String, by: u64 },
	}

	fn apply_counter(state: &mut CounterState, event: CounterEvent) {
		match event {
			CounterEvent::Inc { key, by } => {
				*state.counts.entry(key).or_insert(0) += by;
			}
		}
	}

	fn unique_dir(name: &str) -> PathBuf {
		let nanos = SystemTime::now()
			.duration_since(UNIX_EPOCH)
			.unwrap()
			.as_nanos();
		let seq = DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
		let dir = std::env::temp_dir().join(format!(
			"ashley-store-journal-{name}-{}-{nanos}-{seq}",
			std::process::id()
		));
		fs::create_dir_all(&dir).unwrap();
		dir
	}

	#[test]
	fn appends_replays_compacts_and_cleans_up_old_generations() {
		let dir = unique_dir("compact");
		let options = JournalOptions {
			compact_after_events: 3,
			compact_after_bytes: 0,
			sync_writes: false,
		};

		let mut store = JournalStore::open(&dir, apply_counter, options).unwrap();
		assert_eq!(store.generation(), 0);
		assert!(store.state().counts.is_empty());

		store
			.append(CounterEvent::Inc {
				key: "safari".into(),
				by: 1,
			})
			.unwrap();
		store
			.append(CounterEvent::Inc {
				key: "zed".into(),
				by: 2,
			})
			.unwrap();
		assert_eq!(store.generation(), 0);
		assert_eq!(store.event_count(), 2);

		// Third event crosses compact_after_events and advances to generation 1.
		store
			.append(CounterEvent::Inc {
				key: "safari".into(),
				by: 4,
			})
			.unwrap();
		assert_eq!(store.generation(), 1);
		assert_eq!(store.event_count(), 0);
		assert!(!dir.join("events.0.jsonl").exists());
		assert!(dir.join("snapshot.1.json").exists());

		// Fresh handle sees the compacted state.
		let reopened = JournalStore::open(&dir, apply_counter, options).unwrap();
		assert_eq!(reopened.generation(), 1);
		assert_eq!(reopened.state().counts.get("safari"), Some(&5));
		assert_eq!(reopened.state().counts.get("zed"), Some(&2));

		let _ = fs::remove_dir_all(&dir);
	}

	#[test]
	fn incremental_sync_and_generation_switch_preserve_all_updates() {
		let dir = unique_dir("sync");
		let options = JournalOptions {
			compact_after_events: 100,
			compact_after_bytes: 0,
			sync_writes: false,
		};

		let mut desktop = JournalStore::open(&dir, apply_counter, options).unwrap();
		let mut cli = JournalStore::open(&dir, apply_counter, options).unwrap();

		desktop
			.append(CounterEvent::Inc {
				key: "a".into(),
				by: 1,
			})
			.unwrap();
		cli
			.append(CounterEvent::Inc {
				key: "b".into(),
				by: 2,
			})
			.unwrap();

		// Desktop catches up incrementally before writing again; CLI's update is not lost.
		assert!(desktop.sync().unwrap());
		assert_eq!(desktop.state().counts.get("a"), Some(&1));
		assert_eq!(desktop.state().counts.get("b"), Some(&2));
		assert!(!desktop.sync().unwrap());

		// CLI compacts to generation 1; desktop catches up across the generation flip.
		cli.compact().unwrap();
		cli
			.append(CounterEvent::Inc {
				key: "c".into(),
				by: 3,
			})
			.unwrap();

		assert!(desktop.sync().unwrap());
		assert_eq!(desktop.generation(), 1);
		assert_eq!(desktop.state().counts.get("a"), Some(&1));
		assert_eq!(desktop.state().counts.get("b"), Some(&2));
		assert_eq!(desktop.state().counts.get("c"), Some(&3));

		let _ = fs::remove_dir_all(&dir);
	}

	#[test]
	fn tolerates_and_repairs_truncated_trailing_line_from_crash() {
		let dir = unique_dir("crash");
		let options = JournalOptions::default();

		let mut store = JournalStore::open(&dir, apply_counter, options).unwrap();
		store
			.append(CounterEvent::Inc {
				key: "good".into(),
				by: 10,
			})
			.unwrap();

		// Simulate a mid-line crash leaving an unterminated JSON fragment at EOF.
		let mut raw = OpenOptions::new()
			.append(true)
			.open(dir.join("events.0.jsonl"))
			.unwrap();
		raw.write_all(br#"{"Inc":{"key":"broken"#).unwrap();
		drop(raw);

		// Reopening ignores the partial tail and preserves the valid event.
		let mut recovered = JournalStore::open(&dir, apply_counter, options).unwrap();
		assert_eq!(recovered.state().counts.get("good"), Some(&10));

		// Appending repairs the unterminated tail first so the new event is not glued to it.
		recovered
			.append(CounterEvent::Inc {
				key: "after".into(),
				by: 5,
			})
			.unwrap();

		let final_read = JournalStore::open(&dir, apply_counter, options).unwrap();
		assert_eq!(final_read.state().counts.get("good"), Some(&10));
		assert_eq!(final_read.state().counts.get("after"), Some(&5));

		// Also verify recovery when a corrupted final line includes a trailing newline.
		let mut raw = OpenOptions::new()
			.append(true)
			.open(dir.join("events.0.jsonl"))
			.unwrap();
		raw.write_all(b"{corrupt-json}\n").unwrap();
		drop(raw);

		let mut recovered_nl = JournalStore::open(&dir, apply_counter, options).unwrap();
		assert_eq!(recovered_nl.state().counts.get("good"), Some(&10));
		assert_eq!(recovered_nl.state().counts.get("after"), Some(&5));
		recovered_nl
			.append(CounterEvent::Inc {
				key: "healed".into(),
				by: 1,
			})
			.unwrap();

		let verified = JournalStore::open(&dir, apply_counter, options).unwrap();
		assert_eq!(verified.state().counts.get("healed"), Some(&1));

		let _ = fs::remove_dir_all(&dir);
	}

	#[test]
	fn seed_if_empty_is_idempotent_under_existing_data() {
		let dir = unique_dir("seed");
		let options = JournalOptions::default();

		let mut first = JournalStore::open(&dir, apply_counter, options).unwrap();
		let mut seed_state = CounterState::default();
		seed_state.counts.insert("legacy".into(), 7);
		assert!(first.seed_if_empty(seed_state).unwrap());
		assert_eq!(first.generation(), 1);

		let mut second = JournalStore::open(&dir, apply_counter, options).unwrap();
		let mut competing = CounterState::default();
		competing.counts.insert("other".into(), 99);
		assert!(!second.seed_if_empty(competing).unwrap());
		assert_eq!(second.state().counts.get("legacy"), Some(&7));
		assert_eq!(second.state().counts.get("other"), None);

		let _ = fs::remove_dir_all(&dir);
	}

	#[test]
	fn concurrent_handles_lose_zero_events_across_compactions() {
		let dir = unique_dir("concurrent");
		let options = JournalOptions {
			compact_after_events: 12,
			compact_after_bytes: 0,
			sync_writes: false,
		};

		let mut handles = Vec::new();
		for worker in 0..6u64 {
			let dir = dir.clone();
			handles.push(thread::spawn(move || {
				let mut store = JournalStore::open(&dir, apply_counter, options).unwrap();
				for _ in 0..25 {
					store
						.append(CounterEvent::Inc {
							key: format!("w{worker}"),
							by: 1,
						})
						.unwrap();
				}
			}));
		}

		for handle in handles {
			handle.join().unwrap();
		}

		let final_store = JournalStore::open(&dir, apply_counter, options).unwrap();
		assert!(final_store.generation() >= 1);
		for worker in 0..6u64 {
			assert_eq!(
				final_store.state().counts.get(&format!("w{worker}")),
				Some(&25)
			);
		}

		let _ = fs::remove_dir_all(&dir);
	}
}
