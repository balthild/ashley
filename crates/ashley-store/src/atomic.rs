use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::error::StoreError;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Returns the OS-standard per-user data directory for an application.
///
/// - macOS: `$HOME/Library/Application Support/<display_name>`
/// - Windows: `%APPDATA%\<display_name>`
/// - Other Unix: `$XDG_CONFIG_HOME/<unix_name>` (when non-empty) or `$HOME/.config/<unix_name>`
pub fn app_data_dir(display_name: &str, unix_name: &str) -> Result<PathBuf, StoreError> {
	#[cfg(target_os = "macos")]
	{
		let _ = unix_name;
		let home = std::env::var("HOME").map_err(|_| StoreError::NoDataDir)?;
		Ok(
			PathBuf::from(home)
				.join("Library")
				.join("Application Support")
				.join(display_name),
		)
	}
	#[cfg(target_os = "windows")]
	{
		let _ = unix_name;
		let appdata = std::env::var("APPDATA").map_err(|_| StoreError::NoDataDir)?;
		Ok(PathBuf::from(appdata).join(display_name))
	}
	#[cfg(not(any(target_os = "macos", target_os = "windows")))]
	{
		let _ = display_name;
		if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
			&& !xdg.is_empty()
		{
			return Ok(PathBuf::from(xdg).join(unix_name));
		}
		let home = std::env::var("HOME").map_err(|_| StoreError::NoDataDir)?;
		Ok(PathBuf::from(home).join(".config").join(unix_name))
	}
}

/// Atomically writes `bytes` to `path` via a unique temporary file in the same directory.
///
/// Creates missing parent directories automatically. Unlike a fixed `.tmp` sibling,
/// each write uses a process- and sequence-unique temporary filename opened with
/// `create_new(true)` so concurrent writers never clobber one another's staging file.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), StoreError> {
	write_atomic_inner(path, bytes, false)
}

pub(crate) fn write_atomic_inner(path: &Path, bytes: &[u8], sync: bool) -> Result<(), StoreError> {
	let parent = path
		.parent()
		.filter(|p| !p.as_os_str().is_empty())
		.unwrap_or_else(|| Path::new("."));
	fs::create_dir_all(parent).map_err(|e| StoreError::io(parent.to_path_buf(), e))?;

	let file_name = path
		.file_name()
		.and_then(|name| name.to_str())
		.unwrap_or("file");
	let pid = std::process::id();

	let (tmp_path, mut tmp_file) = loop {
		let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
		let candidate = parent.join(format!(".{file_name}.{pid}.{seq}.tmp"));
		match OpenOptions::new()
			.write(true)
			.create_new(true)
			.open(&candidate)
		{
			Ok(file) => break (candidate, file),
			Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
			Err(err) => return Err(StoreError::io(candidate, err)),
		}
	};

	let write_result = (|| -> io::Result<()> {
		tmp_file.write_all(bytes)?;
		tmp_file.flush()?;
		if sync {
			tmp_file.sync_all()?;
		}
		Ok(())
	})();

	drop(tmp_file);

	if let Err(err) = write_result {
		let _ = fs::remove_file(&tmp_path);
		return Err(StoreError::io(tmp_path, err));
	}

	if let Err(err) = rename_atomic(&tmp_path, path) {
		let _ = fs::remove_file(&tmp_path);
		return Err(StoreError::io(path.to_path_buf(), err));
	}

	Ok(())
}

fn rename_atomic(src: &Path, dst: &Path) -> io::Result<()> {
	#[cfg(not(windows))]
	{
		fs::rename(src, dst)
	}
	#[cfg(windows)]
	{
		// On Windows, `MoveFileExW(..., MOVEFILE_REPLACE_EXISTING)` transiently returns
		// `PermissionDenied` (`ERROR_ACCESS_DENIED`) when concurrent writers or readers
		// contend on the destination file.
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

/// Reads and deserializes a JSON file, returning `Ok(None)` when `path` does not exist.
pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, StoreError> {
	let raw = match fs::read(path) {
		Ok(bytes) => bytes,
		Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
		Err(err) => return Err(StoreError::io(path.to_path_buf(), err)),
	};
	serde_json::from_slice(&raw)
		.map(Some)
		.map_err(|err| StoreError::format(err.to_string()))
}

/// Serializes `value` as compact JSON and atomically writes it to `path`.
pub fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), StoreError> {
	let bytes = serde_json::to_vec(value).map_err(|err| StoreError::format(err.to_string()))?;
	write_atomic(path, &bytes)
}

/// Serializes `value` as pretty-printed JSON and atomically writes it to `path`.
pub fn write_json_pretty<T: Serialize>(path: &Path, value: &T) -> Result<(), StoreError> {
	let bytes =
		serde_json::to_vec_pretty(value).map_err(|err| StoreError::format(err.to_string()))?;
	write_atomic(path, &bytes)
}

#[cfg(test)]
mod tests {
	use std::sync::Arc;
	use std::thread;
	use std::time::{SystemTime, UNIX_EPOCH};

	use super::*;

	fn unique_temp_dir(name: &str) -> PathBuf {
		let nanos = SystemTime::now()
			.duration_since(UNIX_EPOCH)
			.unwrap()
			.as_nanos();
		let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
		let dir = std::env::temp_dir().join(format!(
			"ashley-store-atomic-{name}-{}-{nanos}-{seq}",
			std::process::id()
		));
		fs::create_dir_all(&dir).unwrap();
		dir
	}

	#[test]
	fn read_json_returns_none_for_missing_file() {
		let dir = unique_temp_dir("missing");
		let value: Option<u32> = read_json(&dir.join("absent.json")).unwrap();
		assert_eq!(value, None);
		let _ = fs::remove_dir_all(&dir);
	}

	#[test]
	fn concurrent_atomic_writes_never_collide_or_corrupt() {
		let dir = unique_temp_dir("concurrent");
		let target = Arc::new(dir.join("rates.json"));
		let mut handles = Vec::new();

		for worker in 0..8usize {
			let path = Arc::clone(&target);
			handles.push(thread::spawn(move || {
				for iter in 0..40usize {
					let payload = vec![worker * 1000 + iter; 16];
					write_json(&path, &payload).unwrap();
				}
			}));
		}

		for handle in handles {
			handle.join().unwrap();
		}

		let final_val: Vec<usize> = read_json(&target).unwrap().unwrap();
		assert_eq!(final_val.len(), 16);
		assert!(final_val.iter().all(|&v| v == final_val[0]));

		// No stale temporary files should remain after successful writes.
		let entries: Vec<_> = fs::read_dir(&dir)
			.unwrap()
			.map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
			.collect();
		assert_eq!(entries, vec!["rates.json"]);

		let _ = fs::remove_dir_all(&dir);
	}
}
