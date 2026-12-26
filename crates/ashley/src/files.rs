use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use ashley_core::{FilePathMatchKind, IndexRecord, ItemKind, ItemPayload};
use ashley_match::{MatchConfig, MatchProfile, Matcher};
use ignore::WalkBuilder;

const MAX_WALK_DEPTH: usize = 6;
const MAX_VISITED_ENTRIES: usize = 25_000;

/// Result of resolving a direct filesystem path query (`~...` or `/...`).
pub(crate) struct FilePathMatchResult {
	pub(crate) kind: FilePathMatchKind,
	pub(crate) home_dir: Option<String>,
	pub(crate) items: Vec<IndexRecord>,
}

/// Resolves a direct filesystem path query (`~...` or `/...`) for `f ` mode.
pub(crate) fn match_file_path(query: &str, limit: usize) -> FilePathMatchResult {
	let home = current_home_dir();
	match_file_path_with_home(query, limit, home.as_deref())
}

fn match_file_path_with_home(
	query: &str,
	limit: usize,
	home_dir: Option<&Path>,
) -> FilePathMatchResult {
	let home_dir_str = home_dir.map(|p| p.to_string_lossy().into_owned());
	let not_found = || FilePathMatchResult {
		kind: FilePathMatchKind::NotFound,
		home_dir: home_dir_str.clone(),
		items: Vec::new(),
	};

	if limit == 0 {
		return not_found();
	}

	let (resolved, ends_with_slash, dot_prefix) = if query == "~" {
		let Some(home) = home_dir else {
			return not_found();
		};
		(collapse_slashes(&home.to_string_lossy()), false, false)
	} else if let Some(rest) = query.strip_prefix("~/") {
		let Some(home) = home_dir else {
			return not_found();
		};
		let clean_rest = rest.trim_start_matches('/');
		let joined = if clean_rest.is_empty() {
			home.to_path_buf()
		} else {
			home.join(clean_rest)
		};
		(
			collapse_slashes(&joined.to_string_lossy()),
			query.ends_with('/'),
			query.ends_with("/."),
		)
	} else if query.starts_with('/') {
		(
			collapse_slashes(query),
			query.ends_with('/'),
			query.ends_with("/."),
		)
	} else {
		return not_found();
	};

	if dot_prefix {
		let parent_str = resolved.strip_suffix("/.").unwrap_or("/");
		let parent = if parent_str.is_empty() {
			Path::new("/")
		} else {
			Path::new(parent_str)
		};
		return prefix_match_in_dir(parent, ".", limit, home_dir, home_dir_str);
	}

	let path = Path::new(&resolved);
	match fs::metadata(path) {
		Ok(meta) if meta.is_dir() => {
			let dir_str = strip_trailing_slash(&resolved);
			let items = list_directory_entries(Path::new(dir_str), limit, home_dir);
			return FilePathMatchResult {
				kind: FilePathMatchKind::Directory,
				home_dir: home_dir_str,
				items,
			};
		}
		Ok(_) => {
			let file_str = strip_trailing_slash(&resolved);
			let file_path = Path::new(file_str);
			if let Some(name) = file_path.file_name().and_then(|n| n.to_str()) {
				return FilePathMatchResult {
					kind: FilePathMatchKind::File,
					home_dir: home_dir_str,
					items: vec![path_to_record(file_path, name, home_dir)],
				};
			}
			return not_found();
		}
		Err(_) => {
			if !ends_with_slash
				&& fs::symlink_metadata(path).is_ok()
				&& let Some(name) = path.file_name().and_then(|n| n.to_str())
			{
				return FilePathMatchResult {
					kind: FilePathMatchKind::File,
					home_dir: home_dir_str,
					items: vec![path_to_record(path, name, home_dir)],
				};
			}
		}
	}

	if ends_with_slash {
		return not_found();
	}

	let Some(slash_idx) = resolved.rfind('/') else {
		return not_found();
	};
	let parent_str = if slash_idx == 0 {
		"/"
	} else {
		&resolved[..slash_idx]
	};
	let prefix = &resolved[slash_idx + 1..];
	if prefix.is_empty() {
		return not_found();
	}

	prefix_match_in_dir(Path::new(parent_str), prefix, limit, home_dir, home_dir_str)
}

/// Runs a bounded cross-platform file search across `paths`, skipping `excluded_paths`.
pub(crate) fn search_files(
	query: &str,
	paths: &[String],
	excluded_paths: &[String],
	match_config: MatchConfig,
	limit: usize,
) -> Vec<IndexRecord> {
	let trimmed = query.trim();
	if trimmed.is_empty() || limit == 0 {
		return Vec::new();
	}

	let home = current_home_dir();
	let roots = resolve_search_roots(paths, home.as_deref());
	if roots.is_empty() {
		return Vec::new();
	}

	let excluded_names: HashSet<String> = excluded_paths
		.iter()
		.map(|s| s.trim().trim_matches('/').to_owned())
		.filter(|s| !s.is_empty())
		.collect();

	let mut matcher = Matcher::new(MatchConfig {
		profile: MatchProfile::Path,
		fuzzy_pinyin: match_config.fuzzy_pinyin,
	});
	let mut seen_paths = HashSet::new();
	let mut scored: Vec<(u32, IndexRecord)> = Vec::new();
	let mut visited = 0usize;

	let mut builder = WalkBuilder::new(&roots[0]);
	for extra in roots.iter().skip(1) {
		builder.add(extra);
	}
	builder
		.max_depth(Some(MAX_WALK_DEPTH))
		.hidden(true)
		.git_ignore(true)
		.git_global(true)
		.git_exclude(true)
		.filter_entry(move |entry| {
			if entry.depth() == 0 {
				return true;
			}
			entry
				.file_name()
				.to_str()
				.is_none_or(|name| !excluded_names.contains(name))
		});

	for entry in builder.build().flatten() {
		if entry.depth() == 0 {
			continue;
		}
		visited += 1;
		if visited > MAX_VISITED_ENTRIES {
			break;
		}
		let path = entry.path();
		let Some(name) = entry.file_name().to_str() else {
			continue;
		};
		if !ascii_prefilter(trimmed, name) {
			continue;
		}
		let Some(matched) = matcher.match_text(trimmed, name) else {
			continue;
		};
		let path_key = path.to_string_lossy().into_owned();
		if !seen_paths.insert(path_key) {
			continue;
		}

		scored.push((matched.score, path_to_record(path, name, home.as_deref())));
	}

	scored.sort_by(|(score_a, rec_a), (score_b, rec_b)| {
		score_b
			.cmp(score_a)
			.then_with(|| rec_a.title.len().cmp(&rec_b.title.len()))
			.then_with(|| rec_a.title.cmp(&rec_b.title))
	});
	scored.truncate(limit);
	scored.into_iter().map(|(_, rec)| rec).collect()
}

fn list_directory_entries(dir: &Path, limit: usize, home_dir: Option<&Path>) -> Vec<IndexRecord> {
	let Ok(read_dir) = fs::read_dir(dir) else {
		return Vec::new();
	};
	let mut items: Vec<IndexRecord> = read_dir
		.flatten()
		.filter_map(|entry| {
			let path = entry.path();
			let name = entry.file_name();
			let name = name.to_str()?;
			Some(path_to_record(&path, name, home_dir))
		})
		.collect();
	items.sort_by(compare_path_records);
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
	let Ok(meta) = fs::metadata(parent) else {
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

	let lower_prefix = prefix.to_lowercase();
	let Ok(read_dir) = fs::read_dir(parent) else {
		return FilePathMatchResult {
			kind: FilePathMatchKind::Prefix {
				prefix: prefix.to_owned(),
			},
			home_dir: home_dir_str,
			items: Vec::new(),
		};
	};

	let mut items: Vec<IndexRecord> = read_dir
		.flatten()
		.filter_map(|entry| {
			let name = entry.file_name();
			let name = name.to_str()?;
			if !name.to_lowercase().starts_with(&lower_prefix) {
				return None;
			}
			Some(path_to_record(&entry.path(), name, home_dir))
		})
		.collect();
	items.sort_by(compare_path_records);
	items.truncate(limit);

	FilePathMatchResult {
		kind: FilePathMatchKind::Prefix {
			prefix: prefix.to_owned(),
		},
		home_dir: home_dir_str,
		items,
	}
}

fn path_to_record(path: &Path, name: &str, home_dir: Option<&Path>) -> IndexRecord {
	let meta = fs::metadata(path)
		.or_else(|_| fs::symlink_metadata(path))
		.ok();
	let is_dir = meta.as_ref().is_some_and(fs::Metadata::is_dir);
	let size_bytes = meta.as_ref().and_then(|m| (!m.is_dir()).then_some(m.len()));
	let modified_unix_secs = meta.as_ref().and_then(|m| {
		m.modified()
			.ok()
			.and_then(|t| t.duration_since(UNIX_EPOCH).ok())
			.and_then(|d| i64::try_from(d.as_secs()).ok())
	});

	let full_path = path.to_string_lossy().into_owned();
	let subtitle = path
		.parent()
		.map(|parent| format_display_path(parent, home_dir));

	IndexRecord {
		id: format!("file:{full_path}"),
		kind: ItemKind::File,
		title: name.to_owned(),
		subtitle,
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

fn compare_path_records(a: &IndexRecord, b: &IndexRecord) -> std::cmp::Ordering {
	let a_dir = matches!(a.payload, ItemPayload::File { is_dir: true, .. });
	let b_dir = matches!(b.payload, ItemPayload::File { is_dir: true, .. });
	let a_hidden = a.title.starts_with('.');
	let b_hidden = b.title.starts_with('.');

	b_dir
		.cmp(&a_dir)
		.then_with(|| a_hidden.cmp(&b_hidden))
		.then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
		.then_with(|| a.title.cmp(&b.title))
}

fn resolve_search_roots(paths: &[String], home: Option<&Path>) -> Vec<PathBuf> {
	let mut roots = Vec::new();
	for raw in paths {
		let trimmed = raw.trim();
		if trimmed.is_empty() {
			continue;
		}
		let expanded = if trimmed == "~" {
			home.map(Path::to_path_buf)
		} else if let Some(rest) = trimmed.strip_prefix("~/") {
			home.map(|h| h.join(rest))
		} else {
			Some(PathBuf::from(trimmed))
		};
		if let Some(path) = expanded
			&& path.exists()
		{
			roots.push(path);
		}
	}
	if roots.is_empty()
		&& let Ok(cwd) = std::env::current_dir()
	{
		roots.push(cwd);
	}
	roots
}

/// Fast prefilter skipping obviously non-matching pure-ASCII candidates before scoring.
///
/// Non-ASCII names are always retained so Mandarin pinyin matching can evaluate them.
fn ascii_prefilter(query: &str, name: &str) -> bool {
	if !name.is_ascii() || !query.is_ascii() {
		return true;
	}
	let mut chars = name.bytes().map(|b| b.to_ascii_lowercase());
	for q in query.bytes().filter(|b| !b.is_ascii_whitespace()) {
		let target = q.to_ascii_lowercase();
		if !chars.any(|c| c == target) {
			return false;
		}
	}
	true
}

fn format_display_path(path: &Path, home_dir: Option<&Path>) -> String {
	if let Some(home) = home_dir
		&& let Ok(stripped) = path.strip_prefix(home)
	{
		if stripped.as_os_str().is_empty() {
			return "~".to_owned();
		}
		return format!("~/{}", stripped.to_string_lossy());
	}
	path.to_string_lossy().into_owned()
}

fn current_home_dir() -> Option<PathBuf> {
	#[cfg(windows)]
	{
		std::env::var_os("USERPROFILE")
			.or_else(|| std::env::var_os("HOME"))
			.map(PathBuf::from)
	}
	#[cfg(not(windows))]
	{
		std::env::var_os("HOME").map(PathBuf::from)
	}
}

fn collapse_slashes(input: &str) -> String {
	let mut out = String::with_capacity(input.len());
	let mut prev_slash = false;
	for ch in input.chars() {
		if ch == '/' {
			if !prev_slash {
				out.push(ch);
			}
			prev_slash = true;
		} else {
			out.push(ch);
			prev_slash = false;
		}
	}
	out
}

fn strip_trailing_slash(input: &str) -> &str {
	if input == "/" {
		"/"
	} else {
		input.trim_end_matches('/')
	}
}

#[cfg(test)]
mod tests {
	use std::sync::atomic::{AtomicU64, Ordering};

	use super::*;

	static DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

	fn unique_dir(name: &str) -> PathBuf {
		let seq = DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
		let dir = std::env::temp_dir().join(format!(
			"ashley-cli-files-{name}-{}-{seq}",
			std::process::id()
		));
		fs::create_dir_all(&dir).unwrap();
		dir
	}

	#[test]
	fn matches_directories_files_and_prefixes() {
		let dir = unique_dir("path-match");
		fs::write(dir.join("notes.txt"), "hi").unwrap();
		fs::write(dir.join("设计文档.md"), "hi").unwrap();
		fs::create_dir_all(dir.join("sub")).unwrap();

		let dir_query = dir.to_string_lossy().into_owned();
		let listed = match_file_path_with_home(&dir_query, 10, Some(&dir));
		assert_eq!(listed.kind, FilePathMatchKind::Directory);
		assert_eq!(listed.items.len(), 3);
		assert_eq!(listed.items[0].title, "sub");

		let prefix_query = format!("{}/no", dir.display());
		let prefixed = match_file_path_with_home(&prefix_query, 10, Some(&dir));
		assert_eq!(
			prefixed.kind,
			FilePathMatchKind::Prefix {
				prefix: "no".into()
			}
		);
		assert_eq!(prefixed.items.len(), 1);
		assert_eq!(prefixed.items[0].title, "notes.txt");

		let _ = fs::remove_dir_all(&dir);
	}

	#[test]
	fn searches_files_with_bilingual_pinyin_and_exclusions() {
		let dir = unique_dir("search");
		fs::write(dir.join("设计文档.md"), "doc").unwrap();
		fs::create_dir_all(dir.join("ignored_dir")).unwrap();
		fs::write(dir.join("ignored_dir/设计稿.md"), "skip").unwrap();

		let results = search_files(
			"sjwd",
			&[dir.to_string_lossy().into_owned()],
			&["ignored_dir".into()],
			MatchConfig::default(),
			10,
		);
		assert_eq!(results.len(), 1);
		assert_eq!(results[0].title, "设计文档.md");

		let _ = fs::remove_dir_all(&dir);
	}
}
