//! Platform-agnostic dictionary provider trait.
//!
//! Implementations supply synchronous or cancellable lookups against local
//! offline lexicons or OS dictionary services without leaking platform types.

use std::fmt;

use crate::entry::DictEntry;

/// Default maximum number of entries returned by a dictionary lookup.
pub const DEFAULT_LOOKUP_LIMIT: usize = 10;

/// Parameters for a dictionary lookup query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LookupRequest {
	/// Raw user query text (trimmed by providers as appropriate).
	pub query: String,
	/// Upper bound on returned entries.
	pub limit: usize,
}

impl LookupRequest {
	/// Creates a lookup request using [`DEFAULT_LOOKUP_LIMIT`].
	pub fn new(query: impl Into<String>) -> Self {
		Self {
			query: query.into(),
			limit: DEFAULT_LOOKUP_LIMIT,
		}
	}

	/// Creates a lookup request with an explicit result limit.
	pub fn with_limit(query: impl Into<String>, limit: usize) -> Self {
		Self {
			query: query.into(),
			limit,
		}
	}
}

/// Errors that a [`DictionaryProvider`] can report during lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LookupError {
	/// The provider is not ready or its underlying lexicon/service is unavailable.
	Unavailable(String),
	/// The provider failed while querying its backend.
	Backend(String),
	/// The lookup was cancelled before completion.
	Cancelled,
}

impl fmt::Display for LookupError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::Unavailable(msg) => write!(f, "dictionary unavailable: {msg}"),
			Self::Backend(msg) => write!(f, "dictionary lookup failed: {msg}"),
			Self::Cancelled => f.write_str("dictionary lookup cancelled"),
		}
	}
}

impl std::error::Error for LookupError {}

/// Source of structured [`DictEntry`] records.
pub trait DictionaryProvider: Send + Sync {
	/// Stable machine identifier for configuration and diagnostics.
	fn id(&self) -> &str;

	/// Human-readable provider name shown in settings and attribution.
	fn display_name(&self) -> &str;

	/// Looks up entries matching `request`.
	///
	/// Empty queries or misses return `Ok(Vec::new())` rather than an error.
	fn lookup(&self, request: &LookupRequest) -> Result<Vec<DictEntry>, LookupError>;
}

/// Queries multiple providers in priority order and merges their results.
pub struct CompositeDictionaryProvider {
	id: String,
	display_name: String,
	providers: Vec<Box<dyn DictionaryProvider>>,
}

impl CompositeDictionaryProvider {
	/// Creates an empty composite provider.
	pub fn new(id: impl Into<String>, display_name: impl Into<String>) -> Self {
		Self {
			id: id.into(),
			display_name: display_name.into(),
			providers: Vec::new(),
		}
	}

	/// Appends a provider at lower priority than previously added ones.
	pub fn push(&mut self, provider: Box<dyn DictionaryProvider>) {
		self.providers.push(provider);
	}
}

impl DictionaryProvider for CompositeDictionaryProvider {
	fn id(&self) -> &str {
		&self.id
	}

	fn display_name(&self) -> &str {
		&self.display_name
	}

	fn lookup(&self, request: &LookupRequest) -> Result<Vec<DictEntry>, LookupError> {
		if request.limit == 0 || request.query.trim().is_empty() {
			return Ok(Vec::new());
		}

		let mut collected = Vec::new();
		let mut last_err = None;
		let mut any_succeeded = false;

		for provider in &self.providers {
			let remaining = request.limit.saturating_sub(collected.len());
			if remaining == 0 {
				break;
			}

			let sub_request = LookupRequest::with_limit(request.query.clone(), remaining);
			match provider.lookup(&sub_request) {
				Ok(entries) => {
					any_succeeded = true;
					for entry in entries {
						if collected.len() >= request.limit {
							break;
						}
						collected.push(entry);
					}
				}
				Err(LookupError::Cancelled) => return Err(LookupError::Cancelled),
				Err(err) => last_err = Some(err),
			}
		}

		if any_succeeded || self.providers.is_empty() {
			Ok(collected)
		} else {
			Err(last_err.unwrap_or_else(|| LookupError::Unavailable("no providers available".into())))
		}
	}
}

/// In-memory dictionary provider intended for tests and small bundled lexicons.
#[derive(Debug, Clone)]
pub struct InMemoryDictionary {
	id: String,
	display_name: String,
	entries: Vec<DictEntry>,
}

impl InMemoryDictionary {
	/// Creates an in-memory provider seeded with `entries`.
	pub fn new(
		id: impl Into<String>,
		display_name: impl Into<String>,
		entries: Vec<DictEntry>,
	) -> Self {
		Self {
			id: id.into(),
			display_name: display_name.into(),
			entries,
		}
	}
}

impl DictionaryProvider for InMemoryDictionary {
	fn id(&self) -> &str {
		&self.id
	}

	fn display_name(&self) -> &str {
		&self.display_name
	}

	fn lookup(&self, request: &LookupRequest) -> Result<Vec<DictEntry>, LookupError> {
		let needle = request.query.trim().to_lowercase();
		if needle.is_empty() || request.limit == 0 {
			return Ok(Vec::new());
		}

		let mut exact = Vec::new();
		let mut prefix = Vec::new();

		for entry in &self.entries {
			let head = entry.headword.to_lowercase();
			if head == needle {
				exact.push(entry.clone());
			} else if head.starts_with(&needle) {
				prefix.push(entry.clone());
			}
		}

		exact.extend(prefix);
		exact.truncate(request.limit);
		Ok(exact)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	struct FailingProvider;

	impl DictionaryProvider for FailingProvider {
		fn id(&self) -> &str {
			"failing"
		}

		fn display_name(&self) -> &str {
			"Failing"
		}

		fn lookup(&self, _request: &LookupRequest) -> Result<Vec<DictEntry>, LookupError> {
			Err(LookupError::Unavailable("offline".into()))
		}
	}

	#[test]
	fn in_memory_ranks_exact_before_prefix() {
		let dict = InMemoryDictionary::new(
			"mem",
			"Memory",
			vec![
				DictEntry::plain("application", "A software program.", Some("mem")),
				DictEntry::plain("app", "Short for application.", Some("mem")),
				DictEntry::plain("banana", "A yellow fruit.", Some("mem")),
			],
		);

		let results = dict.lookup(&LookupRequest::new("app")).unwrap();
		let words: Vec<&str> = results.iter().map(|e| e.headword.as_str()).collect();
		assert_eq!(words, vec!["app", "application"]);
	}

	#[test]
	fn composite_skips_unavailable_provider_and_respects_limit() {
		let mut composite = CompositeDictionaryProvider::new("all", "All");
		composite.push(Box::new(FailingProvider));
		composite.push(Box::new(InMemoryDictionary::new(
			"mem",
			"Memory",
			vec![
				DictEntry::plain("run", "Move swiftly.", Some("mem")),
				DictEntry::plain("runner", "One who runs.", Some("mem")),
			],
		)));

		let results = composite
			.lookup(&LookupRequest::with_limit("run", 1))
			.unwrap();
		assert_eq!(results.len(), 1);
		assert_eq!(results[0].headword, "run");
	}

	#[test]
	fn composite_errors_only_when_every_provider_fails() {
		let mut composite = CompositeDictionaryProvider::new("all", "All");
		composite.push(Box::new(FailingProvider));
		let err = composite.lookup(&LookupRequest::new("run")).unwrap_err();
		assert_eq!(err, LookupError::Unavailable("offline".into()));
	}
}
