//! Pure launcher state machine transition logic.
//!
//! Holds the current mode, query, result list, selection index, context menu
//! state, and detail pane visibility. Transitions are deterministic and free
//! of OS calls, so interaction flows are testable as plain data in and out.

use ashley_dict::DictEntry;
use ashley_match::{MatchConfig, MatchProfile, Matcher};

use crate::config::{Config, InputSource};
use crate::effect::Effect;
use crate::event::InputEvent;
use crate::index::{
	EmptyQueryOptions, FrecencyStore, IndexRecord, ItemKind, ItemPayload, SearchHit, SearchIndex,
};
use crate::mode::{ModeId, parse_prefix};
use crate::view::{
	ActionItem, ActionMenuView, DetailPane, FooterHint, HighlightSpan, ResultRow, RowKind, ViewState,
	WindowTier,
};

// Action IDs shared between view generation and action dispatch.
const ACTION_LAUNCH_APP: &str = "app.launch";
const ACTION_REVEAL_PATH: &str = "path.reveal";
const ACTION_COPY_PATH: &str = "path.copy";
const ACTION_FOCUS_WINDOW: &str = "window.focus";
const ACTION_COPY_TITLE: &str = "item.copy_title";
const ACTION_OPEN_FILE: &str = "file.open";
const ACTION_RUN_COMMAND: &str = "command.run";
const ACTION_COPY_HEADWORD: &str = "dict.copy_headword";
const ACTION_COPY_DEFINITION: &str = "dict.copy_definition";

/// Backing item for one displayed row in the current result list.
#[derive(Debug, Clone)]
enum ActiveEntry {
	Indexed(SearchHit),
	Dictionary(DictEntry),
}

/// Input source switch applied when opening the launcher panel.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SavedInputSource {
	previous_id: String,
	applied_id: String,
}

/// Pure, deterministic launcher state machine.
#[derive(Debug)]
pub struct LauncherState {
	config: Config,
	index: SearchIndex,
	frecency: FrecencyStore,
	visible: bool,
	mode: ModeId,
	query: String,
	entries: Vec<ActiveEntry>,
	selected_index: Option<usize>,
	selection_pinned_by_user: bool,
	file_candidates: Vec<IndexRecord>,
	dict_entries: Vec<DictEntry>,
	dict_error: Option<String>,
	next_request_id: u64,
	latest_file_request_id: u64,
	latest_dict_request_id: u64,
	action_menu_open: bool,
	action_menu_query: String,
	action_menu_selected: usize,
	settings_open: bool,
	input_sources: Vec<InputSource>,
	saved_input_source: Option<SavedInputSource>,
	status_message: Option<String>,
}

impl Default for LauncherState {
	fn default() -> Self {
		Self::new(Config::default())
	}
}

impl LauncherState {
	/// Creates a fresh launcher state machine with the given initial configuration.
	pub fn new(config: Config) -> Self {
		Self::with_frecency(config, FrecencyStore::new())
	}

	/// Creates a launcher state machine seeded with persisted configuration and frecency data.
	pub fn with_frecency(mut config: Config, frecency: FrecencyStore) -> Self {
		config.normalize();
		Self {
			config,
			index: SearchIndex::new(),
			frecency,
			visible: false,
			mode: ModeId::Default,
			query: String::new(),
			entries: Vec::new(),
			selected_index: None,
			selection_pinned_by_user: false,
			file_candidates: Vec::new(),
			dict_entries: Vec::new(),
			dict_error: None,
			next_request_id: 1,
			latest_file_request_id: 0,
			latest_dict_request_id: 0,
			action_menu_open: false,
			action_menu_query: String::new(),
			action_menu_selected: 0,
			settings_open: false,
			input_sources: Vec::new(),
			saved_input_source: None,
			status_message: None,
		}
	}

	/// Returns the current validated configuration.
	pub fn config(&self) -> &Config {
		&self.config
	}

	/// Returns the current transparent frecency store.
	pub fn frecency(&self) -> &FrecencyStore {
		&self.frecency
	}

	/// Produces the current [`ViewState`] snapshot without mutating state.
	pub fn view_state(&self) -> ViewState {
		let spec = self.mode.spec();
		let results: Vec<ResultRow> = self.entries.iter().map(entry_to_row).collect();
		let selected_index = self.selected_index.map(|idx| idx as u32);
		let detail_pane = self.build_detail_pane();
		let action_menu = self.build_action_menu();
		let footer_hints = self.build_footer_hints();

		let window_tier = if !results.is_empty() || detail_pane.is_some() || self.action_menu_open {
			WindowTier::Expanded
		} else {
			WindowTier::Compact
		};

		let settings_schema = if self.settings_open {
			Some(self.config.schema_with_input_sources(&self.input_sources))
		} else {
			None
		};

		ViewState {
			visible: self.visible,
			mode: self.mode,
			mode_pill: spec.pill,
			query: self.query.clone(),
			placeholder: spec.placeholder,
			results,
			selected_index,
			detail_pane,
			action_menu,
			footer_hints,
			window_tier,
			settings_open: self.settings_open,
			settings_schema,
			status_message: self.status_message.clone(),
		}
	}

	/// Advances the state machine by one [`InputEvent`], returning the new
	/// [`ViewState`] snapshot and any [`Effect`] commands for the platform layer.
	pub fn step(&mut self, event: InputEvent) -> (ViewState, Vec<Effect>) {
		let mut effects = Vec::new();
		self.status_message = None;

		match event {
			InputEvent::PanelShown {
				now_secs,
				current_input_source,
			} => {
				let was_visible = self.visible;
				self.visible = true;
				self.close_action_menu();
				self.selection_pinned_by_user = false;
				if !was_visible {
					self.switch_input_source_on_show(current_input_source, &mut effects);
				}
				self.recompute_entries(now_secs);
			}
			InputEvent::PanelHidden => {
				self.visible = false;
				self.close_action_menu();
				self.selection_pinned_by_user = false;
				self.restore_input_source_if_needed(&mut effects);
			}
			InputEvent::QueryChanged { text, now_secs } => {
				self.close_action_menu();
				self.selection_pinned_by_user = false;
				self.handle_query_changed(text, now_secs, &mut effects);
			}
			InputEvent::MoveSelection { delta } => {
				if self.action_menu_open {
					let count = self.filtered_actions().len();
					if count > 0 {
						let current = self.action_menu_selected.min(count - 1);
						self.action_menu_selected = move_index(current, delta, count);
					}
				} else if !self.entries.is_empty() {
					let current = self.selected_index.unwrap_or(0);
					let next = move_index(current, delta, self.entries.len());
					if self.selected_index != Some(next) {
						self.selected_index = Some(next);
						self.selection_pinned_by_user = true;
					}
				}
			}
			InputEvent::SelectIndex { index } => {
				let idx = index as usize;
				if self.action_menu_open {
					let count = self.filtered_actions().len();
					if idx < count {
						self.action_menu_selected = idx;
					}
				} else if idx < self.entries.len() {
					self.selected_index = Some(idx);
					self.selection_pinned_by_user = true;
				}
			}
			InputEvent::Confirm { now_secs } => {
				if self.action_menu_open {
					if let Some(action) = self
						.filtered_actions()
						.get(self.action_menu_selected)
						.cloned()
					{
						self.close_action_menu();
						self.execute_action(&action.id, now_secs, &mut effects);
					}
				} else if let Some(primary) = self.available_actions().into_iter().next() {
					self.execute_action(&primary.id, now_secs, &mut effects);
				}
			}
			InputEvent::Cancel => {
				if self.action_menu_open {
					self.close_action_menu();
				} else if !self.query.is_empty() {
					self.query.clear();
					self.selection_pinned_by_user = false;
					self.clear_mode_async_state();
					self.recompute_entries(0);
				} else if self.mode != ModeId::Default {
					self.mode = ModeId::Default;
					self.selection_pinned_by_user = false;
					self.clear_mode_async_state();
					self.recompute_entries(0);
				} else {
					self.visible = false;
					self.selection_pinned_by_user = false;
					self.restore_input_source_if_needed(&mut effects);
					effects.push(Effect::HidePanel);
				}
			}
			InputEvent::BackspaceOnEmpty => {
				if self.query.is_empty() && self.mode != ModeId::Default {
					self.close_action_menu();
					self.mode = ModeId::Default;
					self.selection_pinned_by_user = false;
					self.clear_mode_async_state();
					self.recompute_entries(0);
				}
			}
			InputEvent::EnterMode { mode, now_secs } => {
				self.close_action_menu();
				self.mode = mode;
				self.query.clear();
				self.selection_pinned_by_user = false;
				self.clear_mode_async_state();
				self.recompute_entries(now_secs);
			}
			InputEvent::ToggleActionMenu => {
				if self.action_menu_open {
					self.close_action_menu();
				} else if !self.available_actions().is_empty() {
					self.action_menu_open = true;
					self.action_menu_query.clear();
					self.action_menu_selected = 0;
				}
			}
			InputEvent::ActionMenuQueryChanged { text } => {
				if self.action_menu_open {
					self.action_menu_query = text;
					self.action_menu_selected = 0;
				}
			}
			InputEvent::TriggerAction {
				action_id,
				now_secs,
			} => {
				self.close_action_menu();
				self.execute_action(&action_id, now_secs, &mut effects);
			}
			InputEvent::OpenSettings => {
				self.settings_open = true;
				self.restore_input_source_if_needed(&mut effects);
				effects.push(Effect::OpenSettingsWindow);
			}
			InputEvent::CloseSettings => {
				self.settings_open = false;
				effects.push(Effect::CloseSettingsWindow);
			}
			InputEvent::UpdateSetting { key, value } => match self.config.apply_setting(&key, value) {
				Ok(()) => {
					effects.push(Effect::PersistConfig {
						config: self.config.clone(),
					});
					self.recompute_entries(0);
				}
				Err(err) => {
					self.status_message = Some(err.to_string());
				}
			},
			InputEvent::AppsUpdated { items, now_secs } => {
				self.index.set_apps(items);
				if self.mode == ModeId::Default {
					self.recompute_entries(now_secs);
				}
			}
			InputEvent::WindowsUpdated { items, now_secs } => {
				self.index.set_windows(items);
				if self.mode == ModeId::Default {
					self.recompute_entries(now_secs);
				}
			}
			InputEvent::FileSearchResults {
				request_id,
				items,
				now_secs,
			} => {
				if request_id == self.latest_file_request_id && self.mode == ModeId::FileSearch {
					self.file_candidates = items;
					self.recompute_entries(now_secs);
				}
			}
			InputEvent::DictionaryResults {
				request_id,
				entries,
				error,
			} => {
				if request_id == self.latest_dict_request_id && self.mode == ModeId::Dictionary {
					self.dict_entries = entries;
					self.dict_error = error;
					self.recompute_entries(0);
				}
			}
			InputEvent::InputSourcesUpdated { sources } => {
				self.input_sources = sources;
			}
		}

		(self.view_state(), effects)
	}

	fn handle_query_changed(&mut self, text: String, now_secs: u64, effects: &mut Vec<Effect>) {
		if self.mode == ModeId::Default
			&& let Some((target_mode, remainder)) = parse_prefix(
				&text,
				&self.config.file_mode_prefix,
				&self.config.dictionary_mode_prefix,
			) {
			self.mode = target_mode;
			self.query = remainder.to_owned();
			self.clear_mode_async_state();
			self.dispatch_mode_query(effects);
			self.recompute_entries(now_secs);
			return;
		}

		self.query = text;
		match self.mode {
			ModeId::Default => {
				self.recompute_entries(now_secs);
			}
			ModeId::FileSearch | ModeId::Dictionary => {
				self.dispatch_mode_query(effects);
				self.recompute_entries(now_secs);
			}
		}
	}

	fn dispatch_mode_query(&mut self, effects: &mut Vec<Effect>) {
		let trimmed = self.query.trim().to_owned();
		match self.mode {
			ModeId::Default => {}
			ModeId::FileSearch => {
				let req_id = self.alloc_request_id();
				self.latest_file_request_id = req_id;
				if trimmed.is_empty() {
					self.file_candidates.clear();
				} else {
					effects.push(Effect::SearchFiles {
						request_id: req_id,
						query: trimmed,
						paths: self.config.search_paths.clone(),
						excluded_paths: self.config.excluded_paths.clone(),
						limit: self.config.max_results,
					});
				}
			}
			ModeId::Dictionary => {
				let req_id = self.alloc_request_id();
				self.latest_dict_request_id = req_id;
				self.dict_error = None;
				if trimmed.is_empty() {
					self.dict_entries.clear();
				} else {
					effects.push(Effect::QueryDictionary {
						request_id: req_id,
						query: trimmed,
						limit: self.config.max_results,
					});
				}
			}
		}
	}

	fn recompute_entries(&mut self, now_secs: u64) {
		let previous_id = self.selected_entry_id().map(str::to_owned);
		let limit = self.config.max_results as usize;
		let match_config = MatchConfig {
			profile: MatchProfile::Default,
			fuzzy_pinyin: self.config.fuzzy_pinyin.into(),
		};

		let empty_query = EmptyQueryOptions {
			show_windows: self.config.show_windows_on_empty_query,
			show_recent: self.config.show_recent_on_empty_query,
		};

		self.entries = match self.mode {
			ModeId::Default => self
				.index
				.search(
					&self.query,
					match_config,
					&self.frecency,
					now_secs,
					limit,
					empty_query,
				)
				.into_iter()
				.map(ActiveEntry::Indexed)
				.collect(),
			ModeId::FileSearch => SearchIndex::rank_files(
				&self.query,
				&self.file_candidates,
				match_config,
				&self.frecency,
				now_secs,
				limit,
			)
			.into_iter()
			.map(ActiveEntry::Indexed)
			.collect(),
			ModeId::Dictionary => self
				.dict_entries
				.iter()
				.take(limit)
				.cloned()
				.map(ActiveEntry::Dictionary)
				.collect(),
		};

		if self.entries.is_empty() {
			self.selected_index = None;
			self.selection_pinned_by_user = false;
		} else if self.selection_pinned_by_user
			&& let Some(prev) = previous_id
			&& let Some(pos) = self.entries.iter().position(|e| entry_id(e) == prev)
		{
			self.selected_index = Some(pos);
		} else {
			self.selected_index = Some(0);
			self.selection_pinned_by_user = false;
		}
	}

	fn selected_entry(&self) -> Option<&ActiveEntry> {
		self.selected_index.and_then(|idx| self.entries.get(idx))
	}

	fn selected_entry_id(&self) -> Option<&str> {
		self.selected_entry().map(entry_id)
	}

	fn available_actions(&self) -> Vec<ActionItem> {
		let Some(entry) = self.selected_entry() else {
			return Vec::new();
		};

		match entry {
			ActiveEntry::Indexed(hit) => match &hit.record.payload {
				ItemPayload::App { .. } => vec![
					action(ACTION_LAUNCH_APP, "Launch Application", Some("↩")),
					action(ACTION_REVEAL_PATH, "Reveal in File Manager", Some("⌘↩")),
					action(ACTION_COPY_PATH, "Copy Path", Some("⌘⇧C")),
				],
				ItemPayload::Window { .. } => vec![
					action(ACTION_FOCUS_WINDOW, "Switch to Window", Some("↩")),
					action(ACTION_COPY_TITLE, "Copy Window Title", Some("⌘⇧C")),
				],
				ItemPayload::File { .. } => vec![
					action(ACTION_OPEN_FILE, "Open File", Some("↩")),
					action(ACTION_REVEAL_PATH, "Reveal in File Manager", Some("⌘↩")),
					action(ACTION_COPY_PATH, "Copy Path", Some("⌘⇧C")),
				],
				ItemPayload::Command { .. } => {
					vec![action(ACTION_RUN_COMMAND, "Run Command", Some("↩"))]
				}
			},
			ActiveEntry::Dictionary(_) => vec![
				action(ACTION_COPY_DEFINITION, "Copy Definition", Some("↩")),
				action(ACTION_COPY_HEADWORD, "Copy Headword", Some("⌘⇧C")),
			],
		}
	}

	fn filtered_actions(&self) -> Vec<ActionItem> {
		let actions = self.available_actions();
		let q = self.action_menu_query.trim();
		if q.is_empty() {
			return actions;
		}
		let mut matcher = Matcher::default();
		let mut scored: Vec<(u32, ActionItem)> = actions
			.into_iter()
			.filter_map(|item| {
				matcher
					.match_text(q, &item.title)
					.map(|matched| (matched.score, item))
			})
			.collect();
		scored.sort_by_key(|a| std::cmp::Reverse(a.0));
		scored.into_iter().map(|(_, item)| item).collect()
	}

	fn execute_action(&mut self, action_id: &str, now_secs: u64, effects: &mut Vec<Effect>) {
		let Some(entry) = self.selected_entry().cloned() else {
			return;
		};

		match entry {
			ActiveEntry::Indexed(hit) => {
				let record = hit.record;
				match (action_id, &record.payload) {
					(ACTION_LAUNCH_APP, ItemPayload::App { bundle_id, path }) => {
						self.frecency.record_use(&record.id, now_secs);
						// Restore the previous app's input source before activating the target app.
						self.restore_input_source_if_needed(effects);
						effects.push(Effect::LaunchApp {
							path: path.clone(),
							bundle_id: bundle_id.clone(),
						});
						effects.push(Effect::PersistFrecency);
						self.hide_after_confirm(effects);
					}
					(ACTION_FOCUS_WINDOW, ItemPayload::Window { window_id, pid, .. }) => {
						self.frecency.record_use(&record.id, now_secs);
						self.restore_input_source_if_needed(effects);
						effects.push(Effect::FocusWindow {
							window_id: *window_id,
							pid: *pid,
						});
						effects.push(Effect::PersistFrecency);
						self.hide_after_confirm(effects);
					}
					(ACTION_OPEN_FILE, ItemPayload::File { path, .. }) => {
						self.frecency.record_use(&record.id, now_secs);
						self.restore_input_source_if_needed(effects);
						effects.push(Effect::OpenFile { path: path.clone() });
						effects.push(Effect::PersistFrecency);
						self.hide_after_confirm(effects);
					}
					(ACTION_REVEAL_PATH, ItemPayload::App { path, .. } | ItemPayload::File { path, .. }) => {
						self.frecency.record_use(&record.id, now_secs);
						self.restore_input_source_if_needed(effects);
						effects.push(Effect::RevealFile { path: path.clone() });
						effects.push(Effect::PersistFrecency);
						self.hide_after_confirm(effects);
					}
					(ACTION_COPY_PATH, ItemPayload::App { path, .. } | ItemPayload::File { path, .. }) => {
						self.restore_input_source_if_needed(effects);
						effects.push(Effect::CopyText { text: path.clone() });
						self.hide_after_confirm(effects);
					}
					(ACTION_COPY_TITLE, _) => {
						self.restore_input_source_if_needed(effects);
						effects.push(Effect::CopyText {
							text: record.title.clone(),
						});
						self.hide_after_confirm(effects);
					}
					(ACTION_RUN_COMMAND, ItemPayload::Command { command_id }) => {
						self.frecency.record_use(&record.id, now_secs);
						effects.push(Effect::PersistFrecency);
						match command_id.as_str() {
							"open_settings" => {
								self.settings_open = true;
								self.restore_input_source_if_needed(effects);
								effects.push(Effect::OpenSettingsWindow);
								self.hide_after_confirm(effects);
							}
							"refresh_index" => {
								self.restore_input_source_if_needed(effects);
								effects.push(Effect::RefreshIndex);
								self.hide_after_confirm(effects);
							}
							_ => {}
						}
					}
					_ => {}
				}
			}
			ActiveEntry::Dictionary(dict_entry) => match action_id {
				ACTION_COPY_HEADWORD => {
					self.restore_input_source_if_needed(effects);
					effects.push(Effect::CopyText {
						text: dict_entry.headword,
					});
					self.hide_after_confirm(effects);
				}
				ACTION_COPY_DEFINITION => {
					self.restore_input_source_if_needed(effects);
					let text = dict_entry
						.summary()
						.map(str::to_owned)
						.or(dict_entry.raw_text)
						.unwrap_or(dict_entry.headword);
					effects.push(Effect::CopyText { text });
					self.hide_after_confirm(effects);
				}
				_ => {}
			},
		}
	}

	fn hide_after_confirm(&mut self, effects: &mut Vec<Effect>) {
		self.visible = false;
		self.close_action_menu();
		// Reset transient query and prefix mode so the next summon starts fresh.
		self.query.clear();
		self.mode = ModeId::Default;
		self.selection_pinned_by_user = false;
		self.clear_mode_async_state();
		self.entries.clear();
		self.selected_index = None;
		self.restore_input_source_if_needed(effects);
		effects.push(Effect::HidePanel);
	}

	fn switch_input_source_on_show(
		&mut self,
		current_input_source: Option<String>,
		effects: &mut Vec<Effect>,
	) {
		let Some(target_id) = self.config.panel_input_source.clone() else {
			self.saved_input_source = None;
			return;
		};
		if current_input_source.as_deref() == Some(target_id.as_str()) {
			self.saved_input_source = None;
			return;
		}
		self.saved_input_source = current_input_source.map(|previous_id| SavedInputSource {
			previous_id,
			applied_id: target_id.clone(),
		});
		effects.push(Effect::SelectInputSource {
			source_id: target_id,
		});
	}

	fn restore_input_source_if_needed(&mut self, effects: &mut Vec<Effect>) {
		if let Some(saved) = self.saved_input_source.take() {
			effects.push(Effect::RestoreInputSource {
				previous_source_id: saved.previous_id,
				expected_current_source_id: saved.applied_id,
			});
		}
	}

	fn build_detail_pane(&self) -> Option<DetailPane> {
		if !self.mode.spec().enables_split_detail {
			return None;
		}

		match self.mode {
			ModeId::Default => None,
			ModeId::Dictionary => {
				if let Some(ActiveEntry::Dictionary(entry)) = self.selected_entry() {
					return Some(DetailPane::Dictionary {
						entry: entry.clone(),
					});
				}
				if let Some(error) = &self.dict_error {
					return Some(DetailPane::Message {
						title: "Dictionary Unavailable".into(),
						body: error.clone(),
					});
				}
				if !self.query.trim().is_empty() {
					return Some(DetailPane::Message {
						title: "No Definitions Found".into(),
						body: format!("No offline entry found for \"{}\".", self.query.trim()),
					});
				}
				None
			}
			ModeId::FileSearch => {
				let Some(ActiveEntry::Indexed(hit)) = self.selected_entry() else {
					return None;
				};
				if let ItemPayload::File {
					path,
					is_dir,
					size_bytes,
					modified_unix_secs,
				} = &hit.record.payload
				{
					return Some(DetailPane::FilePreview {
						name: hit.record.title.clone(),
						path: path.clone(),
						is_dir: *is_dir,
						size_bytes: *size_bytes,
						modified_unix_secs: *modified_unix_secs,
					});
				}
				None
			}
		}
	}

	fn build_action_menu(&self) -> ActionMenuView {
		if !self.action_menu_open {
			return ActionMenuView::default();
		}
		let items = self.filtered_actions();
		let selected_index = if items.is_empty() {
			None
		} else {
			Some(self.action_menu_selected.min(items.len() - 1) as u32)
		};
		ActionMenuView {
			open: true,
			filter_query: self.action_menu_query.clone(),
			items,
			selected_index,
		}
	}

	fn build_footer_hints(&self) -> Vec<FooterHint> {
		if self.action_menu_open {
			return vec![
				FooterHint {
					key: "↩".into(),
					label: "Run Action".into(),
				},
				FooterHint {
					key: "Esc".into(),
					label: "Close Actions".into(),
				},
			];
		}

		let mut hints = Vec::new();
		if let Some(primary) = self.available_actions().into_iter().next() {
			hints.push(FooterHint {
				key: "↩".into(),
				label: primary.title,
			});
			hints.push(FooterHint {
				key: "⌘K".into(),
				label: "Actions".into(),
			});
		}
		if self.mode != ModeId::Default {
			hints.push(FooterHint {
				key: "Esc".into(),
				label: "Exit Mode".into(),
			});
		}
		hints
	}

	fn close_action_menu(&mut self) {
		self.action_menu_open = false;
		self.action_menu_query.clear();
		self.action_menu_selected = 0;
	}

	fn clear_mode_async_state(&mut self) {
		self.file_candidates.clear();
		self.dict_entries.clear();
		self.dict_error = None;
	}

	fn alloc_request_id(&mut self) -> u64 {
		let id = self.next_request_id;
		self.next_request_id = self.next_request_id.wrapping_add(1).max(1);
		id
	}
}

fn entry_id(entry: &ActiveEntry) -> &str {
	match entry {
		ActiveEntry::Indexed(hit) => &hit.record.id,
		ActiveEntry::Dictionary(dict) => &dict.headword,
	}
}

fn entry_to_row(entry: &ActiveEntry) -> ResultRow {
	match entry {
		ActiveEntry::Indexed(hit) => {
			let (kind, badge) = match hit.record.kind {
				ItemKind::App => (RowKind::App, "App"),
				ItemKind::Window => (RowKind::Window, "Window"),
				ItemKind::File => (RowKind::File, "File"),
				ItemKind::Command => (RowKind::Command, "Command"),
			};
			ResultRow {
				id: hit.record.id.clone(),
				kind,
				title: hit.record.title.clone(),
				subtitle: hit.record.subtitle.clone(),
				badge: badge.into(),
				icon_key: hit.record.icon_key.clone(),
				highlights: hit
					.title_spans
					.iter()
					.map(|r| HighlightSpan {
						start: r.start as u32,
						end: r.end as u32,
					})
					.collect(),
				matched_alias: hit.matched_alias.clone(),
			}
		}
		ActiveEntry::Dictionary(dict) => ResultRow {
			id: format!("dict:{}", dict.headword),
			kind: RowKind::DictionaryEntry,
			title: dict.headword.clone(),
			subtitle: dict.summary().map(str::to_owned),
			badge: dict.source.clone().unwrap_or_else(|| "Dict".into()),
			icon_key: "symbol:book.closed".into(),
			highlights: Vec::new(),
			matched_alias: None,
		},
	}
}

fn action(id: &str, title: &str, shortcut: Option<&str>) -> ActionItem {
	ActionItem {
		id: id.into(),
		title: title.into(),
		shortcut: shortcut.map(str::to_owned),
		destructive: false,
		children: Vec::new(),
	}
}

fn move_index(current: usize, delta: i32, len: usize) -> usize {
	if len == 0 {
		return 0;
	}
	current.saturating_add_signed(delta as isize).min(len - 1)
}

#[cfg(test)]
mod tests {
	use ashley_dict::{DictEntry, PartOfSpeechGroup, Phonetic, Sense};

	use super::*;
	use crate::config::SettingValue;

	fn app_record(id: &str, title: &str, aliases: &[&str]) -> IndexRecord {
		IndexRecord {
			id: id.into(),
			kind: ItemKind::App,
			title: title.into(),
			subtitle: Some(format!("/Applications/{title}.app")),
			aliases: aliases.iter().map(|s| (*s).to_owned()).collect(),
			icon_key: format!("app:{id}"),
			payload: ItemPayload::App {
				bundle_id: Some(id.into()),
				path: format!("/Applications/{title}.app"),
			},
		}
	}

	fn window_record(id: &str, title: &str, window_id: u64, pid: u32) -> IndexRecord {
		IndexRecord {
			id: id.into(),
			kind: ItemKind::Window,
			title: title.into(),
			subtitle: Some("Safari".into()),
			aliases: Vec::new(),
			icon_key: "app:com.apple.Safari".into(),
			payload: ItemPayload::Window {
				window_id,
				app_name: "Safari".into(),
				pid,
			},
		}
	}

	fn file_record(name: &str, path: &str) -> IndexRecord {
		IndexRecord {
			id: format!("file:{path}"),
			kind: ItemKind::File,
			title: name.into(),
			subtitle: Some(path.into()),
			aliases: Vec::new(),
			icon_key: "file:doc".into(),
			payload: ItemPayload::File {
				path: path.into(),
				is_dir: false,
				size_bytes: Some(2048),
				modified_unix_secs: Some(1_700_000_000),
			},
		}
	}

	#[test]
	fn replay_app_search_confirm_and_frecency_promotion() {
		let mut state = LauncherState::default();
		let (view, _) = state.step(InputEvent::AppsUpdated {
			items: vec![
				app_record("com.tencent.xinWeChat", "微信", &["WeChat"]),
				app_record("com.tencent.weread", "微信读书", &["WeRead"]),
			],
			now_secs: 100,
		});
		assert!(!view.visible);

		let (view, _) = state.step(InputEvent::PanelShown {
			now_secs: 100,
			current_input_source: None,
		});
		assert!(view.visible);
		assert_eq!(view.window_tier, WindowTier::Compact);

		let (view, _) = state.step(InputEvent::QueryChanged {
			text: "wx".into(),
			now_secs: 101,
		});
		assert_eq!(view.window_tier, WindowTier::Expanded);
		assert_eq!(view.results[0].title, "微信");
		assert_eq!(view.selected_index, Some(0));

		// Move selection down to 微信读书 and launch it.
		let (view, _) = state.step(InputEvent::MoveSelection { delta: 1 });
		assert_eq!(view.selected_index, Some(1));

		let (view, effects) = state.step(InputEvent::Confirm { now_secs: 102 });
		assert!(!view.visible);
		assert!(view.query.is_empty());
		assert_eq!(
			effects,
			vec![
				Effect::LaunchApp {
					path: "/Applications/微信读书.app".into(),
					bundle_id: Some("com.tencent.weread".into()),
				},
				Effect::PersistFrecency,
				Effect::HidePanel,
			]
		);
		assert_eq!(state.frecency().get("com.tencent.weread").unwrap().count, 1);
	}

	#[test]
	fn replay_dictionary_prefix_mode_split_detail_and_stale_response_drop() {
		let mut state = LauncherState::default();
		let _ = state.step(InputEvent::PanelShown {
			now_secs: 100,
			current_input_source: None,
		});

		// Typing "d ser" enters Dictionary mode and emits QueryDictionary(req 1).
		let (view, effects) = state.step(InputEvent::QueryChanged {
			text: "d ser".into(),
			now_secs: 101,
		});
		assert_eq!(view.mode, ModeId::Dictionary);
		assert_eq!(view.mode_pill.as_deref(), Some("Dictionary"));
		assert_eq!(view.query, "ser");
		assert_eq!(
			effects,
			vec![Effect::QueryDictionary {
				request_id: 1,
				query: "ser".into(),
				limit: 20,
			}]
		);

		// Typing "serendipity" issues req 2.
		let (_, effects) = state.step(InputEvent::QueryChanged {
			text: "serendipity".into(),
			now_secs: 102,
		});
		assert_eq!(
			effects,
			vec![Effect::QueryDictionary {
				request_id: 2,
				query: "serendipity".into(),
				limit: 20,
			}]
		);

		// Stale reply for req 1 must be ignored.
		let (view, _) = state.step(InputEvent::DictionaryResults {
			request_id: 1,
			entries: vec![DictEntry::plain("ser", "stale", None::<&str>)],
			error: None,
		});
		assert!(view.results.is_empty());

		// Fresh reply for req 2 populates results and the horizontal split detail pane.
		let entry = DictEntry {
			headword: "serendipity".into(),
			phonetics: vec![Phonetic::new(Some("US"), "/ˌsɛr.ənˈdɪp.ə.ti/")],
			groups: vec![PartOfSpeechGroup::new(
				"noun",
				vec![Sense::new("Finding valuable things by chance.")],
			)],
			source: Some("System Dictionary".into()),
			raw_text: None,
		};
		let (view, _) = state.step(InputEvent::DictionaryResults {
			request_id: 2,
			entries: vec![entry.clone()],
			error: None,
		});
		assert_eq!(view.results.len(), 1);
		assert_eq!(view.window_tier, WindowTier::Expanded);
		assert_eq!(view.detail_pane, Some(DetailPane::Dictionary { entry }));

		// Escape clears query first, second Escape exits Dictionary mode, third hides panel.
		let (view, effects) = state.step(InputEvent::Cancel);
		assert!(view.query.is_empty());
		assert_eq!(view.mode, ModeId::Dictionary);
		assert!(effects.is_empty());

		let (view, effects) = state.step(InputEvent::Cancel);
		assert_eq!(view.mode, ModeId::Default);
		assert!(effects.is_empty());

		let (view, effects) = state.step(InputEvent::Cancel);
		assert!(!view.visible);
		assert_eq!(effects, vec![Effect::HidePanel]);
	}

	#[test]
	fn replay_file_mode_preview_and_action_menu_navigation() {
		let mut state = LauncherState::default();
		let _ = state.step(InputEvent::PanelShown {
			now_secs: 100,
			current_input_source: None,
		});

		let (view, effects) = state.step(InputEvent::QueryChanged {
			text: "f todo".into(),
			now_secs: 101,
		});
		assert_eq!(view.mode, ModeId::FileSearch);
		assert!(matches!(
			effects[0],
			Effect::SearchFiles { request_id: 1, .. }
		));

		let (view, _) = state.step(InputEvent::FileSearchResults {
			request_id: 1,
			items: vec![file_record("todo.md", "/Users/dev/todo.md")],
			now_secs: 102,
		});
		assert!(matches!(
			view.detail_pane,
			Some(DetailPane::FilePreview { ref name, .. }) if name == "todo.md"
		));

		// Open action menu, filter for "Copy", and confirm.
		let (view, _) = state.step(InputEvent::ToggleActionMenu);
		assert!(view.action_menu.open);
		assert_eq!(view.action_menu.items.len(), 3);

		let (view, _) = state.step(InputEvent::ActionMenuQueryChanged {
			text: "copy".into(),
		});
		assert_eq!(view.action_menu.items.len(), 1);
		assert_eq!(view.action_menu.items[0].id, ACTION_COPY_PATH);

		let (view, effects) = state.step(InputEvent::Confirm { now_secs: 103 });
		assert!(!view.action_menu.open);
		assert_eq!(
			effects,
			vec![
				Effect::CopyText {
					text: "/Users/dev/todo.md".into(),
				},
				Effect::HidePanel,
			]
		);
	}

	#[test]
	fn replay_window_switching_and_settings_schema_updates() {
		let mut state = LauncherState::default();
		let _ = state.step(InputEvent::WindowsUpdated {
			items: vec![window_record("win:42", "Rust Docs", 42, 900)],
			now_secs: 100,
		});
		let (view, _) = state.step(InputEvent::PanelShown {
			now_secs: 100,
			current_input_source: None,
		});
		assert_eq!(view.results[0].kind, RowKind::Window);

		let (_, effects) = state.step(InputEvent::Confirm { now_secs: 101 });
		assert_eq!(
			effects,
			vec![
				Effect::FocusWindow {
					window_id: 42,
					pid: 900,
				},
				Effect::PersistFrecency,
				Effect::HidePanel,
			]
		);

		// Open settings, apply valid update, then invalid update.
		let (view, effects) = state.step(InputEvent::OpenSettings);
		assert!(view.settings_open);
		assert!(view.settings_schema.is_some());
		assert_eq!(effects, vec![Effect::OpenSettingsWindow]);

		let (view, effects) = state.step(InputEvent::UpdateSetting {
			key: "appearance.font_size".into(),
			value: SettingValue::Int(16),
		});
		assert!(view.status_message.is_none());
		assert!(matches!(effects.as_slice(), [Effect::PersistConfig { .. }]));

		let (view, effects) = state.step(InputEvent::UpdateSetting {
			key: "appearance.font_size".into(),
			value: SettingValue::Int(99),
		});
		assert!(view.status_message.is_some());
		assert!(effects.is_empty());
	}

	#[test]
	fn background_refresh_keeps_top_selection_until_user_moves_it() {
		let mut frecency = FrecencyStore::default();
		frecency.record_use("cmd:open-settings", 100);
		let mut state = LauncherState::with_frecency(Config::default(), frecency);

		// Before windows finish loading, only the previously used command appears.
		let (view, _) = state.step(InputEvent::PanelShown {
			now_secs: 101,
			current_input_source: None,
		});
		assert_eq!(view.results.len(), 1);
		assert_eq!(view.results[0].id, "cmd:open-settings");
		assert_eq!(view.selected_index, Some(0));

		// When open windows arrive asynchronously, selection must stay on the top result
		// rather than chasing the command down to the bottom of the list.
		let (view, _) = state.step(InputEvent::WindowsUpdated {
			items: vec![
				window_record("win:1", "Alpha", 1, 100),
				window_record("win:2", "Beta", 2, 101),
				window_record("win:3", "Gamma", 3, 102),
			],
			now_secs: 102,
		});
		assert_eq!(view.results.len(), 4);
		assert_eq!(view.results[0].id, "win:1");
		assert_eq!(view.results[3].id, "cmd:open-settings");
		assert_eq!(view.selected_index, Some(0));

		// Once the user moves selection to Beta, a subsequent background refresh preserves it.
		let (view, _) = state.step(InputEvent::MoveSelection { delta: 1 });
		assert_eq!(view.selected_index, Some(1));
		assert_eq!(view.results[1].id, "win:2");

		let (view, _) = state.step(InputEvent::WindowsUpdated {
			items: vec![
				window_record("win:0", "Aardvark", 0, 99),
				window_record("win:1", "Alpha", 1, 100),
				window_record("win:2", "Beta", 2, 101),
				window_record("win:3", "Gamma", 3, 102),
			],
			now_secs: 103,
		});
		assert_eq!(view.selected_index, Some(2));
		assert_eq!(view.results[2].id, "win:2");

		// Typing a query resets selection back to the top match.
		let (view, _) = state.step(InputEvent::QueryChanged {
			text: "a".into(),
			now_secs: 104,
		});
		assert_eq!(view.selected_index, Some(0));
	}

	#[test]
	fn panel_input_source_switches_on_show_and_restores_before_confirm_or_hide() {
		let config = Config {
			panel_input_source: Some("com.apple.keylayout.ABC".into()),
			..Config::default()
		};
		let mut state = LauncherState::new(config);
		let _ = state.step(InputEvent::AppsUpdated {
			items: vec![app_record("com.apple.Safari", "Safari", &[])],
			now_secs: 100,
		});

		// Opening while already on the target input source is a no-op.
		let (_, effects) = state.step(InputEvent::PanelShown {
			now_secs: 100,
			current_input_source: Some("com.apple.keylayout.ABC".into()),
		});
		assert!(effects.is_empty());
		let (_, effects) = state.step(InputEvent::PanelHidden);
		assert!(effects.is_empty());

		// Opening from a Chinese IME switches to ABC and restores on dismiss.
		let (_, effects) = state.step(InputEvent::PanelShown {
			now_secs: 101,
			current_input_source: Some("com.apple.inputmethod.SCIM.ITABC".into()),
		});
		assert_eq!(
			effects,
			vec![Effect::SelectInputSource {
				source_id: "com.apple.keylayout.ABC".into(),
			}]
		);

		// A duplicate PanelShown while already visible must not overwrite the saved source.
		let (_, effects) = state.step(InputEvent::PanelShown {
			now_secs: 102,
			current_input_source: Some("com.apple.keylayout.ABC".into()),
		});
		assert!(effects.is_empty());

		// Cancelling an active query keeps the panel open without restoring yet.
		let (_, _) = state.step(InputEvent::QueryChanged {
			text: "saf".into(),
			now_secs: 103,
		});
		let (view, effects) = state.step(InputEvent::Cancel);
		assert!(view.visible);
		assert!(effects.is_empty());

		// Confirming an app restores the previous input source BEFORE launching the app.
		let (_, _) = state.step(InputEvent::QueryChanged {
			text: "saf".into(),
			now_secs: 104,
		});
		let (view, effects) = state.step(InputEvent::Confirm { now_secs: 105 });
		assert!(!view.visible);
		assert_eq!(
			effects,
			vec![
				Effect::RestoreInputSource {
					previous_source_id: "com.apple.inputmethod.SCIM.ITABC".into(),
					expected_current_source_id: "com.apple.keylayout.ABC".into(),
				},
				Effect::LaunchApp {
					path: "/Applications/Safari.app".into(),
					bundle_id: Some("com.apple.Safari".into()),
				},
				Effect::PersistFrecency,
				Effect::HidePanel,
			]
		);

		// A subsequent PanelHidden must not emit a duplicate restore.
		let (_, effects) = state.step(InputEvent::PanelHidden);
		assert!(effects.is_empty());

		// Opening again and dismissing via Cancel on empty query restores before HidePanel.
		let (_, _) = state.step(InputEvent::PanelShown {
			now_secs: 106,
			current_input_source: Some("im.rime.inputmethod.Squirrel.Hans".into()),
		});
		let (_, effects) = state.step(InputEvent::Cancel);
		assert_eq!(
			effects,
			vec![
				Effect::RestoreInputSource {
					previous_source_id: "im.rime.inputmethod.Squirrel.Hans".into(),
					expected_current_source_id: "com.apple.keylayout.ABC".into(),
				},
				Effect::HidePanel,
			]
		);
	}

	#[test]
	fn empty_query_visibility_toggles_control_default_list_and_compact_tier() {
		let mut frecency = FrecencyStore::default();
		frecency.record_use("com.apple.Safari", 100);

		let mut state = LauncherState::with_frecency(Config::default(), frecency);
		let _ = state.step(InputEvent::AppsUpdated {
			items: vec![app_record("com.apple.Safari", "Safari", &[])],
			now_secs: 100,
		});
		let _ = state.step(InputEvent::WindowsUpdated {
			items: vec![window_record("win:42", "Rust Docs", 42, 900)],
			now_secs: 100,
		});

		// Default: both open windows and recent apps appear on an empty query.
		let (view, _) = state.step(InputEvent::PanelShown {
			now_secs: 101,
			current_input_source: None,
		});
		assert_eq!(view.window_tier, WindowTier::Expanded);
		assert_eq!(
			view
				.results
				.iter()
				.map(|r| r.id.as_str())
				.collect::<Vec<_>>(),
			vec!["win:42", "com.apple.Safari"]
		);

		// Disable empty-query windows: only recent apps remain, while typed search still finds windows.
		let (view, _) = state.step(InputEvent::UpdateSetting {
			key: "general.show_windows_on_empty_query".into(),
			value: SettingValue::Bool(false),
		});
		assert_eq!(view.window_tier, WindowTier::Expanded);
		assert_eq!(
			view
				.results
				.iter()
				.map(|r| r.id.as_str())
				.collect::<Vec<_>>(),
			vec!["com.apple.Safari"]
		);

		let (view, _) = state.step(InputEvent::QueryChanged {
			text: "rust".into(),
			now_secs: 102,
		});
		assert_eq!(view.results.len(), 1);
		assert_eq!(view.results[0].id, "win:42");

		// Clearing the query returns to recent-only empty state.
		let (view, _) = state.step(InputEvent::Cancel);
		assert_eq!(
			view
				.results
				.iter()
				.map(|r| r.id.as_str())
				.collect::<Vec<_>>(),
			vec!["com.apple.Safari"]
		);

		// Disable recent items too: empty query collapses to Compact tier, even after window refreshes.
		let (view, _) = state.step(InputEvent::UpdateSetting {
			key: "general.show_recent_on_empty_query".into(),
			value: SettingValue::Bool(false),
		});
		assert!(view.results.is_empty());
		assert_eq!(view.window_tier, WindowTier::Compact);

		let (view, _) = state.step(InputEvent::WindowsUpdated {
			items: vec![window_record("win:99", "Another Window", 99, 901)],
			now_secs: 103,
		});
		assert!(view.results.is_empty());
		assert_eq!(view.window_tier, WindowTier::Compact);

		// Re-enabling windows only shows open windows without recent apps.
		let (view, _) = state.step(InputEvent::UpdateSetting {
			key: "general.show_windows_on_empty_query".into(),
			value: SettingValue::Bool(true),
		});
		assert_eq!(view.window_tier, WindowTier::Expanded);
		assert_eq!(
			view
				.results
				.iter()
				.map(|r| r.id.as_str())
				.collect::<Vec<_>>(),
			vec!["win:99"]
		);
	}

	#[test]
	fn move_selection_clamps_at_list_bounds_without_wrapping() {
		let mut state = LauncherState::default();
		let _ = state.step(InputEvent::AppsUpdated {
			items: vec![
				app_record("com.example.foo1", "FooAlpha", &[]),
				app_record("com.example.foo2", "FooBeta", &[]),
				app_record("com.example.foo3", "FooGamma", &[]),
			],
			now_secs: 100,
		});
		let _ = state.step(InputEvent::PanelShown {
			now_secs: 100,
			current_input_source: None,
		});
		let (view, _) = state.step(InputEvent::QueryChanged {
			text: "foo".into(),
			now_secs: 101,
		});
		assert_eq!(view.results.len(), 3);
		assert_eq!(view.selected_index, Some(0));

		// Pressing Up at the first item is a no-op and does not wrap to the bottom.
		let (view, _) = state.step(InputEvent::MoveSelection { delta: -1 });
		assert_eq!(view.selected_index, Some(0));

		// Moving down stops at the last item without wrapping back to the top.
		let (view, _) = state.step(InputEvent::MoveSelection { delta: 1 });
		assert_eq!(view.selected_index, Some(1));
		let (view, _) = state.step(InputEvent::MoveSelection { delta: 1 });
		assert_eq!(view.selected_index, Some(2));
		let (view, _) = state.step(InputEvent::MoveSelection { delta: 1 });
		assert_eq!(view.selected_index, Some(2));

		// Moving up returns to the top and clamps at index 0.
		let (view, _) = state.step(InputEvent::MoveSelection { delta: -2 });
		assert_eq!(view.selected_index, Some(0));
		let (view, _) = state.step(InputEvent::MoveSelection { delta: -1 });
		assert_eq!(view.selected_index, Some(0));

		// Action menu navigation also clamps at both ends.
		let (view, _) = state.step(InputEvent::ToggleActionMenu);
		assert!(view.action_menu.open);
		assert_eq!(view.action_menu.items.len(), 3);
		assert_eq!(view.action_menu.selected_index, Some(0));

		let (view, _) = state.step(InputEvent::MoveSelection { delta: -1 });
		assert_eq!(view.action_menu.selected_index, Some(0));

		let (view, _) = state.step(InputEvent::MoveSelection { delta: 2 });
		assert_eq!(view.action_menu.selected_index, Some(2));
		let (view, _) = state.step(InputEvent::MoveSelection { delta: 1 });
		assert_eq!(view.action_menu.selected_index, Some(2));
	}

	#[test]
	fn move_up_at_top_does_not_pin_selection_across_background_refresh() {
		let mut frecency = FrecencyStore::default();
		frecency.record_use("cmd:open-settings", 100);
		let mut state = LauncherState::with_frecency(Config::default(), frecency);

		let (view, _) = state.step(InputEvent::PanelShown {
			now_secs: 101,
			current_input_source: None,
		});
		assert_eq!(view.selected_index, Some(0));
		assert_eq!(view.results[0].id, "cmd:open-settings");

		// A clamped Up at index 0 must not pin the top item.
		let (view, _) = state.step(InputEvent::MoveSelection { delta: -1 });
		assert_eq!(view.selected_index, Some(0));

		let (view, _) = state.step(InputEvent::WindowsUpdated {
			items: vec![window_record("win:1", "Alpha", 1, 100)],
			now_secs: 102,
		});
		assert_eq!(view.selected_index, Some(0));
		assert_eq!(view.results[0].id, "win:1");
	}
}
