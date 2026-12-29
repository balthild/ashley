//! macOS privacy permission checks that lack dedicated framework APIs.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

use crate::files::current_home_dir;

/// Returns `true` if the current process holds macOS Full Disk Access
/// (`kTCCServiceSystemPolicyAllFiles`).
///
/// Apple does not expose a public preflight API for Full Disk Access. This
/// probes an ordered list of FDA-only files via `open(O_RDONLY)` without
/// touching Desktop, Documents, Downloads, or media folders that trigger
/// interactive TCC prompts.
pub fn is_full_disk_access_granted() -> bool {
	let home = current_home_dir();
	let candidates = full_disk_access_probe_paths(home.as_deref());
	probe_paths_with(&candidates, |path| File::open(path).map(|_| ()))
}

fn full_disk_access_probe_paths(home_dir: Option<&Path>) -> Vec<PathBuf> {
	let mut paths = Vec::with_capacity(4);
	if let Some(home) = home_dir {
		// User-owned TCC database: always present on macOS accounts and gated
		// strictly by `kTCCServiceSystemPolicyAllFiles` without prompting.
		paths.push(home.join("Library/Application Support/com.apple.TCC/TCC.db"));
	}
	// System-wide fallback when `$HOME` is unset or the user TCC database is absent.
	paths.push(PathBuf::from(
		"/Library/Preferences/com.apple.TimeMachine.plist",
	));
	if let Some(home) = home_dir {
		paths.push(home.join("Library/Safari/CloudTabs.db"));
		paths.push(home.join("Library/Safari/Bookmarks.plist"));
	}
	paths
}

fn probe_paths_with<F>(paths: &[PathBuf], mut try_open: F) -> bool
where
	F: FnMut(&Path) -> io::Result<()>,
{
	for path in paths {
		match try_open(path) {
			Ok(()) => return true,
			// macOS TCC/MAC denies `open(2)` with `EPERM` (whereas POSIX mode errors
			// return `EACCES`). Treat `EPERM` on an existing probe file as a
			// definitive denial rather than probing further fallback files.
			Err(err) if err.raw_os_error() == Some(libc::EPERM) => return false,
			Err(_) => continue,
		}
	}
	false
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn probe_paths_order_prefers_user_tcc_then_system_and_safari_fallbacks() {
		let paths = full_disk_access_probe_paths(Some(Path::new("/Users/tester")));
		assert_eq!(
			paths,
			vec![
				PathBuf::from("/Users/tester/Library/Application Support/com.apple.TCC/TCC.db"),
				PathBuf::from("/Library/Preferences/com.apple.TimeMachine.plist"),
				PathBuf::from("/Users/tester/Library/Safari/CloudTabs.db"),
				PathBuf::from("/Users/tester/Library/Safari/Bookmarks.plist"),
			]
		);

		let without_home = full_disk_access_probe_paths(None);
		assert_eq!(
			without_home,
			vec![PathBuf::from(
				"/Library/Preferences/com.apple.TimeMachine.plist"
			)]
		);
	}

	#[test]
	fn probe_returns_true_on_first_readable_candidate() {
		let paths = full_disk_access_probe_paths(Some(Path::new("/Users/tester")));
		let mut visited = Vec::new();
		let granted = probe_paths_with(&paths, |path| {
			visited.push(path.to_path_buf());
			Ok(())
		});
		assert!(granted);
		assert_eq!(visited.len(), 1);
	}

	#[test]
	fn probe_short_circuits_on_eperm_tcc_denial() {
		let paths = full_disk_access_probe_paths(Some(Path::new("/Users/tester")));
		let mut visited = Vec::new();
		let granted = probe_paths_with(&paths, |path| {
			visited.push(path.to_path_buf());
			Err(io::Error::from_raw_os_error(libc::EPERM))
		});
		assert!(!granted);
		assert_eq!(visited.len(), 1);
	}

	#[test]
	fn probe_continues_past_missing_or_eacces_files_to_fallback() {
		let paths = full_disk_access_probe_paths(Some(Path::new("/Users/tester")));
		let mut visited = Vec::new();
		let granted = probe_paths_with(&paths, |path| {
			visited.push(path.to_path_buf());
			match visited.len() {
				1 => Err(io::Error::from_raw_os_error(libc::ENOENT)),
				2 => Err(io::Error::from_raw_os_error(libc::EACCES)),
				_ => Ok(()),
			}
		});
		assert!(granted);
		assert_eq!(visited.len(), 3);
	}

	#[test]
	fn probe_returns_false_when_all_candidates_are_missing() {
		let paths = full_disk_access_probe_paths(Some(Path::new("/Users/tester")));
		let granted = probe_paths_with(&paths, |_| Err(io::Error::from_raw_os_error(libc::ENOENT)));
		assert!(!granted);
	}

	#[test]
	fn live_full_disk_access_probe_does_not_panic() {
		let _ = is_full_disk_access_granted();
	}
}
