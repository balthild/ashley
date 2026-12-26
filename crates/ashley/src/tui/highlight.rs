use std::ops::Range;

use ratatui::style::Style;
use ratatui::text::Span;
use unicode_width::UnicodeWidthChar;

/// Splits `text` into styled [`Span`] segments highlighting valid UTF-8 byte ranges in `spans`,
/// truncating cleanly to `max_width` terminal columns with an ellipsis when needed.
pub(crate) fn highlighted_spans(
	text: &str,
	spans: &[Range<usize>],
	max_width: usize,
	base_style: Style,
	match_style: Style,
) -> Vec<Span<'static>> {
	if max_width == 0 {
		return Vec::new();
	}

	let (display_text, truncated) = truncate_to_width(text, max_width);
	let visible_len = display_text.len();

	let mut out = Vec::new();
	let mut cursor = 0usize;

	for span in spans {
		let start = span.start.min(visible_len);
		let end = span.end.min(visible_len);
		if start < cursor
			|| start >= end
			|| !display_text.is_char_boundary(start)
			|| !display_text.is_char_boundary(end)
		{
			continue;
		}
		if start > cursor {
			out.push(Span::styled(
				display_text[cursor..start].to_owned(),
				base_style,
			));
		}
		out.push(Span::styled(
			display_text[start..end].to_owned(),
			match_style,
		));
		cursor = end;
	}

	if cursor < visible_len {
		out.push(Span::styled(display_text[cursor..].to_owned(), base_style));
	}
	if truncated {
		out.push(Span::styled("…".to_owned(), base_style));
	}
	out
}

/// Truncates `text` so its display width fits within `max_width` cells.
///
/// Returns `(prefix, was_truncated)`. When truncated and `max_width >= 1`, leaves
/// one display column free for a trailing `…` ellipsis.
pub(crate) fn truncate_to_width(text: &str, max_width: usize) -> (&str, bool) {
	let mut total_width = 0usize;
	for ch in text.chars() {
		total_width += ch.width().unwrap_or(0);
	}
	if total_width <= max_width {
		return (text, false);
	}

	let budget = max_width.saturating_sub(1);
	let mut used = 0usize;
	let mut cut = 0usize;
	for (idx, ch) in text.char_indices() {
		let w = ch.width().unwrap_or(0);
		if used + w > budget {
			break;
		}
		used += w;
		cut = idx + ch.len_utf8();
	}
	(&text[..cut], true)
}

#[cfg(test)]
mod tests {
	use ratatui::style::Color;

	use super::*;

	#[test]
	fn builds_highlighted_spans_and_truncates_wide_cjk_safely() {
		let base = Style::default();
		let hi = Style::default().fg(Color::Yellow);

		let range = std::slice::from_ref(&(0..6));
		let spans = highlighted_spans("重启电脑", range, 20, base, hi);
		assert_eq!(spans.len(), 2);
		assert_eq!(spans[0].content, "重启");
		assert_eq!(spans[0].style, hi);
		assert_eq!(spans[1].content, "电脑");
		assert_eq!(spans[1].style, base);

		// Width 5 fits two CJK chars (4 cols) + ellipsis (1 col).
		let truncated = highlighted_spans("重启电脑", range, 5, base, hi);
		assert_eq!(truncated.len(), 2);
		assert_eq!(truncated[0].content, "重启");
		assert_eq!(truncated[1].content, "…");
	}
}
