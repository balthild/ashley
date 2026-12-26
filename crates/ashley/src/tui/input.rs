use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Single-line UTF-8 and CJK-width-aware text input buffer.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct TextInput {
	text: String,
	cursor: usize,
}

impl TextInput {
	/// Creates an input pre-filled with `initial` and the cursor at the end.
	pub(crate) fn new(initial: impl Into<String>) -> Self {
		let text = sanitize_single_line(&initial.into());
		let cursor = text.len();
		Self { text, cursor }
	}

	/// Returns the current query string.
	pub(crate) fn text(&self) -> &str {
		&self.text
	}

	/// Inserts a single character at the cursor position.
	pub(crate) fn insert_char(&mut self, ch: char) -> bool {
		if ch == '\n' || ch == '\r' || ch == '\0' {
			return false;
		}
		self.text.insert(self.cursor, ch);
		self.cursor += ch.len_utf8();
		true
	}

	/// Inserts pasted text at the cursor, normalizing line breaks to spaces.
	pub(crate) fn insert_str(&mut self, raw: &str) -> bool {
		let clean = sanitize_single_line(raw);
		if clean.is_empty() {
			return false;
		}
		self.text.insert_str(self.cursor, &clean);
		self.cursor += clean.len();
		true
	}

	/// Deletes the character immediately before the cursor.
	pub(crate) fn backspace(&mut self) -> bool {
		if self.cursor == 0 {
			return false;
		}
		let prev = self.prev_char_boundary();
		self.text.drain(prev..self.cursor);
		self.cursor = prev;
		true
	}

	/// Deletes the character immediately at the cursor.
	pub(crate) fn delete(&mut self) -> bool {
		if self.cursor >= self.text.len() {
			return false;
		}
		let next = self.next_char_boundary();
		self.text.drain(self.cursor..next);
		true
	}

	/// Moves the cursor one character to the left.
	pub(crate) fn move_left(&mut self) {
		if self.cursor > 0 {
			self.cursor = self.prev_char_boundary();
		}
	}

	/// Moves the cursor one character to the right.
	pub(crate) fn move_right(&mut self) {
		if self.cursor < self.text.len() {
			self.cursor = self.next_char_boundary();
		}
	}

	/// Moves the cursor to the start of the line (`Home` / `Ctrl+A`).
	pub(crate) fn move_home(&mut self) {
		self.cursor = 0;
	}

	/// Moves the cursor to the end of the line (`End` / `Ctrl+E`).
	pub(crate) fn move_end(&mut self) {
		self.cursor = self.text.len();
	}

	/// Deletes from the start of the line up to the cursor (`Ctrl+U`).
	pub(crate) fn clear_to_start(&mut self) -> bool {
		if self.cursor == 0 {
			return false;
		}
		self.text.drain(..self.cursor);
		self.cursor = 0;
		true
	}

	/// Deletes the previous whitespace-delimited word before the cursor (`Ctrl+W`).
	pub(crate) fn delete_word_backward(&mut self) -> bool {
		if self.cursor == 0 {
			return false;
		}
		let before = &self.text[..self.cursor];
		let trimmed_end = before.trim_end_matches(char::is_whitespace).len();
		let new_cursor = if trimmed_end == 0 {
			0
		} else {
			before[..trimmed_end]
				.rfind(char::is_whitespace)
				.map_or(0, |idx| {
					idx + before[idx..].chars().next().map_or(1, char::len_utf8)
				})
		};
		self.text.drain(new_cursor..self.cursor);
		self.cursor = new_cursor;
		true
	}

	/// Returns the visible slice of text and cursor column offset within `max_width` cells.
	pub(crate) fn visible_slice(&self, max_width: usize) -> (&str, usize) {
		if max_width == 0 {
			return ("", 0);
		}
		let cursor_col = self.text[..self.cursor].width();
		let scroll_col = if cursor_col >= max_width {
			cursor_col + 1 - max_width
		} else {
			0
		};

		let mut col = 0usize;
		let mut start_byte = 0usize;
		let mut found_start = false;
		let mut end_byte = self.text.len();

		for (idx, ch) in self.text.char_indices() {
			let ch_w = ch.width().unwrap_or(0);
			if !found_start && col >= scroll_col {
				start_byte = idx;
				found_start = true;
			}
			if found_start && col + ch_w > scroll_col + max_width {
				end_byte = idx;
				break;
			}
			col += ch_w;
		}
		if !found_start {
			start_byte = self.text.len();
		}

		let visible = &self.text[start_byte..end_byte];
		let cursor_in_view = self.text[start_byte..self.cursor.max(start_byte)].width();
		(visible, cursor_in_view.min(max_width.saturating_sub(1)))
	}

	fn prev_char_boundary(&self) -> usize {
		self.text[..self.cursor]
			.char_indices()
			.next_back()
			.map_or(0, |(idx, _)| idx)
	}

	fn next_char_boundary(&self) -> usize {
		self.text[self.cursor..]
			.chars()
			.next()
			.map_or(self.text.len(), |ch| self.cursor + ch.len_utf8())
	}
}

fn sanitize_single_line(raw: &str) -> String {
	raw
		.chars()
		.filter(|&c| c != '\0')
		.map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
		.collect()
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn edits_multibyte_cjk_and_tracks_display_width() {
		let mut input = TextInput::new("");
		input.insert_char('中');
		input.insert_char('文');
		input.insert_char('a');
		assert_eq!(input.text(), "中文a");
		assert_eq!(input.visible_slice(20), ("中文a", 5));

		input.move_left();
		input.insert_char('字');
		assert_eq!(input.text(), "中文字a");
		assert_eq!(input.visible_slice(20), ("中文字a", 6));

		assert!(input.backspace());
		assert_eq!(input.text(), "中文a");
		assert!(input.delete());
		assert_eq!(input.text(), "中文");
	}

	#[test]
	fn supports_word_delete_and_horizontal_scrolling() {
		let mut input = TextInput::new("hello world foo");
		assert!(input.delete_word_backward());
		assert_eq!(input.text(), "hello world ");
		assert!(input.delete_word_backward());
		assert_eq!(input.text(), "hello ");

		assert!(input.clear_to_start());
		assert_eq!(input.text(), "");

		let wide = TextInput::new("abcdefghij");
		let (slice, col) = wide.visible_slice(5);
		assert_eq!(slice, "ghij");
		assert_eq!(col, 4);
	}
}
