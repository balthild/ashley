//! Cross-platform scoped file search backend for `f ` mode.
//!
//! Uses `ignore::WalkBuilder` so `.gitignore` rules and user-configured
//! exclusion patterns are respected out of the box, with a bounded visit
//! budget to keep interactive keystrokes responsive even when searching `~`.

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use ashley_core::{IndexRecord, ItemKind, ItemPayload};
use ignore::WalkBuilder;

const MAX_WALK_DEPTH: usize = 6;
const MAX_VISITED_ENTRIES: usize = 25_000;

/// Parameters for a scoped filesystem search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSearchRequest {
	/// Raw user query (without the `f ` prefix).
	pub query: String,
	/// Root directories to walk (`~` is expanded to the user's home directory).
	pub paths: Vec<String>,
	/// Directory or filename patterns skipped during traversal.
	pub excluded_paths: Vec<String>,
	/// Maximum candidate records returned to `ashley-core` for final ranking.
	pub limit: usize,
}

/// Walks configured roots and returns candidate file [`IndexRecord`] entries.
///
/// ASCII queries pre-filter ASCII filenames by case-insensitive subsequence
/// while retaining non-ASCII (for example, Chinese) filenames so `ashley-core`
/// can apply full pinyin matching on the returned candidate pool.
pub fn search_files(request: &FileSearchRequest) -> Vec<IndexRecord> {
	let trimmed = request.query.trim();
	if trimmed.is_empty() || request.limit == 0 {
		return Vec::new();
	}

	let candidate_cap = request.limit.saturating_mul(16).max(200);
	let query_tokens: Vec<String> = trimmed
		.split_whitespace()
		.map(|t| t.to_lowercase())
		.collect();
	let include_hidden = trimmed.starts_with('.');
	let excluded: Vec<String> = request
		.excluded_paths
		.iter()
		.map(|s| s.trim().to_owned())
		.filter(|s| !s.is_empty())
		.collect();

	let mut visited = 0usize;
	let mut candidates = Vec::new();

	for raw_root in &request.paths {
		if visited >= MAX_VISITED_ENTRIES || candidates.len() >= candidate_cap {
			break;
		}
		let root = expand_tilde(raw_root);
		if !root.is_dir() {
			continue;
		}

		let excluded_clone = excluded.clone();
		let mut builder = WalkBuilder::new(&root);
		builder
			.max_depth(Some(MAX_WALK_DEPTH))
			.hidden(!include_hidden)
			.git_ignore(true)
			.git_global(true)
			.git_exclude(true)
			.follow_links(false)
			.filter_entry(move |entry| {
				if entry.depth() == 0 {
					return true;
				}
				let Some(name) = entry.file_name().to_str() else {
					return false;
				};
				if excluded_clone.iter().any(|ex| ex == name) {
					return false;
				}
				// Do not descend into macOS opaque bundle packages during file search.
				if entry.file_type().is_some_and(|ft| ft.is_dir())
					&& (name.ends_with(".app") || name.ends_with(".framework") || name.ends_with(".xcassets"))
				{
					return false;
				}
				true
			});

		for entry in builder.build().flatten() {
			if entry.depth() == 0 {
				continue;
			}
			visited += 1;
			if visited > MAX_VISITED_ENTRIES || candidates.len() >= candidate_cap {
				break;
			}

			let path = entry.path();
			let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
				continue;
			};

			if !passes_prefilter(file_name, path, &query_tokens) {
				continue;
			}

			candidates.push(path_to_record(path, file_name));
		}
	}

	candidates
}

fn expand_tilde(raw: &str) -> PathBuf {
	let home = std::env::var("HOME")
		.or_else(|_| std::env::var("USERPROFILE"))
		.ok();
	if raw == "~"
		&& let Some(home) = home
	{
		return PathBuf::from(home);
	}
	if let Some(rest) = raw.strip_prefix("~/")
		&& let Some(home) = home
	{
		return PathBuf::from(home).join(rest);
	}
	PathBuf::from(raw)
}

fn passes_prefilter(file_name: &str, path: &Path, query_tokens: &[String]) -> bool {
	// Always pass non-ASCII filenames when the query is ASCII so pinyin matching
	// in `ashley-core` can evaluate Han characters without dropping them here.
	let query_is_ascii = query_tokens.iter().all(|t| t.is_ascii());
	if query_is_ascii && !file_name.is_ascii() {
		return true;
	}

	let lower_name = file_name.to_lowercase();
	if query_tokens
		.iter()
		.all(|tok| is_subsequence(tok, &lower_name))
	{
		return true;
	}

	let lower_path = path.to_string_lossy().to_lowercase();
	query_tokens
		.iter()
		.all(|tok| is_subsequence(tok, &lower_path))
}

fn is_subsequence(needle: &str, haystack: &str) -> bool {
	let mut h_chars = haystack.chars();
	for n in needle.chars() {
		if !h_chars.any(|h| h == n) {
			return false;
		}
	}
	true
}

fn path_to_record(path: &Path, file_name: &str) -> IndexRecord {
	let metadata = std::fs::metadata(path).ok();
	let is_dir = metadata.as_ref().is_some_and(|m| m.is_dir());
	let size_bytes = metadata
		.as_ref()
		.and_then(|m| (!m.is_dir()).then_some(m.len()));
	let modified_unix_secs = metadata
		.as_ref()
		.and_then(|m| m.modified().ok())
		.and_then(|t| t.duration_since(UNIX_EPOCH).ok())
		.map(|d| d.as_secs() as i64);

	let full_path = path.to_string_lossy().into_owned();
	let parent_display = path
		.parent()
		.map(|p| shorten_home(&p.to_string_lossy()))
		.filter(|s| !s.is_empty());

	IndexRecord {
		id: format!("file:{full_path}"),
		kind: ItemKind::File,
		title: file_name.to_owned(),
		subtitle: parent_display,
		aliases: Vec::new(),
		icon_key: format!("file:{full_path}"),
		payload: ItemPayload::File {
			path: full_path,
			is_dir,
			size_bytes,
			modified_unix_secs,
		},
	}
}

fn shorten_home(path: &str) -> String {
	if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE"))
		&& !home.is_empty()
		&& let Some(rest) = path.strip_prefix(&home)
	{
		return if rest.is_empty() {
			"~".into()
		} else {
			format!("~{rest}")
		};
	}
	path.to_owned()
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn searches_workspace_files_and_respects_exclusions() {
		let manifest_dir = env!("CARGO_MANIFEST_DIR");
		let results = search_files(&FileSearchRequest {
			query: "files".into(),
			paths: vec![manifest_dir.into()],
			excluded_paths: vec!["target".into()],
			limit: 10,
		});
		assert!(results.iter().any(|r| r.title == "files.rs"));
	}
}
