use std::collections::HashSet;
use std::io::{self, BufRead, BufWriter, Write};
use std::ops::Range;
use std::process::ExitCode;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use ashley_match::{MatchConfig, Matcher, TextGraph};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Position};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::cli::PickArgs;
use crate::commands::matcher::resolve_match_config;
use crate::tui::highlight::highlighted_spans;
use crate::tui::input::TextInput;
use crate::tui::terminal::TuiTerminal;

const EXIT_NO_MATCH: u8 = 1;
const EXIT_CANCELLED: u8 = 130;

const STREAM_BATCH_SIZE: usize = 256;
const STREAM_FLUSH_INTERVAL: Duration = Duration::from_millis(20);

struct Candidate {
	id: usize,
	text: String,
	graph: TextGraph,
}

struct RankedItem {
	candidate_id: usize,
	score: u32,
	spans: Vec<Range<usize>>,
}

enum PickMsg {
	Candidates(Vec<Candidate>),
	InputFinished,
	Terminal(Event),
	TerminalError(String),
}

enum LoopAction {
	Continue,
	Confirm,
	Cancel,
}

struct PickerState {
	matcher: Matcher,
	prompt: String,
	input: TextInput,
	multi: bool,
	loading: bool,
	candidates: Vec<Candidate>,
	ranked: Vec<RankedItem>,
	marked: Vec<usize>,
	marked_set: HashSet<usize>,
	cursor: usize,
	scroll: usize,
	last_viewport_height: usize,
}

impl PickerState {
	fn new(match_config: MatchConfig, prompt: String, initial_query: String, multi: bool) -> Self {
		Self {
			matcher: Matcher::new(match_config),
			prompt,
			input: TextInput::new(initial_query),
			multi,
			loading: true,
			candidates: Vec::new(),
			ranked: Vec::new(),
			marked: Vec::new(),
			marked_set: HashSet::new(),
			cursor: 0,
			scroll: 0,
			last_viewport_height: 10,
		}
	}

	fn push_candidates(&mut self, batch: Vec<Candidate>) {
		if batch.is_empty() {
			return;
		}
		self.candidates.extend(batch);
		self.recompute(true);
	}

	fn finish_loading(&mut self) {
		self.loading = false;
	}

	fn recompute(&mut self, preserve_selection: bool) {
		let selected_id = if preserve_selection {
			self.ranked.get(self.cursor).map(|item| item.candidate_id)
		} else {
			None
		};

		let query = self.input.text();
		self.ranked.clear();

		for candidate in &self.candidates {
			if let Some(matched) = self
				.matcher
				.match_compiled(query, &candidate.text, &candidate.graph)
			{
				self.ranked.push(RankedItem {
					candidate_id: candidate.id,
					score: matched.score,
					spans: matched.spans,
				});
			}
		}

		if !query.trim().is_empty() {
			self.ranked.sort_by(|a, b| {
				b.score
					.cmp(&a.score)
					.then_with(|| a.candidate_id.cmp(&b.candidate_id))
			});
		}

		if self.ranked.is_empty() {
			self.cursor = 0;
			self.scroll = 0;
			return;
		}

		if let Some(prev_id) = selected_id
			&& let Some(pos) = self
				.ranked
				.iter()
				.position(|item| item.candidate_id == prev_id)
		{
			self.cursor = pos;
		} else {
			self.cursor = 0;
		}
		self.ensure_cursor_visible();
	}

	fn move_cursor(&mut self, delta: isize) {
		if self.ranked.is_empty() {
			self.cursor = 0;
			self.scroll = 0;
			return;
		}
		let max_idx = self.ranked.len() - 1;
		self.cursor = if delta < 0 {
			self.cursor.saturating_sub(delta.unsigned_abs())
		} else {
			self.cursor.saturating_add(delta as usize).min(max_idx)
		};
		self.ensure_cursor_visible();
	}

	fn toggle_mark_and_step(&mut self, step: isize) {
		if !self.multi {
			return;
		}
		if let Some(item) = self.ranked.get(self.cursor) {
			let id = item.candidate_id;
			if self.marked_set.remove(&id) {
				self.marked.retain(|&existing| existing != id);
			} else {
				self.marked_set.insert(id);
				self.marked.push(id);
			}
			self.move_cursor(step);
		}
	}

	fn toggle_mark_all_visible(&mut self) {
		if !self.multi || self.ranked.is_empty() {
			return;
		}
		let all_marked = self
			.ranked
			.iter()
			.all(|item| self.marked_set.contains(&item.candidate_id));
		if all_marked {
			let visible_ids: HashSet<usize> = self.ranked.iter().map(|item| item.candidate_id).collect();
			self.marked.retain(|id| !visible_ids.contains(id));
			self.marked_set.retain(|id| !visible_ids.contains(id));
		} else {
			for item in &self.ranked {
				if self.marked_set.insert(item.candidate_id) {
					self.marked.push(item.candidate_id);
				}
			}
		}
	}

	fn ensure_cursor_visible(&mut self) {
		let height = self.last_viewport_height.max(1);
		if self.cursor < self.scroll {
			self.scroll = self.cursor;
		} else if self.cursor >= self.scroll + height {
			self.scroll = self.cursor + 1 - height;
		}
	}

	fn handle_key(&mut self, key: KeyEvent) -> LoopAction {
		if key.kind == KeyEventKind::Release {
			return LoopAction::Continue;
		}

		let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
		let alt = key.modifiers.contains(KeyModifiers::ALT);

		match key.code {
			KeyCode::Esc => return LoopAction::Cancel,
			KeyCode::Char('c') | KeyCode::Char('g') if ctrl => return LoopAction::Cancel,
			KeyCode::Enter => return LoopAction::Confirm,

			KeyCode::Down => self.move_cursor(1),
			KeyCode::Up => self.move_cursor(-1),
			KeyCode::Char('n') | KeyCode::Char('j') if ctrl => self.move_cursor(1),
			KeyCode::Char('p') | KeyCode::Char('k') if ctrl => self.move_cursor(-1),
			KeyCode::PageDown => {
				let step = self.last_viewport_height.max(1) as isize;
				self.move_cursor(step);
			}
			KeyCode::PageUp => {
				let step = self.last_viewport_height.max(1) as isize;
				self.move_cursor(-step);
			}

			KeyCode::Tab => self.toggle_mark_and_step(1),
			KeyCode::BackTab => self.toggle_mark_and_step(-1),
			KeyCode::Char('a') if alt => self.toggle_mark_all_visible(),

			KeyCode::Left => self.input.move_left(),
			KeyCode::Right => self.input.move_right(),
			KeyCode::Home => self.input.move_home(),
			KeyCode::End => self.input.move_end(),
			KeyCode::Char('a') if ctrl => self.input.move_home(),
			KeyCode::Char('e') if ctrl => self.input.move_end(),
			KeyCode::Backspace if alt => {
				if self.input.delete_word_backward() {
					self.recompute(false);
				}
			}
			KeyCode::Backspace => {
				if self.input.backspace() {
					self.recompute(false);
				}
			}
			KeyCode::Delete => {
				if self.input.delete() {
					self.recompute(false);
				}
			}
			KeyCode::Char('w') if ctrl => {
				if self.input.delete_word_backward() {
					self.recompute(false);
				}
			}
			KeyCode::Char('u') if ctrl => {
				if self.input.clear_to_start() {
					self.recompute(false);
				}
			}
			KeyCode::Char(ch) if !ctrl && !alt => {
				if self.input.insert_char(ch) {
					self.recompute(false);
				}
			}
			_ => {}
		}

		LoopAction::Continue
	}

	fn handle_paste(&mut self, text: &str) {
		if self.input.insert_str(text) {
			self.recompute(false);
		}
	}

	fn confirm(&self) -> Vec<String> {
		if self.multi && !self.marked.is_empty() {
			return self
				.marked
				.iter()
				.filter_map(|&id| self.candidates.get(id).map(|c| c.text.clone()))
				.collect();
		}
		self
			.ranked
			.get(self.cursor)
			.and_then(|item| self.candidates.get(item.candidate_id))
			.map(|c| vec![c.text.clone()])
			.unwrap_or_default()
	}

	fn render(&mut self, frame: &mut Frame<'_>) {
		let area = frame.area();
		let chunks = Layout::default()
			.direction(Direction::Vertical)
			.constraints([
				Constraint::Length(1),
				Constraint::Length(1),
				Constraint::Min(1),
				Constraint::Length(1),
			])
			.split(area);

		// 1. Prompt + query input line.
		let prompt_width = self.prompt.width();
		let query_budget = usize::from(chunks[0].width).saturating_sub(prompt_width);
		let (visible_query, cursor_col) = self.input.visible_slice(query_budget);
		let input_line = Line::from(vec![
			Span::styled(
				self.prompt.clone(),
				Style::default()
					.fg(Color::Cyan)
					.add_modifier(Modifier::BOLD),
			),
			Span::raw(visible_query.to_owned()),
		]);
		frame.render_widget(Paragraph::new(input_line), chunks[0]);

		let cursor_x = chunks[0].x.saturating_add(
			(prompt_width + cursor_col).min(usize::from(chunks[0].width.saturating_sub(1))) as u16,
		);
		frame.set_cursor_position(Position::new(cursor_x, chunks[0].y));

		// 2. Status counter + horizontal divider.
		let mut status_parts = vec![format!(" {}/{}", self.ranked.len(), self.candidates.len())];
		if self.multi {
			status_parts.push(format!(" ({} selected)", self.marked.len()));
		}
		if self.loading {
			status_parts.push(" …".to_owned());
		}
		let status_text = status_parts.concat();
		let rule_len = usize::from(chunks[1].width).saturating_sub(status_text.width() + 1);
		let status_line = Line::from(vec![
			Span::styled(status_text, Style::default().fg(Color::DarkGray)),
			Span::raw(" "),
			Span::styled("─".repeat(rule_len), Style::default().fg(Color::DarkGray)),
		]);
		frame.render_widget(Paragraph::new(status_line), chunks[1]);

		// 3. Candidate list viewport.
		let list_height = usize::from(chunks[2].height).max(1);
		self.last_viewport_height = list_height;
		self.ensure_cursor_visible();

		let prefix_width = if self.multi { 6usize } else { 2usize };
		let text_budget = usize::from(chunks[2].width).saturating_sub(prefix_width);

		let items: Vec<ListItem<'static>> = self
			.ranked
			.iter()
			.enumerate()
			.skip(self.scroll)
			.take(list_height)
			.map(|(row_idx, item)| {
				let is_active = row_idx == self.cursor;
				let is_marked = self.multi && self.marked_set.contains(&item.candidate_id);

				let row_bg = if is_active {
					Style::default().bg(Color::DarkGray)
				} else {
					Style::default()
				};
				let base_style = if is_active {
					row_bg.fg(Color::White).add_modifier(Modifier::BOLD)
				} else {
					Style::default()
				};
				let match_style = if is_active {
					row_bg.fg(Color::Yellow).add_modifier(Modifier::BOLD)
				} else {
					Style::default()
						.fg(Color::Yellow)
						.add_modifier(Modifier::BOLD)
				};

				let mut spans = Vec::new();
				let indicator = if is_active { "▌ " } else { "  " };
				spans.push(Span::styled(
					indicator.to_owned(),
					row_bg.fg(Color::Cyan).add_modifier(Modifier::BOLD),
				));

				if self.multi {
					let (marker, marker_style) = if is_marked {
						("[x] ", row_bg.fg(Color::Green).add_modifier(Modifier::BOLD))
					} else if is_active {
						("[ ] ", row_bg.fg(Color::Gray))
					} else {
						("[ ] ", Style::default().fg(Color::DarkGray))
					};
					spans.push(Span::styled(marker.to_owned(), marker_style));
				}

				let text = &self.candidates[item.candidate_id].text;
				spans.extend(highlighted_spans(
					text,
					&item.spans,
					text_budget,
					base_style,
					match_style,
				));

				ListItem::new(Line::from(spans)).style(row_bg)
			})
			.collect();

		frame.render_widget(List::new(items), chunks[2]);

		// 4. Footer keybinding hints.
		let hint = if self.multi {
			" Enter confirm  ·  Tab mark  ·  Alt+A all  ·  ↑/↓ move  ·  Esc cancel"
		} else {
			" Enter select  ·  ↑/↓ move  ·  Esc cancel"
		};
		frame.render_widget(
			Paragraph::new(Line::from(Span::styled(
				hint,
				Style::default().fg(Color::DarkGray),
			))),
			chunks[3],
		);
	}
}

pub(crate) fn run(args: PickArgs) -> Result<ExitCode, String> {
	let match_config = resolve_match_config(&args.filter)?;
	let delimiter = if args.filter.zero { b'\0' } else { b'\n' };

	let (tx, rx) = mpsc::channel::<PickMsg>();

	// Stream stdin candidates and precompile pinyin syllable graphs off the UI thread.
	let stdin_tx = tx.clone();
	let zero_delimited = args.filter.zero;
	thread::spawn(move || {
		stream_stdin_candidates(zero_delimited, stdin_tx);
	});

	let mut terminal = TuiTerminal::enter()?;

	// Read terminal keyboard/resize events on a dedicated blocking thread.
	let event_tx = tx;
	thread::spawn(move || {
		loop {
			match event::read() {
				Ok(ev) => {
					if event_tx.send(PickMsg::Terminal(ev)).is_err() {
						break;
					}
				}
				Err(err) => {
					let _ = event_tx.send(PickMsg::TerminalError(err.to_string()));
					break;
				}
			}
		}
	});

	let mut state = PickerState::new(match_config, args.prompt, args.query, args.multi);
	terminal.draw(|frame| state.render(frame))?;

	let outcome = loop {
		let Ok(first) = rx.recv() else {
			break LoopAction::Cancel;
		};

		let mut pending_batch = Vec::new();
		let process = |msg: PickMsg,
		               state: &mut PickerState,
		               batch: &mut Vec<Candidate>|
		 -> Result<LoopAction, String> {
			match msg {
				PickMsg::Candidates(mut items) => {
					batch.append(&mut items);
					Ok(LoopAction::Continue)
				}
				PickMsg::InputFinished => {
					state.finish_loading();
					Ok(LoopAction::Continue)
				}
				PickMsg::Terminal(Event::Key(key)) => Ok(state.handle_key(key)),
				PickMsg::Terminal(Event::Paste(text)) => {
					state.handle_paste(&text);
					Ok(LoopAction::Continue)
				}
				PickMsg::Terminal(Event::Resize(_, _)) => Ok(LoopAction::Continue),
				PickMsg::Terminal(_) => Ok(LoopAction::Continue),
				PickMsg::TerminalError(err) => Err(format!("terminal input error: {err}")),
			}
		};

		let mut action = process(first, &mut state, &mut pending_batch)?;
		if matches!(action, LoopAction::Continue) {
			while let Ok(next) = rx.try_recv() {
				action = process(next, &mut state, &mut pending_batch)?;
				if !matches!(action, LoopAction::Continue) {
					break;
				}
			}
		}

		if !pending_batch.is_empty() {
			state.push_candidates(pending_batch);
		}

		match action {
			LoopAction::Continue => terminal.draw(|frame| state.render(frame))?,
			done => break done,
		}
	};

	// Always restore the terminal before printing confirmed selection(s) to stdout.
	terminal.restore();

	match outcome {
		LoopAction::Cancel => Ok(ExitCode::from(EXIT_CANCELLED)),
		LoopAction::Confirm => {
			let selected = state.confirm();
			if selected.is_empty() {
				return Ok(ExitCode::from(EXIT_NO_MATCH));
			}
			let stdout = io::stdout();
			let mut out = BufWriter::new(stdout.lock());
			for item in selected {
				if let Err(err) = out
					.write_all(item.as_bytes())
					.and_then(|()| out.write_all(&[delimiter]))
				{
					return handle_io_error(err);
				}
			}
			if let Err(err) = out.flush() {
				return handle_io_error(err);
			}
			Ok(ExitCode::SUCCESS)
		}
		LoopAction::Continue => Ok(ExitCode::SUCCESS),
	}
}

fn stream_stdin_candidates(zero_delimited: bool, tx: mpsc::Sender<PickMsg>) {
	let stdin = io::stdin();
	let mut reader = stdin.lock();
	let delimiter = if zero_delimited { b'\0' } else { b'\n' };

	let mut buf = Vec::new();
	let mut batch = Vec::with_capacity(STREAM_BATCH_SIZE);
	let mut next_id = 0usize;
	let mut last_flush = Instant::now();

	loop {
		buf.clear();
		let Ok(read) = reader.read_until(delimiter, &mut buf) else {
			break;
		};
		if read == 0 {
			break;
		}
		if buf.last() == Some(&delimiter) {
			buf.pop();
		}
		if !zero_delimited && buf.last() == Some(&b'\r') {
			buf.pop();
		}
		if buf.is_empty() {
			continue;
		}

		let text = String::from_utf8_lossy(&buf).into_owned();
		let graph = TextGraph::new(&text);
		batch.push(Candidate {
			id: next_id,
			text,
			graph,
		});
		next_id += 1;

		if batch.len() >= STREAM_BATCH_SIZE || last_flush.elapsed() >= STREAM_FLUSH_INTERVAL {
			let to_send = std::mem::take(&mut batch);
			if tx.send(PickMsg::Candidates(to_send)).is_err() {
				return;
			}
			last_flush = Instant::now();
		}
	}

	if !batch.is_empty() && tx.send(PickMsg::Candidates(batch)).is_err() {
		return;
	}
	let _ = tx.send(PickMsg::InputFinished);
}

fn handle_io_error(err: io::Error) -> Result<ExitCode, String> {
	if err.kind() == io::ErrorKind::BrokenPipe {
		Ok(ExitCode::SUCCESS)
	} else {
		Err(err.to_string())
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn make_candidates(items: &[&str]) -> Vec<Candidate> {
		items
			.iter()
			.enumerate()
			.map(|(id, &text)| Candidate {
				id,
				text: text.to_owned(),
				graph: TextGraph::new(text),
			})
			.collect()
	}

	fn key(code: KeyCode) -> KeyEvent {
		KeyEvent::new(code, KeyModifiers::NONE)
	}

	#[test]
	fn filters_streams_and_selects_single_bilingual_item() {
		let mut state = PickerState::new(MatchConfig::default(), "> ".into(), String::new(), false);
		state.push_candidates(make_candidates(&["系统设置", "重启电脑", "重要文件"]));
		assert_eq!(state.ranked.len(), 3);

		for ch in "chongqi".chars() {
			assert!(matches!(
				state.handle_key(key(KeyCode::Char(ch))),
				LoopAction::Continue
			));
		}
		assert_eq!(state.ranked.len(), 1);
		assert_eq!(state.confirm(), vec!["重启电脑"]);

		// Streaming more candidates preserves matching behavior.
		state.push_candidates(vec![Candidate {
			id: 3,
			text: "重启服务".into(),
			graph: TextGraph::new("重启服务"),
		}]);
		assert_eq!(state.ranked.len(), 2);
		state.handle_key(key(KeyCode::Down));
		assert_eq!(state.confirm(), vec!["重启服务"]);
	}

	#[test]
	fn multi_select_marks_in_order_and_supports_toggle_all() {
		let mut state = PickerState::new(MatchConfig::default(), "> ".into(), String::new(), true);
		state.push_candidates(make_candidates(&["alpha", "beta", "gamma"]));

		// Move to beta, mark it (steps to gamma), then mark gamma.
		state.handle_key(key(KeyCode::Down));
		state.handle_key(key(KeyCode::Tab));
		state.handle_key(key(KeyCode::Tab));
		assert_eq!(state.confirm(), vec!["beta", "gamma"]);

		// BackTab on gamma unmarks gamma and moves back up to beta.
		state.handle_key(key(KeyCode::BackTab));
		assert_eq!(state.confirm(), vec!["beta"]);

		// Alt+A marks all visible items; second Alt+A unmarks all visible items.
		state.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT));
		assert_eq!(state.confirm(), vec!["beta", "alpha", "gamma"]);

		state.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT));
		// With nothing marked, Enter falls back to the currently highlighted item (`beta`).
		assert_eq!(state.confirm(), vec!["beta"]);
	}

	#[test]
	fn confirm_on_empty_matches_returns_empty_and_escape_cancels() {
		let mut state = PickerState::new(MatchConfig::default(), "> ".into(), "zzzzz".into(), false);
		state.push_candidates(make_candidates(&["alpha", "beta"]));
		assert!(state.confirm().is_empty());
		assert!(matches!(
			state.handle_key(key(KeyCode::Esc)),
			LoopAction::Cancel
		));
		assert!(matches!(
			state.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
			LoopAction::Cancel
		));
	}
}
