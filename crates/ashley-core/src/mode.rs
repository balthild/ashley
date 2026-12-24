//! Prefix-triggered launcher modes.
//!
//! Modes such as default search, window switching (`w` + Space), file search
//! (`f` + Space), dictionary lookup (`d` + Space), and disk ejection
//! (`e` + Space) control query parsing, active providers, placeholder copy,
//! and whether the split detail pane is shown.

/// Active interaction mode of the launcher.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ModeId {
	/// Unified search across applications and built-in commands (with open windows on empty input).
	#[default]
	Default,
	/// Open window switcher triggered by the configured window prefix (default `"w"`) + Space.
	Windows,
	/// Scoped file search triggered by the configured file prefix (default `"f"`) + Space.
	FileSearch,
	/// Offline dictionary lookup triggered by the configured prefix (default `"d"`) + Space.
	Dictionary,
	/// Removable disk ejection triggered by the configured prefix (default `"e"`) + Space.
	Eject,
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
	/// Whether result rows display trailing category badges (omitted in single-kind modes).
	pub show_row_badges: bool,
	/// Whether result rows display leading icons (omitted when every item shares the same icon).
	pub show_row_icons: bool,
}

impl ModeId {
	/// Returns the UI presentation metadata for this mode.
	pub fn spec(self) -> ModeSpec {
		match self {
			Self::Default => ModeSpec {
				id: Self::Default,
				pill: None,
				placeholder: "Search apps and commands…".into(),
				enables_split_detail: false,
				show_row_badges: true,
				show_row_icons: true,
			},
			Self::Windows => ModeSpec {
				id: Self::Windows,
				pill: Some("Windows".into()),
				placeholder: "Search open windows…".into(),
				enables_split_detail: false,
				show_row_badges: false,
				show_row_icons: true,
			},
			Self::FileSearch => ModeSpec {
				id: Self::FileSearch,
				pill: Some("Files".into()),
				placeholder: "Search files and folders…".into(),
				enables_split_detail: true,
				show_row_badges: false,
				show_row_icons: true,
			},
			Self::Dictionary => ModeSpec {
				id: Self::Dictionary,
				pill: Some("Dictionary".into()),
				placeholder: "Look up a word or phrase…".into(),
				enables_split_detail: true,
				show_row_badges: false,
				show_row_icons: false,
			},
			Self::Eject => ModeSpec {
				id: Self::Eject,
				pill: Some("Eject".into()),
				placeholder: "Search ejectable disks…".into(),
				enables_split_detail: false,
				show_row_badges: false,
				show_row_icons: true,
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
	window_prefix: &str,
	file_prefix: &str,
	dictionary_prefix: &str,
	eject_prefix: &str,
) -> Option<(ModeId, &'a str)> {
	if let Some(rest) = strip_mode_prefix(raw_query, window_prefix) {
		return Some((ModeId::Windows, rest));
	}
	if let Some(rest) = strip_mode_prefix(raw_query, file_prefix) {
		return Some((ModeId::FileSearch, rest));
	}
	if let Some(rest) = strip_mode_prefix(raw_query, dictionary_prefix) {
		return Some((ModeId::Dictionary, rest));
	}
	if let Some(rest) = strip_mode_prefix(raw_query, eject_prefix) {
		return Some((ModeId::Eject, rest));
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
		assert_eq!(
			parse_prefix("w ", "w", "f", "d", "e"),
			Some((ModeId::Windows, ""))
		);
		assert_eq!(
			parse_prefix("w safari", "w", "f", "d", "e"),
			Some((ModeId::Windows, "safari"))
		);
		assert_eq!(parse_prefix("w", "w", "f", "d", "e"), None);
		assert_eq!(parse_prefix("window", "w", "f", "d", "e"), None);
		assert_eq!(
			parse_prefix("f ", "w", "f", "d", "e"),
			Some((ModeId::FileSearch, ""))
		);
		assert_eq!(
			parse_prefix("f readme", "w", "f", "d", "e"),
			Some((ModeId::FileSearch, "readme"))
		);
		assert_eq!(
			parse_prefix("d serendipity", "w", "f", "d", "e"),
			Some((ModeId::Dictionary, "serendipity"))
		);
		assert_eq!(
			parse_prefix("e ", "w", "f", "d", "e"),
			Some((ModeId::Eject, ""))
		);
		assert_eq!(
			parse_prefix("e usb", "w", "f", "d", "e"),
			Some((ModeId::Eject, "usb"))
		);
		assert_eq!(parse_prefix("e", "w", "f", "d", "e"), None);
		assert_eq!(parse_prefix("eject", "w", "f", "d", "e"), None);
		assert_eq!(parse_prefix("f", "w", "f", "d", "e"), None);
		assert_eq!(parse_prefix("finder", "w", "f", "d", "e"), None);
		assert_eq!(
			parse_prefix("? hello", "w", "?", "d", "e"),
			Some((ModeId::FileSearch, "hello"))
		);
	}
}
