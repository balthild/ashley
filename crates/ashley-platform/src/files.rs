//! Cross-platform scoped file search backend and direct path navigation for `f ` mode.
//!
//! Normal queries are served by the persistent in-memory [`crate::file_index::FileIndexService`],
//! with [`search_files_walk`] retained as a bounded live-walk fallback before the initial
//! snapshot finishes building. Neither path parses `.gitignore`; both follow `search_paths`,
//! `excluded_paths`, hidden-entry filtering, and opaque macOS bundle boundaries.

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use ashley_core::{FilePathMatchKind, IndexRecord, ItemKind, ItemPayload};
use ignore::WalkBuilder;

const MAX_WALK_DEPTH: usize = 6;
const MAX_VISITED_ENTRIES: usize = 25_000;

/// Result of resolving a filesystem path query (`~...` or `/...`) in file mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilePathMatchResult {
	/// Classification of how the path query resolved.
	pub kind: FilePathMatchKind,
	/// User home directory path used to preserve `~` formatting during Tab completion.
	pub home_dir: Option<String>,
	/// Matched filesystem entries in display order.
	pub items: Vec<IndexRecord>,
}

/// Resolves a filesystem path query (`~...`, `/...`, or Windows drive/UNC path) for `f ` mode.
///
/// - Existing directory or symlink to a directory: lists its contents.
/// - Existing file (or non-directory): returns only that file itself.
/// - Nonexistent path: prefix-matches entries in its parent directory.
pub fn match_file_path(query: &str, limit: usize) -> FilePathMatchResult {
	let home = current_home_dir();
	match_file_path_with_home(query, limit, home.as_deref())
}

fn match_file_path_with_home(
	query: &str,
	limit: usize,
	home_dir: Option<&Path>,
) -> FilePathMatchResult {
	let windows = cfg!(windows);
	let home_dir_str = home_dir.map(|p| normalize_separators(&p.to_string_lossy(), windows));
	let not_found = || FilePathMatchResult {
		kind: FilePathMatchKind::NotFound,
		home_dir: home_dir_str.clone(),
		items: Vec::new(),
	};

	if limit == 0 {
		return not_found();
	}

	let Some((resolved, ends_with_sep, dot_prefix)) =
		resolve_query_path(query, home_dir_str.as_deref(), windows)
	else {
		return not_found();
	};

	if dot_prefix {
		let Some((parent_str, _)) = split_parent_and_prefix(&resolved, windows) else {
			return not_found();
		};
		return prefix_match_in_dir(Path::new(parent_str), ".", limit, home_dir, home_dir_str);
	}

	let path = Path::new(&resolved);
	match std::fs::metadata(path) {
		Ok(meta) if meta.is_dir() => {
			let dir_str = strip_trailing_sep(&resolved, windows);
			let items = list_directory_entries(Path::new(dir_str), limit, home_dir);
			return FilePathMatchResult {
				kind: FilePathMatchKind::Directory,
				home_dir: home_dir_str,
				items,
			};
		}
		Ok(_) => {
			let file_str = strip_trailing_sep(&resolved, windows);
			let file_path = Path::new(file_str);
			if let Some(file_name) = file_path.file_name().and_then(|n| n.to_str()) {
				return FilePathMatchResult {
					kind: FilePathMatchKind::File,
					home_dir: home_dir_str,
					items: vec![path_to_record_with_home(file_path, file_name, home_dir)],
				};
			}
			return not_found();
		}
		Err(_) => {
			if !ends_with_sep
				&& std::fs::symlink_metadata(path).is_ok()
				&& let Some(file_name) = path.file_name().and_then(|n| n.to_str())
			{
				return FilePathMatchResult {
					kind: FilePathMatchKind::File,
					home_dir: home_dir_str,
					items: vec![path_to_record_with_home(path, file_name, home_dir)],
				};
			}
		}
	}

	if ends_with_sep {
		return not_found();
	}

	let Some((parent_str, prefix)) = split_parent_and_prefix(&resolved, windows) else {
		return not_found();
	};

	prefix_match_in_dir(Path::new(parent_str), prefix, limit, home_dir, home_dir_str)
}

fn list_directory_entries(dir: &Path, limit: usize, home_dir: Option<&Path>) -> Vec<IndexRecord> {
	let Ok(read_dir) = std::fs::read_dir(dir) else {
		return Vec::new();
	};

	let mut items: Vec<IndexRecord> = read_dir
		.flatten()
		.filter_map(|entry| {
			let path = entry.path();
			let file_name = entry.file_name();
			let name = file_name.to_str()?;
			let meta = dir_entry_metadata(&entry, &path);
			Some(path_to_record_with_metadata(&path, name, home_dir, meta))
		})
		.collect();

	items.sort_by(|a, b| compare_path_records(a, b, None));
	items.truncate(limit);
	items
}

fn prefix_match_in_dir(
	parent: &Path,
	prefix: &str,
	limit: usize,
	home_dir: Option<&Path>,
	home_dir_str: Option<String>,
) -> FilePathMatchResult {
	let Ok(meta) = std::fs::metadata(parent) else {
		return FilePathMatchResult {
			kind: FilePathMatchKind::NotFound,
			home_dir: home_dir_str,
			items: Vec::new(),
		};
	};
	if !meta.is_dir() {
		return FilePathMatchResult {
			kind: FilePathMatchKind::NotFound,
			home_dir: home_dir_str,
			items: Vec::new(),
		};
	}

	let Ok(read_dir) = std::fs::read_dir(parent) else {
		return FilePathMatchResult {
			kind: FilePathMatchKind::NotFound,
			home_dir: home_dir_str,
			items: Vec::new(),
		};
	};

	let mut items: Vec<IndexRecord> = read_dir
		.flatten()
		.filter_map(|entry| {
			let file_name = entry.file_name();
			let name = file_name.to_str()?;
			if !starts_with_ignore_case(name, prefix) {
				return None;
			}
			let path = entry.path();
			let meta = dir_entry_metadata(&entry, &path);
			Some(path_to_record_with_metadata(&path, name, home_dir, meta))
		})
		.collect();

	items.sort_by(|a, b| compare_path_records(a, b, Some(prefix)));
	items.truncate(limit);

	FilePathMatchResult {
		kind: FilePathMatchKind::Prefix {
			prefix: prefix.to_owned(),
		},
		home_dir: home_dir_str,
		items,
	}
}

fn compare_path_records(
	a: &IndexRecord,
	b: &IndexRecord,
	prefix: Option<&str>,
) -> std::cmp::Ordering {
	let a_hidden = a.title.starts_with('.');
	let b_hidden = b.title.starts_with('.');
	let a_is_dir = matches!(a.payload, ItemPayload::File { is_dir: true, .. });
	let b_is_dir = matches!(b.payload, ItemPayload::File { is_dir: true, .. });

	a_hidden
		.cmp(&b_hidden)
		.then_with(|| b_is_dir.cmp(&a_is_dir))
		.then_with(|| match prefix {
			Some(p) => b.title.starts_with(p).cmp(&a.title.starts_with(p)),
			None => std::cmp::Ordering::Equal,
		})
		.then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
		.then_with(|| a.title.cmp(&b.title))
}

fn starts_with_ignore_case(text: &str, prefix: &str) -> bool {
	let mut prefix_lower = prefix.chars().flat_map(char::to_lowercase);
	let mut next_expected = prefix_lower.next();
	if next_expected.is_none() {
		return true;
	}

	for ch in text.chars() {
		for lc in ch.to_lowercase() {
			match next_expected {
				Some(exp) if exp == lc => {
					next_expected = prefix_lower.next();
				}
				Some(_) => return false,
				None => return true,
			}
		}
		if next_expected.is_none() {
			return true;
		}
	}

	false
}

fn is_windows_drive_path(path: &str) -> bool {
	let bytes = path.as_bytes();
	bytes.len() >= 3
		&& bytes[0].is_ascii_alphabetic()
		&& bytes[1] == b':'
		&& matches!(bytes[2], b'/' | b'\\')
}

fn resolve_query_path(
	query: &str,
	home_dir: Option<&str>,
	windows: bool,
) -> Option<(String, bool, bool)> {
	let is_sep = |ch: char| ch == '/' || (windows && ch == '\\');
	let sep = if windows { '\\' } else { '/' };

	if query == "~" {
		let home = home_dir.filter(|h| !h.is_empty())?;
		return Some((normalize_separators(home, windows), false, false));
	}

	if query.starts_with('~') && query[1..].chars().next().is_some_and(is_sep) {
		let home = home_dir.filter(|h| !h.is_empty())?;
		let rest = &query[2..];
		let ends_with_sep = query.chars().next_back().is_some_and(is_sep);
		let dot_prefix = query.ends_with("/.") || (windows && query.ends_with("\\."));
		let clean_rest = rest.trim_start_matches(is_sep);
		let home_norm = normalize_separators(home, windows);
		let resolved = if clean_rest.is_empty() {
			home_norm
		} else {
			let base = strip_trailing_sep(&home_norm, windows);
			let rest_norm = normalize_separators(clean_rest, windows);
			if base.ends_with(sep) {
				format!("{base}{rest_norm}")
			} else {
				format!("{base}{sep}{rest_norm}")
			}
		};
		return Some((resolved, ends_with_sep, dot_prefix));
	}

	let is_rooted = if windows {
		query.starts_with('/') || query.starts_with('\\') || is_windows_drive_path(query)
	} else {
		query.starts_with('/')
	};
	if is_rooted {
		let ends_with_sep = query.chars().next_back().is_some_and(is_sep);
		let dot_prefix = query.ends_with("/.") || (windows && query.ends_with("\\."));
		return Some((
			normalize_separators(query, windows),
			ends_with_sep,
			dot_prefix,
		));
	}

	None
}

fn normalize_separators(raw: &str, windows: bool) -> String {
	if !windows {
		let mut out = String::with_capacity(raw.len());
		let mut prev_slash = false;
		for ch in raw.chars() {
			if ch == '/' {
				if !prev_slash {
					out.push('/');
					prev_slash = true;
				}
			} else {
				out.push(ch);
				prev_slash = false;
			}
		}
		return out;
	}

	let mut out = String::with_capacity(raw.len());
	let bytes = raw.as_bytes();
	// Preserve a leading UNC prefix (`\\server\share` or `\\?\...`) before collapsing
	// duplicate separators in the remainder of the path.
	let rest =
		if bytes.len() >= 2 && matches!(bytes[0], b'/' | b'\\') && matches!(bytes[1], b'/' | b'\\') {
			out.push_str("\\\\");
			raw.trim_start_matches(['/', '\\'])
		} else {
			raw
		};

	let mut prev_sep = false;
	for ch in rest.chars() {
		if ch == '/' || ch == '\\' {
			if !prev_sep {
				out.push('\\');
				prev_sep = true;
			}
		} else {
			out.push(ch);
			prev_sep = false;
		}
	}
	out
}

fn strip_trailing_sep(path: &str, windows: bool) -> &str {
	if !windows {
		return if path == "/" {
			"/"
		} else {
			path.trim_end_matches('/')
		};
	}

	if path == "\\\\" || path == "//" {
		return path;
	}
	let trimmed = path.trim_end_matches(['/', '\\']);
	if trimmed.is_empty() {
		return &path[..1];
	}
	// Keep the root separator on drive roots (`C:\`), because bare `C:` on Windows
	// resolves against the process's drive-relative working directory instead of the root.
	if trimmed.len() == 2
		&& trimmed.as_bytes()[0].is_ascii_alphabetic()
		&& trimmed.as_bytes()[1] == b':'
	{
		return &path[..3];
	}
	trimmed
}

fn split_parent_and_prefix(resolved: &str, windows: bool) -> Option<(&str, &str)> {
	let sep = if windows { '\\' } else { '/' };
	if windows && resolved == "\\\\" {
		return None;
	}
	let slash_idx = resolved.rfind(sep)?;
	if windows && resolved.starts_with("\\\\") && slash_idx <= 1 {
		return None;
	}
	let prefix = &resolved[slash_idx + 1..];
	if prefix.is_empty() {
		return None;
	}
	let parent_str = strip_trailing_sep(&resolved[..=slash_idx], windows);
	Some((parent_str, prefix))
}

pub(crate) fn current_home_dir() -> Option<PathBuf> {
	std::env::var("HOME")
		.or_else(|_| std::env::var("USERPROFILE"))
		.ok()
		.filter(|s| !s.is_empty())
		.map(PathBuf::from)
}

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
/// Single-term queries pre-filter only against each entry's own filename so
/// matching a folder name does not flood results with every descendant file.
/// Multi-term queries also collect directory-assisted candidates (matching
/// against the entry's relative parent directory) into a separate bounded
/// secondary bucket that cannot prematurely terminate traversal for direct
/// filename matches. Non-ASCII names and directories are retained for ASCII
/// queries so `ashley-core` can apply full pinyin matching.
pub fn search_files(request: &FileSearchRequest) -> Vec<IndexRecord> {
	search_files_walk(request)
}

/// Bounded live-walk fallback used while the persistent file index is building
/// or when callers invoke stateless file search without a running index service.
pub(crate) fn search_files_walk(request: &FileSearchRequest) -> Vec<IndexRecord> {
	let trimmed = request.query.trim();
	if trimmed.is_empty() || request.limit == 0 {
		return Vec::new();
	}

	let candidate_cap = request.limit.saturating_mul(16).max(200);
	let path_cap = (candidate_cap / 2).max(64);
	let query_tokens: Vec<String> = trimmed
		.split_whitespace()
		.map(|t| t.to_lowercase())
		.collect();
	let multi_term = query_tokens.len() >= 2;
	let query_is_ascii = query_tokens.iter().all(|t| t.is_ascii());
	let include_hidden = trimmed.starts_with('.');
	let excluded: Vec<String> = request
		.excluded_paths
		.iter()
		.map(|s| s.trim().to_owned())
		.filter(|s| !s.is_empty())
		.collect();

	let home = current_home_dir();
	let mut visited = 0usize;
	let mut name_matches = Vec::new();
	let mut path_matches = Vec::new();

	for raw_root in &request.paths {
		if visited >= MAX_VISITED_ENTRIES || name_matches.len() >= candidate_cap {
			break;
		}
		let root = expand_tilde_with(raw_root, home.as_deref());
		if !root.is_dir() {
			continue;
		}

		let excluded_clone = excluded.clone();
		let mut builder = WalkBuilder::new(&root);
		builder
			.max_depth(Some(MAX_WALK_DEPTH))
			.hidden(!include_hidden)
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
			if visited > MAX_VISITED_ENTRIES || name_matches.len() >= candidate_cap {
				break;
			}

			let path = entry.path();
			let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
				continue;
			};

			let bucket = if multi_term {
				let relative_dir = searchable_parent_dir(path, &root, home.as_deref());
				classify_multi_term_prefilter(
					file_name,
					relative_dir.as_deref(),
					&query_tokens,
					query_is_ascii,
				)
			} else if passes_name_prefilter(file_name, &query_tokens, query_is_ascii) {
				PrefilterBucket::NameOnly
			} else {
				PrefilterBucket::None
			};

			match bucket {
				PrefilterBucket::None => continue,
				PrefilterBucket::NameOnly => {
					let meta = walk_entry_metadata(&entry, path);
					name_matches.push(path_to_record_with_metadata(
						path,
						file_name,
						home.as_deref(),
						meta,
					));
				}
				PrefilterBucket::WithDir => {
					if path_matches.len() >= path_cap {
						continue;
					}
					let meta = walk_entry_metadata(&entry, path);
					path_matches.push(path_to_record_with_metadata(
						path,
						file_name,
						home.as_deref(),
						meta,
					));
				}
			}
		}
	}

	name_matches.extend(path_matches);
	name_matches
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PrefilterBucket {
	None,
	NameOnly,
	WithDir,
}

fn searchable_parent_dir(path: &Path, root: &Path, home: Option<&Path>) -> Option<String> {
	let parent = path.parent()?;
	if let Some(home_dir) = home
		&& let Ok(rel) = parent.strip_prefix(home_dir)
	{
		let text = rel.to_string_lossy();
		return (!text.is_empty()).then(|| text.into_owned());
	}

	let base = root.parent().unwrap_or(root);
	let rel = parent
		.strip_prefix(base)
		.ok()
		.or_else(|| parent.strip_prefix(root).ok())?;
	let text = rel.to_string_lossy();
	(!text.is_empty()).then(|| text.into_owned())
}

pub(crate) fn expand_tilde_with(raw: &str, home: Option<&Path>) -> PathBuf {
	let windows = cfg!(windows);
	if raw == "~"
		&& let Some(home) = home
	{
		return PathBuf::from(normalize_separators(&home.to_string_lossy(), windows));
	}
	let rest = raw
		.strip_prefix("~/")
		.or_else(|| windows.then(|| raw.strip_prefix("~\\")).flatten());
	if let Some(rest) = rest
		&& let Some(home) = home
	{
		let home_norm = normalize_separators(&home.to_string_lossy(), windows);
		let clean_rest = rest.trim_start_matches(|ch| ch == '/' || (windows && ch == '\\'));
		if clean_rest.is_empty() {
			return PathBuf::from(home_norm);
		}
		return PathBuf::from(home_norm).join(normalize_separators(clean_rest, windows));
	}
	PathBuf::from(raw)
}

fn passes_name_prefilter(file_name: &str, query_tokens: &[String], query_is_ascii: bool) -> bool {
	query_tokens
		.iter()
		.all(|tok| token_matches_text(tok, file_name, query_is_ascii))
}

fn classify_multi_term_prefilter(
	file_name: &str,
	relative_dir: Option<&str>,
	query_tokens: &[String],
	query_is_ascii: bool,
) -> PrefilterBucket {
	if passes_name_prefilter(file_name, query_tokens, query_is_ascii) {
		return PrefilterBucket::NameOnly;
	}

	let Some(dir) = relative_dir else {
		return PrefilterBucket::None;
	};

	if query_tokens.iter().all(|tok| {
		token_matches_text(tok, file_name, query_is_ascii)
			|| token_matches_text(tok, dir, query_is_ascii)
	}) {
		PrefilterBucket::WithDir
	} else {
		PrefilterBucket::None
	}
}

fn token_matches_text(lower_token: &str, text: &str, query_is_ascii: bool) -> bool {
	if query_is_ascii {
		// Always pass non-ASCII text when the query is ASCII so pinyin matching
		// in `ashley-core` can evaluate Han characters without dropping them here.
		if !text.is_ascii() {
			return true;
		}
		return is_ascii_subsequence_ignore_case(lower_token.as_bytes(), text.as_bytes());
	}

	is_subsequence_ignore_case(lower_token, text)
}

fn is_ascii_subsequence_ignore_case(lower_needle: &[u8], haystack: &[u8]) -> bool {
	let mut h_bytes = haystack.iter();
	for &n in lower_needle {
		if !h_bytes.any(|&h| h.to_ascii_lowercase() == n) {
			return false;
		}
	}
	true
}

fn is_subsequence_ignore_case(lower_needle: &str, haystack: &str) -> bool {
	let mut h_chars = haystack.chars().flat_map(char::to_lowercase);
	for n in lower_needle.chars() {
		if !h_chars.any(|h| h == n) {
			return false;
		}
	}
	true
}

fn dir_entry_metadata(entry: &std::fs::DirEntry, path: &Path) -> Option<std::fs::Metadata> {
	if entry.file_type().is_ok_and(|ft| ft.is_symlink()) {
		return std::fs::metadata(path)
			.ok()
			.or_else(|| entry.metadata().ok());
	}
	entry
		.metadata()
		.ok()
		.or_else(|| std::fs::metadata(path).ok())
}

fn walk_entry_metadata(entry: &ignore::DirEntry, path: &Path) -> Option<std::fs::Metadata> {
	if entry.file_type().is_some_and(|ft| ft.is_symlink()) {
		return std::fs::metadata(path)
			.ok()
			.or_else(|| entry.metadata().ok());
	}
	entry
		.metadata()
		.ok()
		.or_else(|| std::fs::metadata(path).ok())
}

pub(crate) fn path_to_record_with_home(
	path: &Path,
	file_name: &str,
	home_dir: Option<&Path>,
) -> IndexRecord {
	let metadata = std::fs::metadata(path).ok();
	path_to_record_with_metadata(path, file_name, home_dir, metadata)
}

pub(crate) fn path_to_record_without_stat(
	path: &Path,
	file_name: &str,
	home_dir: Option<&Path>,
	is_dir: bool,
) -> IndexRecord {
	let full_path = path.to_string_lossy().into_owned();
	let parent_display = path
		.parent()
		.map(|p| shorten_home_with(&p.to_string_lossy(), home_dir))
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
			size_bytes: None,
			modified_unix_secs: None,
		},
	}
}

fn path_to_record_with_metadata(
	path: &Path,
	file_name: &str,
	home_dir: Option<&Path>,
	metadata: Option<std::fs::Metadata>,
) -> IndexRecord {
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
		.map(|p| shorten_home_with(&p.to_string_lossy(), home_dir))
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

fn shorten_home_with(path: &str, home_dir: Option<&Path>) -> String {
	if let Some(home) = home_dir {
		return shorten_home_str(path, &home.to_string_lossy(), cfg!(windows));
	}
	path.to_owned()
}

fn shorten_home_str(path: &str, home: &str, windows: bool) -> String {
	if !windows {
		let home_trimmed = home.trim_end_matches('/');
		if !home_trimmed.is_empty()
			&& let Some(rest) = path.strip_prefix(home_trimmed)
			&& (rest.is_empty() || rest.starts_with('/'))
		{
			return if rest.is_empty() {
				"~".into()
			} else {
				format!("~{rest}")
			};
		}
		return path.to_owned();
	}

	let home_norm = normalize_separators(home, true);
	let home_trimmed = strip_trailing_sep(&home_norm, true);
	let is_root = home_trimmed.is_empty()
		|| home_trimmed == "\\"
		|| home_trimmed == "\\\\"
		|| (home_trimmed.len() == 3 && is_windows_drive_path(home_trimmed));
	if !is_root {
		let path_norm = normalize_separators(path, true);
		if let Some(rest) = path_norm.strip_prefix(home_trimmed)
			&& (rest.is_empty() || rest.starts_with('\\'))
		{
			return if rest.is_empty() {
				"~".into()
			} else {
				format!("~{rest}")
			};
		}
	}
	path.to_owned()
}

#[cfg(test)]
mod tests {
	use super::*;

	fn unique_temp_dir(label: &str) -> PathBuf {
		let nanos = std::time::SystemTime::now()
			.duration_since(UNIX_EPOCH)
			.map(|d| d.as_nanos())
			.unwrap_or(0);
		let dir = std::env::temp_dir().join(format!(
			"ashley-path-test-{label}-{}-{nanos}",
			std::process::id()
		));
		std::fs::create_dir_all(&dir).expect("create temp test dir");
		dir
	}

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

	#[test]
	fn prefilter_matches_filename_only_and_retains_non_ascii_for_pinyin() {
		let root = unique_temp_dir("prefilter");
		let parent = root.join("alpha_parent");
		std::fs::create_dir_all(&parent).unwrap();
		std::fs::write(parent.join("notes.txt"), "hi").unwrap();
		std::fs::write(parent.join("AlphaReport.md"), "hi").unwrap();
		std::fs::write(parent.join("设计文档.md"), "hi").unwrap();

		let results = search_files(&FileSearchRequest {
			query: "alp".into(),
			paths: vec![root.to_string_lossy().into_owned()],
			excluded_paths: Vec::new(),
			limit: 10,
		});
		let titles: Vec<&str> = results.iter().map(|r| r.title.as_str()).collect();
		assert!(titles.contains(&"AlphaReport.md"));
		assert!(titles.contains(&"alpha_parent"));
		// Non-ASCII filenames still pass ASCII queries for downstream pinyin matching.
		assert!(titles.contains(&"设计文档.md"));
		// Files matching only via a parent directory name are excluded.
		assert!(!titles.contains(&"notes.txt"));

		// Multi-term queries allow combining parent directory and filename terms.
		let multi = search_files(&FileSearchRequest {
			query: "alpha notes".into(),
			paths: vec![root.to_string_lossy().into_owned()],
			excluded_paths: Vec::new(),
			limit: 10,
		});
		let multi_titles: Vec<&str> = multi.iter().map(|r| r.title.as_str()).collect();
		assert!(multi_titles.contains(&"notes.txt"));
		assert!(!multi_titles.contains(&"AlphaReport.md"));

		let _ = std::fs::remove_dir_all(&root);
	}

	#[test]
	fn multi_term_dir_matches_do_not_starve_filename_matches() {
		let root = unique_temp_dir("bucket");
		let crowded = root.join("aa_2026_reports");
		let target_dir = root.join("zz_downloads");
		std::fs::create_dir_all(&crowded).unwrap();
		std::fs::create_dir_all(&target_dir).unwrap();

		// Create more directory-only matches than the secondary path bucket cap.
		for i in 0..150 {
			std::fs::write(crowded.join(format!("item_{i:03}.txt")), "hi").unwrap();
		}
		std::fs::write(target_dir.join("2026_report.pdf"), "hi").unwrap();

		let results = search_files(&FileSearchRequest {
			query: "2026 report".into(),
			paths: vec![root.to_string_lossy().into_owned()],
			excluded_paths: Vec::new(),
			limit: 10,
		});
		assert!(
			results.iter().any(|r| r.title == "2026_report.pdf"),
			"filename match must not be starved by directory-assisted matches"
		);

		let _ = std::fs::remove_dir_all(&root);
	}

	#[test]
	fn matches_existing_dir_file_symlink_and_prefix() {
		let root = unique_temp_dir("match");
		let projects = root.join("Projects");
		let hidden_dir = root.join(".config");
		let notes = root.join("notes.txt");
		let readme = projects.join("README.md");
		let hidden_file = root.join(".zshrc");
		std::fs::create_dir_all(&projects).unwrap();
		std::fs::create_dir_all(&hidden_dir).unwrap();
		std::fs::write(&notes, "hello").unwrap();
		std::fs::write(&readme, "# ashley").unwrap();
		std::fs::write(&hidden_file, "export FOO=1").unwrap();

		#[cfg(unix)]
		{
			std::os::unix::fs::symlink(&projects, root.join("proj_link")).unwrap();
			std::os::unix::fs::symlink(&notes, root.join("notes_link")).unwrap();
			std::os::unix::fs::symlink(root.join("missing_target"), root.join("broken_link")).unwrap();
		}

		// `~` lists home directory contents with non-hidden dirs first, then files, then hidden items.
		let home_res = match_file_path_with_home("~", 50, Some(&root));
		assert_eq!(home_res.kind, FilePathMatchKind::Directory);
		let titles: Vec<&str> = home_res.items.iter().map(|r| r.title.as_str()).collect();
		#[cfg(unix)]
		{
			assert_eq!(titles[0], "proj_link");
			assert_eq!(titles[1], "Projects");
		}
		#[cfg(not(unix))]
		assert_eq!(titles[0], "Projects");
		let notes_pos = titles.iter().position(|&t| t == "notes.txt").unwrap();
		let config_pos = titles.iter().position(|&t| t == ".config").unwrap();
		let zshrc_pos = titles.iter().position(|&t| t == ".zshrc").unwrap();
		assert!(notes_pos < config_pos);
		assert!(config_pos < zshrc_pos);

		// Symlink pointing to directory lists the linked directory's contents.
		#[cfg(unix)]
		{
			let link_res = match_file_path_with_home("~/proj_link", 50, Some(&root));
			assert_eq!(link_res.kind, FilePathMatchKind::Directory);
			assert_eq!(link_res.items.len(), 1);
			assert_eq!(link_res.items[0].title, "README.md");

			// Symlink pointing to a file shows only the symlink itself.
			let file_link_res = match_file_path_with_home("~/notes_link", 50, Some(&root));
			assert_eq!(file_link_res.kind, FilePathMatchKind::File);
			assert_eq!(file_link_res.items.len(), 1);
			assert_eq!(file_link_res.items[0].title, "notes_link");

			// Broken symlink shows only itself.
			let broken_res = match_file_path_with_home("~/broken_link", 50, Some(&root));
			assert_eq!(broken_res.kind, FilePathMatchKind::File);
			assert_eq!(broken_res.items.len(), 1);
			assert_eq!(broken_res.items[0].title, "broken_link");
		}

		// Existing file shows only that file itself and shortens nested home subtitles.
		let file_res = match_file_path_with_home("~/notes.txt", 50, Some(&root));
		assert_eq!(file_res.kind, FilePathMatchKind::File);
		assert_eq!(file_res.items.len(), 1);
		assert_eq!(file_res.items[0].title, "notes.txt");
		assert_eq!(file_res.items[0].subtitle.as_deref(), Some("~"));

		let nested_res = match_file_path_with_home("~/Projects/README.md", 50, Some(&root));
		assert_eq!(nested_res.kind, FilePathMatchKind::File);
		assert_eq!(
			nested_res.items[0].subtitle.as_deref(),
			Some(if cfg!(windows) {
				"~\\Projects"
			} else {
				"~/Projects"
			})
		);

		// Nonexistent path uses case-insensitive prefix matching.
		let prefix_res = match_file_path_with_home("~/pro", 50, Some(&root));
		assert_eq!(
			prefix_res.kind,
			FilePathMatchKind::Prefix {
				prefix: "pro".into()
			}
		);
		let prefix_titles: Vec<&str> = prefix_res.items.iter().map(|r| r.title.as_str()).collect();
		assert!(prefix_titles.contains(&"Projects"));
		#[cfg(unix)]
		assert!(prefix_titles.contains(&"proj_link"));

		// Trailing `/.` prefix-matches dotfiles in the parent directory.
		let dot_res = match_file_path_with_home("~/.", 50, Some(&root));
		assert_eq!(
			dot_res.kind,
			FilePathMatchKind::Prefix { prefix: ".".into() }
		);
		let dot_titles: Vec<&str> = dot_res.items.iter().map(|r| r.title.as_str()).collect();
		assert_eq!(dot_titles, vec![".config", ".zshrc"]);

		// Nonexistent directory with trailing slash returns NotFound.
		let missing_dir = match_file_path_with_home("~/does_not_exist/", 50, Some(&root));
		assert_eq!(missing_dir.kind, FilePathMatchKind::NotFound);
		assert!(missing_dir.items.is_empty());

		// Absolute path matching works without requiring `~`.
		let abs_query = format!("{}/not", root.to_string_lossy());
		let abs_res = match_file_path_with_home(&abs_query, 50, Some(&root));
		assert_eq!(
			abs_res.kind,
			FilePathMatchKind::Prefix {
				prefix: "not".into()
			}
		);
		assert!(abs_res.items.iter().any(|r| r.title == "notes.txt"));

		let _ = std::fs::remove_dir_all(&root);
	}

	#[test]
	fn resolves_and_shortens_windows_drive_unc_and_tilde_paths() {
		// Forward-slash and backslash `~` queries against a Windows home directory.
		let (resolved, ends_sep, dot) =
			resolve_query_path("~/pro", Some("C:\\Users\\dev"), true).unwrap();
		assert_eq!(resolved, "C:\\Users\\dev\\pro");
		assert!(!ends_sep);
		assert!(!dot);
		assert_eq!(
			split_parent_and_prefix(&resolved, true),
			Some(("C:\\Users\\dev", "pro"))
		);

		let (dot_resolved, _, dot_flag) =
			resolve_query_path("~/.", Some("C:/Users/dev/"), true).unwrap();
		assert!(dot_flag);
		assert_eq!(
			split_parent_and_prefix(&dot_resolved, true),
			Some(("C:\\Users\\dev", "."))
		);

		let (bs_dot, _, bs_dot_flag) =
			resolve_query_path("~\\.", Some("C:\\Users\\dev"), true).unwrap();
		assert!(bs_dot_flag);
		assert_eq!(
			split_parent_and_prefix(&bs_dot, true),
			Some(("C:\\Users\\dev", "."))
		);

		// Drive-root queries preserve the trailing backslash on `C:\`.
		let (drive_prefix, _, _) = resolve_query_path("C:/pro", None, true).unwrap();
		assert_eq!(drive_prefix, "C:\\pro");
		assert_eq!(
			split_parent_and_prefix(&drive_prefix, true),
			Some(("C:\\", "pro"))
		);
		assert_eq!(strip_trailing_sep("C:\\", true), "C:\\");

		let (drive_dot, _, drive_dot_flag) = resolve_query_path("C:\\.", None, true).unwrap();
		assert!(drive_dot_flag);
		assert_eq!(
			split_parent_and_prefix(&drive_dot, true),
			Some(("C:\\", "."))
		);

		// UNC paths keep their leading `\\` prefix.
		let (unc_resolved, _, _) =
			resolve_query_path("\\\\server\\share//docs/rep", None, true).unwrap();
		assert_eq!(unc_resolved, "\\\\server\\share\\docs\\rep");
		assert_eq!(
			split_parent_and_prefix(&unc_resolved, true),
			Some(("\\\\server\\share\\docs", "rep"))
		);
		assert_eq!(split_parent_and_prefix("\\\\server", true), None);

		// Home-directory shortening handles mixed separators and avoids shortening drive roots.
		assert_eq!(
			shorten_home_str("C:\\Users\\dev\\Projects", "C:/Users/dev/", true),
			"~\\Projects"
		);
		assert_eq!(
			shorten_home_str("C:\\Users\\dev", "C:\\Users\\dev", true),
			"~"
		);
		assert_eq!(
			shorten_home_str("C:\\Users\\developer", "C:\\Users\\dev", true),
			"C:\\Users\\developer"
		);
		assert_eq!(
			shorten_home_str("C:\\Projects", "C:\\", true),
			"C:\\Projects"
		);
	}
}
