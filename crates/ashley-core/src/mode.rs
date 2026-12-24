//! Prefix-triggered launcher modes.
//!
//! Modes such as default search, file search (`f` + Space), and dictionary
//! lookup (`d` + Space) control query parsing, active providers, placeholder
//! copy, and whether the split detail pane is shown.

/// Active interaction mode of the launcher.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ModeId {
	/// Unified search across applications, open windows, and built-in commands.
	#[default]
	Default,
	/// Scoped file search triggered by the configured file prefix (default `"f"`) + Space.
	FileSearch,
	/// Offline dictionary lookup triggered by the configured prefix (default `"d"`) + Space.
	Dictionary,
}

/// Declarative metadata describing a launcher mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModeSpec {
	/// Mode identifier.
	pub id: ModeId,
	/// Optional pill label shown beside the query input (absent in [`ModeId::Default`]).
	pub pill: Option<String>,
	/// Placeholder text shown when the query field is empty.
	pub placeholder: String,
	/// Whether this mode enables the horizontal split detail pane when an item is selected.
	pub enables_split_detail: bool,
}

impl ModeId {
	/// Returns the UI presentation metadata for this mode.
	pub fn spec(self) -> ModeSpec {
		match self {
			Self::Default => ModeSpec {
				id: Self::Default,
				pill: None,
				placeholder: "Search apps, windows, and commands…".into(),
				enables_split_detail: false,
			},
			Self::FileSearch => ModeSpec {
				id: Self::FileSearch,
				pill: Some("Files".into()),
				placeholder: "Search files and folders…".into(),
				enables_split_detail: true,
			},
			Self::Dictionary => ModeSpec {
				id: Self::Dictionary,
				pill: Some("Dictionary".into()),
				placeholder: "Look up a word or phrase…".into(),
				enables_split_detail: true,
			},
		}
	}
}

/// Checks whether `raw_query` starts with a configured mode prefix followed by an ASCII space
/// while in [`ModeId::Default`].
///
/// Returns `(target_mode, remainder)` when a prefix matches.
pub fn parse_prefix<'a>(
	raw_query: &'a str,
	file_prefix: &str,
	dictionary_prefix: &str,
) -> Option<(ModeId, &'a str)> {
	if let Some(rest) = strip_mode_prefix(raw_query, file_prefix) {
		return Some((ModeId::FileSearch, rest));
	}
	if let Some(rest) = strip_mode_prefix(raw_query, dictionary_prefix) {
		return Some((ModeId::Dictionary, rest));
	}
	None
}

fn strip_mode_prefix<'a>(raw_query: &'a str, prefix: &str) -> Option<&'a str> {
	if prefix.is_empty() || prefix.chars().any(char::is_whitespace) {
		return None;
	}
	raw_query.strip_prefix(prefix)?.strip_prefix(' ')
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn parses_configured_mode_prefixes() {
		assert_eq!(parse_prefix("f ", "f", "d"), Some((ModeId::FileSearch, "")));
		assert_eq!(
			parse_prefix("f readme", "f", "d"),
			Some((ModeId::FileSearch, "readme"))
		);
		assert_eq!(
			parse_prefix("d serendipity", "f", "d"),
			Some((ModeId::Dictionary, "serendipity"))
		);
		assert_eq!(parse_prefix("f", "f", "d"), None);
		assert_eq!(parse_prefix("finder", "f", "d"), None);
		assert_eq!(
			parse_prefix("? hello", "?", "d"),
			Some((ModeId::FileSearch, "hello"))
		);
	}
}
