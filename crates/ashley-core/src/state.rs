//! Pure launcher state machine transition logic.
//!
//! Holds the current mode, query, result list, selection index, context menu
//! state, and detail pane visibility. Transitions are deterministic and free
//! of OS calls, so interaction flows are testable as plain data in and out.

use ashley_calc::{
	CalcError, Engine as CalcEngine, EvalContext, EvalResult, ExchangeRates, ExternalDataKind,
	InputTriviality,
};
use ashley_dict::DictEntry;
use ashley_match::{MatchConfig, MatchProfile, Matcher};

use crate::config::{Config, InputSource};
use crate::effect::Effect;
use crate::event::{FilePathMatchKind, InputEvent};
use crate::history::{HistoryEvent, HistoryStore, RecentFile};
use crate::index::{
	EmptyQueryOptions, FrecencyEvent, FrecencyStore, IndexRecord, ItemKind, ItemPayload, SearchHit,
	SearchIndex,
};
use crate::mode::{ModeId, parse_prefix};
use crate::view::{
	ActionItem, ActionMenuView, DetailPane, FooterAction, FooterHint, HighlightSpan, ResultRow,
	RowKind, ViewState, WindowTier,
};

// Action IDs shared between view generation and action dispatch.
const ACTION_LAUNCH_APP: &str = "app.launch";
const ACTION_REVEAL_PATH: &str = "path.reveal";
const ACTION_COPY_PATH: &str = "path.copy";
const ACTION_FOCUS_WINDOW: &str = "window.focus";
const ACTION_COPY_TITLE: &str = "item.copy_title";
const ACTION_OPEN_FILE: &str = "file.open";
const ACTION_OPEN_SYSTEM_SETTING: &str = "system_setting.open";
const ACTION_COPY_URL: &str = "url.copy";
const ACTION_RUN_COMMAND: &str = "command.run";
const ACTION_EJECT_DISK: &str = "disk.eject";
const ACTION_COPY_HEADWORD: &str = "dict.copy_headword";
const ACTION_COPY_DEFINITION: &str = "dict.copy_definition";
const ACTION_CALC_COPY_RESULT: &str = "calc.copy_result";
const ACTION_CALC_COPY_VALUE: &str = "calc.copy_value";
const ACTION_CALC_COPY_EXPRESSION: &str = "calc.copy_expression";
const ACTION_CALC_RETRY_RATES: &str = "calc.retry_rates";
const ACTION_REMOVE_FROM_HISTORY: &str = "history.remove";
const ACTION_RESET_RANKING: &str = "ranking.reset";

const CALC_ROW_ID: &str = "calc:result";
/// Minimum cooldown in seconds before retrying a failed exchange-rate fetch automatically.
const EXCHANGE_RATES_RETRY_COOLDOWN_SECS: u64 = 60;
/// Maximum entries requested when listing a directory or prefix-matching a path in file mode.
const FILE_PATH_MATCH_LIMIT: u32 = 500;

/// Status or error row shown in place of a computed calculator value.
#[derive(Debug, Clone)]
enum CalcStatusEntry {
	/// Exchange rates are being fetched for a currency expression.
	LoadingExchangeRates { expression: String },
	/// Fetching exchange rates failed; user can retry.
	ExchangeRatesUnavailable {
		expression: String,
		error: Option<String>,
	},
	/// Expression combined or converted incompatible units (for example, `1 usd in kg`).
	IncompatibleUnits { expression: String },
}

/// Backing item for one displayed row in the current result list.
#[derive(Debug, Clone)]
enum ActiveEntry {
	Indexed(SearchHit),
	Dictionary(DictEntry),
	Calculator(EvalResult),
	CalculatorStatus(CalcStatusEntry),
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
	calc_engine: CalcEngine,
	calc_context: EvalContext,
	exchange_rates_in_flight: bool,
	exchange_rates_error: Option<String>,
	last_exchange_rates_failure_secs: Option<u64>,
	pending_exchange_rates_fetch: bool,
	index: SearchIndex,
	frecency: FrecencyStore,
	pending_frecency_events: Vec<FrecencyEvent>,
	history: HistoryStore,
	pending_history_events: Vec<HistoryEvent>,
	history_cursor: Option<usize>,
	last_now_secs: u64,
	visible: bool,
	window_switcher_session: bool,
	mode: ModeId,
	query: String,
	entries: Vec<ActiveEntry>,
	selected_index: Option<usize>,
	selection_pinned_by_user: bool,
	file_candidates: Vec<IndexRecord>,
	file_path_candidates: Vec<IndexRecord>,
	file_path_kind: Option<FilePathMatchKind>,
	file_path_home_dir: Option<String>,
	file_path_loading: bool,
	dict_entries: Vec<DictEntry>,
	dict_error: Option<String>,
	dict_loading: bool,
	dict_had_empty_result: bool,
	suppressed_dict_history_headwords: Vec<String>,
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
		Self::with_persisted(config, FrecencyStore::new(), HistoryStore::new())
	}

	/// Creates a launcher state machine seeded with persisted configuration and frecency data.
	pub fn with_frecency(config: Config, frecency: FrecencyStore) -> Self {
		Self::with_persisted(config, frecency, HistoryStore::new())
	}

	/// Creates a launcher state machine seeded with persisted configuration, frecency,
	/// and history data.
	pub fn with_persisted(
		mut config: Config,
		frecency: FrecencyStore,
		history: HistoryStore,
	) -> Self {
		config.normalize();
		Self {
			config,
			calc_engine: CalcEngine::new(),
			calc_context: EvalContext::default(),
			exchange_rates_in_flight: false,
			exchange_rates_error: None,
			last_exchange_rates_failure_secs: None,
			pending_exchange_rates_fetch: false,
			index: SearchIndex::new(),
			frecency,
			pending_frecency_events: Vec::new(),
			history,
			pending_history_events: Vec::new(),
			history_cursor: None,
			last_now_secs: 0,
			visible: false,
			window_switcher_session: false,
			mode: ModeId::Default,
			query: String::new(),
			entries: Vec::new(),
			selected_index: None,
			selection_pinned_by_user: false,
			file_candidates: Vec::new(),
			file_path_candidates: Vec::new(),
			file_path_kind: None,
			file_path_home_dir: None,
			file_path_loading: false,
			dict_entries: Vec::new(),
			dict_error: None,
			dict_loading: false,
			dict_had_empty_result: false,
			suppressed_dict_history_headwords: Vec::new(),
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

	/// Replaces the active configuration (for example, after reloading `config.toml`)
	/// and recomputes visible entries when the panel is open.
	pub fn replace_config(&mut self, mut config: Config) {
		config.normalize();
		self.config = config;
		if self.visible {
			self.recompute_entries(self.last_now_secs);
		}
	}

	/// Returns the current transparent frecency store.
	pub fn frecency(&self) -> &FrecencyStore {
		&self.frecency
	}

	/// Drains unsaved [`FrecencyEvent`] deltas recorded since the last persistence call.
	pub fn take_pending_frecency_events(&mut self) -> Vec<FrecencyEvent> {
		std::mem::take(&mut self.pending_frecency_events)
	}

	/// Prepends unsaved [`FrecencyEvent`] deltas back into the queue after a persistence error.
	pub fn restore_pending_frecency_events(&mut self, mut failed: Vec<FrecencyEvent>) {
		failed.append(&mut self.pending_frecency_events);
		self.pending_frecency_events = failed;
	}

	/// Replaces the in-memory frecency store with a freshly synced snapshot, re-applying any
	/// local events still queued for persistence.
	pub fn replace_frecency(&mut self, mut frecency: FrecencyStore) {
		for event in &self.pending_frecency_events {
			frecency.apply_event(event.clone());
		}
		self.frecency = frecency;
	}

	/// Returns the current persisted query history and prefix-mode recent item store.
	pub fn history(&self) -> &HistoryStore {
		&self.history
	}

	/// Drains unsaved [`HistoryEvent`] deltas recorded since the last persistence call.
	pub fn take_pending_history_events(&mut self) -> Vec<HistoryEvent> {
		std::mem::take(&mut self.pending_history_events)
	}

	/// Prepends unsaved [`HistoryEvent`] deltas back into the queue after a persistence error.
	pub fn restore_pending_history_events(&mut self, mut failed: Vec<HistoryEvent>) {
		failed.append(&mut self.pending_history_events);
		self.pending_history_events = failed;
	}

	/// Replaces the in-memory history store with a freshly synced snapshot, re-applying any
	/// local events still queued for persistence.
	pub fn replace_history(&mut self, mut history: HistoryStore) {
		for event in &self.pending_history_events {
			history.apply_event(event.clone());
		}
		self.history = history;
	}

	/// Updates the cached currency exchange-rate snapshot used by inline calculator evaluation.
	pub fn set_exchange_rates(&mut self, rates: ExchangeRates) {
		self.calc_context.exchange_rates = Some(rates);
		if self.mode == ModeId::Default && !self.query.trim().is_empty() {
			self.recompute_entries(self.last_now_secs);
		}
	}

	/// Updates locale-sensitive built-in command aliases to match the OS preferred
	/// language list (for example, macOS `CFLocaleCopyPreferredLanguages`).
	pub fn set_preferred_languages<S: AsRef<str>>(&mut self, preferred_languages: &[S]) {
		self
			.index
			.set_commands(crate::index::default_commands_for_languages(
				preferred_languages,
			));
		if self.visible {
			self.recompute_entries(self.last_now_secs);
		}
	}

	/// Returns the currently tracked focused OS window identifier, if any.
	pub fn focused_window_id(&self) -> Option<u64> {
		self.index.focused_window_id()
	}

	/// Returns observed MRU window identifiers not yet present in the cached window list.
	pub fn uncached_mru_window_ids(&self) -> Vec<u64> {
		self.index.uncached_mru_window_ids()
	}

	/// Records the currently focused OS window without building a [`ViewState`] snapshot.
	///
	/// Intended for background focus tracking while the panel is hidden; if the
	/// panel is currently visible in a window-listing mode outside an active
	/// quick-switcher session, refreshes the visible entry list as well.
	pub fn record_window_focus(&mut self, window_id: Option<u64>) -> bool {
		let changed = self.index.record_window_focus(window_id);
		if changed
			&& self.visible
			&& !self.window_switcher_session
			&& matches!(self.mode, ModeId::Default | ModeId::Windows)
		{
			self.recompute_entries(self.last_now_secs);
		}
		changed
	}

	/// Records an observed OS keyboard input source change without building a [`ViewState`] snapshot.
	///
	/// Clears any pending automatic restore once the active source diverges from
	/// the input source Ashley selected on open, so switching away and later
	/// switching back preserves the user's explicit choice on dismiss.
	/// Returns `true` when a pending restore was cleared.
	pub fn record_input_source_change(&mut self, source_id: &str) -> bool {
		if self.visible
			&& let Some(saved) = &self.saved_input_source
			&& source_id != saved.applied_id
		{
			self.saved_input_source = None;
			return true;
		}
		false
	}

	/// Produces the current [`ViewState`] snapshot without mutating state.
	pub fn view_state(&self) -> ViewState {
		let spec = self.mode.spec();
		let show_sections = self.mode == ModeId::Windows
			|| (self.mode == ModeId::Default && self.query.trim().is_empty());
		let mut prev_section: Option<RowSectionGroup> = None;
		let results: Vec<ResultRow> = self
			.entries
			.iter()
			.enumerate()
			.map(|(idx, entry)| {
				let section_header = if show_sections {
					let (group, label) = entry_section_group(entry, idx > 0);
					if prev_section != Some(group) {
						prev_section = Some(group);
						label
					} else {
						None
					}
				} else {
					None
				};
				entry_to_row(
					entry,
					spec.show_row_badges,
					spec.show_row_icons,
					section_header,
				)
			})
			.collect();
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

		let placeholder = if self.mode == ModeId::Eject && !self.index.has_disks() {
			"No ejectable disks".into()
		} else {
			spec.placeholder
		};

		ViewState {
			visible: self.visible,
			mode: self.mode,
			mode_pill: spec.pill,
			query: self.query.clone(),
			placeholder,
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
				self.last_now_secs = now_secs;
				let was_visible = self.visible;
				self.visible = true;
				self.window_switcher_session = false;
				self.close_action_menu();
				self.history_cursor = None;
				self.selection_pinned_by_user = false;
				if !was_visible {
					self.switch_input_source_on_show(current_input_source, &mut effects);
				}
				self.recompute_entries(now_secs);
			}
			InputEvent::PanelHidden => {
				self.record_session_history_on_dismiss(&mut effects);
				self.visible = false;
				self.reset_transient_session();
				self.restore_input_source_if_needed(&mut effects);
			}
			InputEvent::QueryChanged { text, now_secs } => {
				self.last_now_secs = now_secs;
				self.close_action_menu();
				self.history_cursor = None;
				self.selection_pinned_by_user = false;
				self.handle_query_changed(text, now_secs, &mut effects);
			}
			InputEvent::Navigate { delta } => {
				self.handle_navigate(delta);
			}
			InputEvent::SelectIndex { index } => {
				let idx = index as usize;
				if self.action_menu_open {
					let count = self.filtered_actions().len();
					if idx < count {
						self.action_menu_selected = idx;
					}
				} else if idx < self.entries.len() {
					self.history_cursor = None;
					self.selected_index = Some(idx);
					self.selection_pinned_by_user = true;
				}
			}
			InputEvent::Confirm { now_secs } => {
				self.last_now_secs = now_secs;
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
				} else if self.window_switcher_session {
					self.hide_after_confirm(&mut effects);
				}
			}
			InputEvent::CompleteSelection { now_secs } => {
				self.last_now_secs = now_secs;
				self.complete_selected_path(now_secs, &mut effects);
			}
			InputEvent::Cancel => {
				if self.action_menu_open {
					self.close_action_menu();
				} else {
					self.record_session_history_on_dismiss(&mut effects);
					self.visible = false;
					self.reset_transient_session();
					self.restore_input_source_if_needed(&mut effects);
					effects.push(Effect::HidePanel);
				}
			}
			InputEvent::BackspaceOnEmpty => {
				if self.query.is_empty() && self.mode != ModeId::Default {
					self.close_action_menu();
					self.mode = ModeId::Default;
					self.history_cursor = None;
					self.selection_pinned_by_user = false;
					self.clear_mode_async_state();
					self.recompute_entries(self.last_now_secs);
				}
			}
			InputEvent::EnterMode { mode, now_secs } => {
				self.last_now_secs = now_secs;
				self.record_active_dictionary_lookup(&mut effects);
				self.close_action_menu();
				self.mode = mode;
				self.query.clear();
				self.history_cursor = None;
				self.selection_pinned_by_user = false;
				self.clear_mode_async_state();
				self.dispatch_mode_query(&mut effects);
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
				self.last_now_secs = now_secs;
				self.close_action_menu();
				self.execute_action(&action_id, now_secs, &mut effects);
			}
			InputEvent::OpenSettings { group } => {
				self.settings_open = true;
				self.restore_input_source_if_needed(&mut effects);
				effects.push(Effect::OpenSettingsWindow { group });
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
					self.recompute_entries(self.last_now_secs);
				}
				Err(err) => {
					self.status_message = Some(err.to_string());
				}
			},
			InputEvent::AppsUpdated { items, now_secs } => {
				self.last_now_secs = now_secs;
				self.index.set_apps(items);
				if self.visible && self.mode == ModeId::Default {
					self.recompute_entries(now_secs);
				}
			}
			InputEvent::SystemSettingsUpdated { items, now_secs } => {
				self.last_now_secs = now_secs;
				self.index.set_system_settings(items);
				if self.visible && self.mode == ModeId::Default {
					self.recompute_entries(now_secs);
				}
			}
			InputEvent::WindowsUpdated { items, now_secs } => {
				self.last_now_secs = now_secs;
				self.index.set_windows(items);
				if self.visible && matches!(self.mode, ModeId::Default | ModeId::Windows) {
					self.recompute_entries(now_secs);
				}
			}
			InputEvent::WindowsPruned {
				mut live_window_ids,
				now_secs,
			} => {
				self.last_now_secs = now_secs;
				if self.index.prune_windows(&mut live_window_ids)
					&& self.visible
					&& matches!(self.mode, ModeId::Default | ModeId::Windows)
				{
					self.recompute_entries(now_secs);
				}
			}
			InputEvent::WindowsSynced {
				mut live_window_ids,
				candidate_windows,
				focus_update,
				active_space_ids,
				now_secs,
			} => {
				self.last_now_secs = now_secs;
				if self.index.sync_windows_fast(
					&mut live_window_ids,
					candidate_windows,
					focus_update,
					&active_space_ids,
				) && self.visible
					&& matches!(self.mode, ModeId::Default | ModeId::Windows)
				{
					self.recompute_entries(now_secs);
				}
			}
			InputEvent::WindowFocusChanged { window_id } => {
				self.record_window_focus(window_id);
			}
			InputEvent::WindowSwitcherStep { delta, now_secs } => {
				self.last_now_secs = now_secs;
				self.handle_window_switcher_step(delta, now_secs);
			}
			InputEvent::FileSearchResults {
				request_id,
				items,
				now_secs,
			} => {
				self.last_now_secs = now_secs;
				if request_id == self.latest_file_request_id
					&& self.mode == ModeId::FileSearch
					&& !is_file_path_query(&self.query)
				{
					self.file_candidates = items;
					self.recompute_entries(now_secs);
				}
			}
			InputEvent::FilePathResults {
				request_id,
				kind,
				home_dir,
				items,
				now_secs,
			} => {
				self.last_now_secs = now_secs;
				if request_id == self.latest_file_request_id
					&& self.mode == ModeId::FileSearch
					&& is_file_path_query(&self.query)
				{
					self.file_path_loading = false;
					self.file_path_kind = Some(kind);
					self.file_path_home_dir = home_dir;
					self.file_path_candidates = items;
					self.recompute_entries(now_secs);
				}
			}
			InputEvent::DictionaryResults {
				request_id,
				entries,
				error,
			} => {
				if request_id == self.latest_dict_request_id && self.mode == ModeId::Dictionary {
					self.dict_loading = false;
					self.dict_had_empty_result = error.is_none() && entries.is_empty();
					self.dict_entries = entries;
					self.dict_error = error;
					self.recompute_entries(self.last_now_secs);
				}
			}
			InputEvent::DisksUpdated { items, now_secs } => {
				self.last_now_secs = now_secs;
				self.index.set_disks(items);
				if self.visible && self.mode == ModeId::Eject {
					self.recompute_entries(now_secs);
				}
			}
			InputEvent::InputSourcesUpdated { sources } => {
				self.input_sources = sources;
			}
			InputEvent::InputSourceChanged { source_id } => {
				self.record_input_source_change(&source_id);
			}
			InputEvent::ExchangeRatesUpdated {
				rates,
				error,
				now_secs,
			} => {
				self.last_now_secs = now_secs;
				self.exchange_rates_in_flight = false;
				if let Some(rates) = rates {
					self.calc_context.exchange_rates = Some(rates);
					self.exchange_rates_error = None;
					self.last_exchange_rates_failure_secs = None;
				} else {
					self.exchange_rates_error =
						Some(error.unwrap_or_else(|| "Unable to load exchange rates".into()));
					self.last_exchange_rates_failure_secs = Some(now_secs);
				}
				if self.mode == ModeId::Default && !self.query.trim().is_empty() {
					self.recompute_entries(now_secs);
				}
				// Never immediately re-emit a fetch in direct response to a completed update.
				self.pending_exchange_rates_fetch = false;
			}
		}

		self.flush_calc_effects(&mut effects);

		(self.view_state(), effects)
	}

	fn handle_navigate(&mut self, delta: i32) {
		if delta == 0 {
			return;
		}
		if self.action_menu_open {
			let count = self.filtered_actions().len();
			if count > 0 {
				let current = self.action_menu_selected.min(count - 1);
				self.action_menu_selected = move_index(current, delta, count);
			}
			return;
		}

		if self.mode == ModeId::Default {
			if let Some(cursor) = self.history_cursor {
				self.step_query_history(cursor, delta);
				return;
			}

			// Enter shell-style history browsing only on Up from an empty default query
			// while already at the first item (or when the list is empty).
			if delta < 0
				&& self.query.is_empty()
				&& self.selected_index.unwrap_or(0) == 0
				&& !self.history.queries().is_empty()
			{
				self.history_cursor = Some(0);
				self.query = self.history.queries()[0].clone();
				self.selection_pinned_by_user = false;
				self.recompute_entries(self.last_now_secs);
				return;
			}
		}

		if !self.entries.is_empty() {
			let current = self.selected_index.unwrap_or(0);
			let next = if self.window_switcher_session {
				move_index_wrapping(current, delta, self.entries.len())
			} else {
				move_index(current, delta, self.entries.len())
			};
			if self.selected_index != Some(next) {
				self.selected_index = Some(next);
				self.selection_pinned_by_user = true;
			}
		}
	}

	fn handle_window_switcher_step(&mut self, delta: i32, now_secs: u64) {
		if !self.window_switcher_session {
			self.close_action_menu();
			self.window_switcher_session = true;
			self.visible = true;
			self.mode = ModeId::Windows;
			self.query.clear();
			self.history_cursor = None;
			self.selection_pinned_by_user = false;
			self.clear_mode_async_state();
			self.recompute_entries(now_secs);

			if self.entries.is_empty() {
				self.selected_index = None;
			} else if self.entries.len() == 1 {
				self.selected_index = Some(0);
				self.selection_pinned_by_user = true;
			} else {
				let current_space_count = self
					.entries
					.iter()
					.take_while(|entry| entry_is_current_space_window(entry))
					.count();
				let current_is_first = self.index.focused_window_id().is_some_and(|focused_id| {
					matches!(
						self.entries.first(),
						Some(ActiveEntry::Indexed(hit))
							if matches!(
								hit.record.payload,
								ItemPayload::Window { window_id, .. } if window_id == focused_id
							)
					)
				});
				// Blind forward Cmd+Tab stays within the current desktop: when the
				// current desktop has only one window, keep index 0 selected rather
				// than jumping into another desktop's group. Subsequent Tab steps can
				// still cycle across all desktop groups.
				let initial = if delta < 0 {
					self.entries.len() - 1
				} else if current_space_count >= 2 && current_is_first {
					1
				} else {
					0
				};
				self.selected_index = Some(initial);
				self.selection_pinned_by_user = true;
			}
			return;
		}

		if delta != 0 {
			self.handle_navigate(delta);
		}
	}

	fn step_query_history(&mut self, cursor: usize, delta: i32) {
		let len = self.history.queries().len();
		if len == 0 {
			self.history_cursor = None;
			self.query.clear();
			self.selection_pinned_by_user = false;
			self.recompute_entries(self.last_now_secs);
			return;
		}

		if delta < 0 {
			let steps = delta.unsigned_abs() as usize;
			let next_cursor = cursor.saturating_add(steps).min(len - 1);
			if next_cursor != cursor {
				self.history_cursor = Some(next_cursor);
				self.query = self.history.queries()[next_cursor].clone();
				self.selection_pinned_by_user = false;
				self.recompute_entries(self.last_now_secs);
			}
		} else {
			let steps = delta as usize;
			if steps > cursor {
				self.history_cursor = None;
				self.query.clear();
				self.selection_pinned_by_user = false;
				self.recompute_entries(self.last_now_secs);
			} else {
				let next_cursor = cursor - steps;
				self.history_cursor = Some(next_cursor);
				self.query = self.history.queries()[next_cursor].clone();
				self.selection_pinned_by_user = false;
				self.recompute_entries(self.last_now_secs);
			}
		}
	}

	fn handle_query_changed(&mut self, text: String, now_secs: u64, effects: &mut Vec<Effect>) {
		if self.mode == ModeId::Default
			&& let Some((target_mode, remainder)) = parse_prefix(
				&text,
				&self.config.window_mode_prefix,
				&self.config.file_mode_prefix,
				&self.config.dictionary_mode_prefix,
				&self.config.eject_mode_prefix,
			) {
			self.mode = target_mode;
			self.query = remainder.to_owned();
			self.clear_mode_async_state();
			self.dispatch_mode_query(effects);
			self.recompute_entries(now_secs);
			return;
		}

		if self.mode == ModeId::Dictionary && self.query != text {
			self.suppressed_dict_history_headwords.clear();
		}

		self.query = text;
		match self.mode {
			ModeId::Default | ModeId::Windows | ModeId::Eject => {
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
			ModeId::Default | ModeId::Windows => {}
			ModeId::Eject => {
				effects.push(Effect::RefreshDisks);
			}
			ModeId::FileSearch => {
				let req_id = self.alloc_request_id();
				self.latest_file_request_id = req_id;
				if is_file_path_query(&self.query) {
					self.file_candidates.clear();
					self.file_path_loading = true;
					effects.push(Effect::MatchFilePath {
						request_id: req_id,
						query: self.query.clone(),
						limit: FILE_PATH_MATCH_LIMIT,
					});
				} else {
					self.file_path_candidates.clear();
					self.file_path_kind = None;
					self.file_path_loading = false;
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
			}
			ModeId::Dictionary => {
				let req_id = self.alloc_request_id();
				self.latest_dict_request_id = req_id;
				self.dict_error = None;
				if trimmed.is_empty() {
					self.dict_entries.clear();
					self.dict_loading = false;
					self.dict_had_empty_result = false;
				} else {
					self.dict_loading = true;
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
		self.pending_exchange_rates_fetch = false;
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
			ModeId::Default => {
				let mut entries: Vec<ActiveEntry> = self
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
					.collect();

				if !self.query.trim().is_empty() {
					self.calc_context.now_secs = now_secs;
					match self
						.calc_engine
						.eval_inline(&self.query, &self.calc_context)
					{
						Some(Ok(result)) => {
							if result
								.needs_refresh
								.contains(&ExternalDataKind::ExchangeRates)
							{
								self.pending_exchange_rates_fetch = true;
							}
							match result.triviality {
								InputTriviality::NonTrivial => {
									entries.insert(0, ActiveEntry::Calculator(result));
									entries.truncate(limit);
								}
								InputTriviality::BareWordConstant => {
									if entries.len() < limit {
										entries.push(ActiveEntry::Calculator(result));
									}
								}
								InputTriviality::BareNumber
								| InputTriviality::BareSingleLetterConstant
								| InputTriviality::BareUnit => {}
							}
						}
						Some(Err(CalcError::MissingExternalData(ExternalDataKind::ExchangeRates))) => {
							let should_fetch = self.can_fetch_exchange_rates(now_secs);
							if should_fetch {
								self.pending_exchange_rates_fetch = true;
							}
							let expression = self.query.trim().to_owned();
							let status = if self.exchange_rates_in_flight || should_fetch {
								CalcStatusEntry::LoadingExchangeRates { expression }
							} else {
								CalcStatusEntry::ExchangeRatesUnavailable {
									expression,
									error: self.exchange_rates_error.clone(),
								}
							};
							entries.insert(0, ActiveEntry::CalculatorStatus(status));
							entries.truncate(limit);
						}
						Some(Err(CalcError::IncompatibleDimension { .. })) => {
							entries.insert(
								0,
								ActiveEntry::CalculatorStatus(CalcStatusEntry::IncompatibleUnits {
									expression: self.query.trim().to_owned(),
								}),
							);
							entries.truncate(limit);
						}
						Some(Err(_)) | None => {}
					}
				}
				entries
			}
			ModeId::Windows => self
				.index
				.search_windows(&self.query, match_config, &self.frecency, now_secs, limit)
				.into_iter()
				.map(ActiveEntry::Indexed)
				.collect(),
			ModeId::Eject => self
				.index
				.search_disks(&self.query, match_config, &self.frecency, now_secs, limit)
				.into_iter()
				.map(ActiveEntry::Indexed)
				.collect(),
			ModeId::FileSearch => {
				if is_file_path_query(&self.query) {
					if self.file_path_loading {
						// Preserve previously displayed file entries while the path lookup is
						// in flight so the panel does not collapse and re-expand on each keystroke.
						self
							.entries
							.iter()
							.filter(|entry| {
								matches!(
									entry,
									ActiveEntry::Indexed(hit) if hit.record.kind == ItemKind::File
								)
							})
							.cloned()
							.collect()
					} else {
						let prefix = match &self.file_path_kind {
							Some(FilePathMatchKind::Prefix { prefix }) => Some(prefix.as_str()),
							_ => None,
						};
						self
							.file_path_candidates
							.iter()
							.map(|record| {
								let title_spans = prefix
									.and_then(|p| prefix_match_end_byte(&record.title, p))
									.filter(|&end| end > 0)
									.into_iter()
									.map(|end| 0..end)
									.collect();
								ActiveEntry::Indexed(SearchHit {
									record: record.clone(),
									score: 0,
									title_spans,
									matched_alias: None,
									alias_spans: Vec::new(),
								})
							})
							.collect()
					}
				} else if self.query.trim().is_empty() {
					self
						.history
						.recent_files()
						.iter()
						.take(limit)
						.map(|file| {
							ActiveEntry::Indexed(SearchHit {
								record: file.to_index_record(),
								score: 0,
								title_spans: Vec::new(),
								matched_alias: None,
								alias_spans: Vec::new(),
							})
						})
						.collect()
				} else {
					SearchIndex::rank_files(
						&self.query,
						&self.file_candidates,
						match_config,
						&self.frecency,
						now_secs,
						limit,
					)
					.into_iter()
					.map(ActiveEntry::Indexed)
					.collect()
				}
			}
			ModeId::Dictionary => {
				if self.query.trim().is_empty() {
					self
						.history
						.recent_dict_entries()
						.iter()
						.take(limit)
						.cloned()
						.map(ActiveEntry::Dictionary)
						.collect()
				} else if self.dict_loading && self.dict_entries.is_empty() {
					// Preserve previously displayed dictionary entries (such as recent
					// history when typing the first character) while the lookup is in
					// flight so the list and split detail pane do not flash empty.
					self
						.entries
						.iter()
						.filter(|entry| matches!(entry, ActiveEntry::Dictionary(_)))
						.take(limit)
						.cloned()
						.collect()
				} else {
					self
						.dict_entries
						.iter()
						.take(limit)
						.cloned()
						.map(ActiveEntry::Dictionary)
						.collect()
				}
			}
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
			ActiveEntry::Indexed(hit) => {
				let mut actions = match &hit.record.payload {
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
					ItemPayload::SystemSetting { url, path } => {
						let mut actions = vec![action(
							ACTION_OPEN_SYSTEM_SETTING,
							"Open System Setting",
							Some("↩"),
						)];
						if path.is_some() {
							actions.push(action(
								ACTION_REVEAL_PATH,
								"Reveal in File Manager",
								Some("⌘↩"),
							));
						}
						if url.is_some() {
							actions.push(action(ACTION_COPY_URL, "Copy Settings URL", Some("⌘⇧C")));
						} else if path.is_some() {
							actions.push(action(ACTION_COPY_PATH, "Copy Path", Some("⌘⇧C")));
						}
						actions
					}
					ItemPayload::Disk { .. } => vec![
						action(ACTION_EJECT_DISK, "Eject Disk", Some("↩")),
						action(ACTION_REVEAL_PATH, "Reveal in File Manager", Some("⌘↩")),
						action(ACTION_COPY_PATH, "Copy Path", Some("⌘⇧C")),
					],
				};
				actions.push(action(ACTION_RESET_RANKING, "Reset Ranking", None));
				if self.mode == ModeId::FileSearch
					&& let ItemPayload::File { path, .. } = &hit.record.payload
					&& self.history.contains_file(path)
				{
					actions.push(destructive_action(
						ACTION_REMOVE_FROM_HISTORY,
						"Remove from History",
						None,
					));
				}
				actions
			}
			ActiveEntry::Dictionary(dict_entry) => {
				let mut actions = vec![
					action(ACTION_COPY_DEFINITION, "Copy Definition", Some("↩")),
					action(ACTION_COPY_HEADWORD, "Copy Headword", Some("⌘⇧C")),
				];
				if self.mode == ModeId::Dictionary && self.history.contains_dict_entry(&dict_entry.headword)
				{
					actions.push(destructive_action(
						ACTION_REMOVE_FROM_HISTORY,
						"Remove from History",
						None,
					));
				}
				actions
			}
			ActiveEntry::Calculator(calc) => {
				let mut actions = vec![action(ACTION_CALC_COPY_RESULT, "Copy Result", Some("↩"))];
				if calc.unit_symbol.is_some() {
					actions.push(action(
						ACTION_CALC_COPY_VALUE,
						"Copy Number Only",
						Some("⌘⇧C"),
					));
				}
				actions.push(action(ACTION_CALC_COPY_EXPRESSION, "Copy Expression", None));
				actions
			}
			ActiveEntry::CalculatorStatus(status) => match status {
				CalcStatusEntry::ExchangeRatesUnavailable { .. } => vec![action(
					ACTION_CALC_RETRY_RATES,
					"Retry Loading Exchange Rates",
					Some("↩"),
				)],
				CalcStatusEntry::LoadingExchangeRates { .. }
				| CalcStatusEntry::IncompatibleUnits { .. } => Vec::new(),
			},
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
						self.record_frecency_use(&record.id, now_secs);
						// Restore the previous app's input source before activating the target app.
						self.restore_input_source_if_needed(effects);
						effects.push(Effect::LaunchApp {
							path: path.clone(),
							bundle_id: bundle_id.clone(),
						});
						effects.push(Effect::PersistFrecency);
						self.record_indexed_history(&record, effects);
						self.hide_after_confirm(effects);
					}
					(ACTION_FOCUS_WINDOW, ItemPayload::Window { window_id, pid, .. }) => {
						let is_quick_switcher = self.window_switcher_session;
						if is_quick_switcher {
							// Optimistically advance MRU so back-to-back blind Cmd+Tab switches
							// toggle cleanly even before async OS focus notifications arrive.
							self.index.record_window_focus(Some(*window_id));
						} else {
							self.record_frecency_use(&record.id, now_secs);
						}
						self.restore_input_source_if_needed(effects);
						effects.push(Effect::FocusWindow {
							window_id: *window_id,
							pid: *pid,
						});
						if !is_quick_switcher {
							effects.push(Effect::PersistFrecency);
							self.record_indexed_history(&record, effects);
						}
						self.hide_after_confirm(effects);
					}
					(ACTION_OPEN_FILE, ItemPayload::File { path, .. }) => {
						self.record_frecency_use(&record.id, now_secs);
						self.restore_input_source_if_needed(effects);
						effects.push(Effect::OpenFile { path: path.clone() });
						effects.push(Effect::PersistFrecency);
						self.record_indexed_history(&record, effects);
						self.hide_after_confirm(effects);
					}
					(ACTION_OPEN_SYSTEM_SETTING, ItemPayload::SystemSetting { url, path }) => {
						let effect = if let Some(url) = url {
							Some(Effect::OpenUrl { url: url.clone() })
						} else {
							path
								.as_ref()
								.map(|path| Effect::OpenFile { path: path.clone() })
						};
						if let Some(effect) = effect {
							self.record_frecency_use(&record.id, now_secs);
							self.restore_input_source_if_needed(effects);
							effects.push(effect);
							effects.push(Effect::PersistFrecency);
							self.record_indexed_history(&record, effects);
							self.hide_after_confirm(effects);
						}
					}
					(
						ACTION_EJECT_DISK,
						ItemPayload::Disk {
							mount_point,
							bsd_name,
							..
						},
					) => {
						self.record_frecency_use(&record.id, now_secs);
						self.restore_input_source_if_needed(effects);
						effects.push(Effect::EjectDisk {
							mount_point: mount_point.clone(),
							bsd_name: bsd_name.clone(),
						});
						effects.push(Effect::PersistFrecency);
						self.hide_after_confirm(effects);
					}
					(
						ACTION_REVEAL_PATH,
						ItemPayload::App { path, .. }
						| ItemPayload::File { path, .. }
						| ItemPayload::Disk {
							mount_point: path, ..
						}
						| ItemPayload::SystemSetting {
							path: Some(path), ..
						},
					) => {
						self.record_frecency_use(&record.id, now_secs);
						self.restore_input_source_if_needed(effects);
						effects.push(Effect::RevealFile { path: path.clone() });
						effects.push(Effect::PersistFrecency);
						self.record_indexed_history(&record, effects);
						self.hide_after_confirm(effects);
					}
					(
						ACTION_COPY_PATH,
						ItemPayload::App { path, .. }
						| ItemPayload::File { path, .. }
						| ItemPayload::Disk {
							mount_point: path, ..
						}
						| ItemPayload::SystemSetting {
							path: Some(path), ..
						},
					) => {
						self.restore_input_source_if_needed(effects);
						effects.push(Effect::CopyText { text: path.clone() });
						self.record_indexed_history(&record, effects);
						self.hide_after_confirm(effects);
					}
					(ACTION_COPY_URL, ItemPayload::SystemSetting { url, path }) => {
						if let Some(target) = url.as_ref().or(path.as_ref()) {
							self.restore_input_source_if_needed(effects);
							effects.push(Effect::CopyText {
								text: target.clone(),
							});
							self.record_indexed_history(&record, effects);
							self.hide_after_confirm(effects);
						}
					}
					(ACTION_COPY_TITLE, _) => {
						self.restore_input_source_if_needed(effects);
						effects.push(Effect::CopyText {
							text: record.title.clone(),
						});
						self.record_indexed_history(&record, effects);
						self.hide_after_confirm(effects);
					}
					(ACTION_REMOVE_FROM_HISTORY, ItemPayload::File { path, .. })
						if self.mode == ModeId::FileSearch =>
					{
						let previous_index = self.selected_index;
						if self.remove_file_history(path, effects) {
							self.recompute_preserving_slot(previous_index, now_secs);
						}
					}
					(ACTION_RESET_RANKING, _) => {
						let previous_index = self.selected_index;
						if self.reset_frecency_item(&record.id, effects) {
							self.recompute_preserving_slot(previous_index, now_secs);
						}
					}
					(ACTION_RUN_COMMAND, ItemPayload::Command { command_id }) => {
						self.record_frecency_use(&record.id, now_secs);
						effects.push(Effect::PersistFrecency);
						self.record_indexed_history(&record, effects);
						match command_id.as_str() {
							"open_settings" => {
								self.settings_open = true;
								self.restore_input_source_if_needed(effects);
								effects.push(Effect::OpenSettingsWindow { group: None });
								self.hide_after_confirm(effects);
							}
							"refresh_index" => {
								self.restore_input_source_if_needed(effects);
								effects.push(Effect::RefreshIndex);
								self.hide_after_confirm(effects);
							}
							"eject_all_disks" => {
								self.restore_input_source_if_needed(effects);
								effects.push(Effect::EjectAllDisks);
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
					self.record_dictionary_history(&dict_entry, effects);
					effects.push(Effect::CopyText {
						text: dict_entry.headword,
					});
					self.hide_after_confirm(effects);
				}
				ACTION_COPY_DEFINITION => {
					self.restore_input_source_if_needed(effects);
					self.record_dictionary_history(&dict_entry, effects);
					let text = dict_entry
						.summary()
						.map(str::to_owned)
						.or(dict_entry.raw_text)
						.unwrap_or(dict_entry.headword);
					effects.push(Effect::CopyText { text });
					self.hide_after_confirm(effects);
				}
				ACTION_REMOVE_FROM_HISTORY if self.mode == ModeId::Dictionary => {
					let previous_index = self.selected_index;
					if self.remove_dictionary_history(&dict_entry.headword, effects) {
						if !self.query.trim().is_empty()
							&& !self
								.suppressed_dict_history_headwords
								.iter()
								.any(|existing| existing == &dict_entry.headword)
						{
							self
								.suppressed_dict_history_headwords
								.push(dict_entry.headword.clone());
						}
						if self.dict_loading && self.dict_entries.is_empty() {
							self.entries.retain(|entry| {
								!matches!(
									entry,
									ActiveEntry::Dictionary(dict) if dict.headword == dict_entry.headword
								)
							});
						}
						self.recompute_preserving_slot(previous_index, now_secs);
					}
				}
				_ => {}
			},
			ActiveEntry::Calculator(calc) => {
				let text = match action_id {
					ACTION_CALC_COPY_RESULT => Some(calc.formatted),
					ACTION_CALC_COPY_VALUE => Some(calc.numeric_text),
					ACTION_CALC_COPY_EXPRESSION => Some(format!("{} = {}", calc.expression, calc.formatted)),
					_ => None,
				};
				if let Some(text) = text {
					self.restore_input_source_if_needed(effects);
					if self.record_history_query() {
						effects.push(Effect::PersistHistory);
					}
					effects.push(Effect::CopyText { text });
					self.hide_after_confirm(effects);
				}
			}
			ActiveEntry::CalculatorStatus(_) => {
				if action_id == ACTION_CALC_RETRY_RATES && !self.exchange_rates_in_flight {
					self.exchange_rates_error = None;
					self.last_exchange_rates_failure_secs = None;
					self.exchange_rates_in_flight = true;
					effects.push(Effect::FetchExchangeRates);
					self.recompute_entries(now_secs);
					self.pending_exchange_rates_fetch = false;
				}
			}
		}
	}

	fn record_frecency_use(&mut self, item_id: &str, now_secs: u64) {
		let event = FrecencyEvent::Use {
			item_id: item_id.to_owned(),
			query: self.query.clone(),
			now_secs,
		};
		self.frecency.apply_event(event.clone());
		self.pending_frecency_events.push(event);
	}

	fn reset_frecency_item(&mut self, item_id: &str, effects: &mut Vec<Effect>) -> bool {
		if self.frecency.reset_item(item_id) {
			self.pending_frecency_events.push(FrecencyEvent::ResetItem {
				item_id: item_id.to_owned(),
			});
			effects.push(Effect::PersistFrecency);
			true
		} else {
			false
		}
	}

	fn record_history_query(&mut self) -> bool {
		let trimmed = self.query.trim();
		if self.history.record_query(trimmed) {
			self
				.pending_history_events
				.push(HistoryEvent::Query(trimmed.to_owned()));
			true
		} else {
			false
		}
	}

	fn record_dismissed_history_query(&mut self) -> bool {
		let trimmed = self.query.trim();
		if self.history.record_dismissed_query(trimmed) {
			self
				.pending_history_events
				.push(HistoryEvent::DismissedQuery(trimmed.to_owned()));
			true
		} else {
			false
		}
	}

	fn record_indexed_history(&mut self, record: &IndexRecord, effects: &mut Vec<Effect>) {
		let mut changed = false;
		if let Some(recent_file) = RecentFile::from_record(record)
			&& self.history.record_file(recent_file.clone())
		{
			self
				.pending_history_events
				.push(HistoryEvent::File(recent_file));
			changed = true;
		}
		if self.mode == ModeId::Default {
			changed |= self.record_history_query();
		}
		if changed {
			effects.push(Effect::PersistHistory);
		}
	}

	fn record_dictionary_history(&mut self, entry: &DictEntry, effects: &mut Vec<Effect>) {
		self
			.suppressed_dict_history_headwords
			.retain(|existing| existing != &entry.headword);
		if self.history.record_dict_entry(entry.clone()) {
			self
				.pending_history_events
				.push(HistoryEvent::DictEntry(entry.clone()));
			effects.push(Effect::PersistHistory);
		}
	}

	fn remove_file_history(&mut self, path: &str, effects: &mut Vec<Effect>) -> bool {
		if self.history.remove_file(path) {
			self
				.pending_history_events
				.push(HistoryEvent::RemoveFile(path.to_owned()));
			effects.push(Effect::PersistHistory);
			true
		} else {
			false
		}
	}

	fn remove_dictionary_history(&mut self, headword: &str, effects: &mut Vec<Effect>) -> bool {
		if self.history.remove_dict_entry(headword) {
			self
				.pending_history_events
				.push(HistoryEvent::RemoveDictEntry(headword.to_owned()));
			effects.push(Effect::PersistHistory);
			true
		} else {
			false
		}
	}

	fn recompute_preserving_slot(&mut self, previous_index: Option<usize>, now_secs: u64) {
		self.recompute_entries(now_secs);
		if let Some(prev_idx) = previous_index
			&& !self.entries.is_empty()
		{
			let clamped = prev_idx.min(self.entries.len() - 1);
			self.selected_index = Some(clamped);
			self.selection_pinned_by_user = clamped > 0;
		}
	}

	fn record_active_dictionary_lookup(&mut self, effects: &mut Vec<Effect>) {
		if self.mode != ModeId::Dictionary || self.query.trim().is_empty() || self.dict_loading {
			return;
		}
		if let Some(ActiveEntry::Dictionary(entry)) = self.selected_entry().cloned()
			&& !self
				.suppressed_dict_history_headwords
				.iter()
				.any(|existing| existing == &entry.headword)
		{
			self.record_dictionary_history(&entry, effects);
		}
	}

	fn record_session_history_on_dismiss(&mut self, effects: &mut Vec<Effect>) {
		match self.mode {
			ModeId::Default => {
				if self.record_dismissed_history_query() {
					effects.push(Effect::PersistHistory);
				}
			}
			ModeId::Dictionary => {
				self.record_active_dictionary_lookup(effects);
			}
			ModeId::Windows | ModeId::FileSearch | ModeId::Eject => {}
		}
	}

	fn reset_transient_session(&mut self) {
		self.close_action_menu();
		self.window_switcher_session = false;
		// Reset transient query and prefix mode so the next summon starts fresh.
		self.query.clear();
		self.mode = ModeId::Default;
		self.history_cursor = None;
		self.selection_pinned_by_user = false;
		self.clear_mode_async_state();
		self.entries.clear();
		self.selected_index = None;
	}

	fn hide_after_confirm(&mut self, effects: &mut Vec<Effect>) {
		self.visible = false;
		self.reset_transient_session();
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
			ModeId::Default | ModeId::Windows | ModeId::Eject => None,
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
				if !self.query.trim().is_empty() && (!self.dict_loading || self.dict_had_empty_result) {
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
		let mut hints = Vec::new();
		if self.has_completable_path_target() {
			hints.push(FooterHint {
				action: FooterAction::CompletePath,
				key: "⇥".into(),
				label: "Fill Path".into(),
				active: false,
			});
		}
		if let Some(primary) = self.available_actions().into_iter().next() {
			hints.push(FooterHint {
				action: FooterAction::TriggerAction {
					action_id: primary.id,
				},
				key: "↩".into(),
				label: primary.title,
				active: false,
			});
			hints.push(FooterHint {
				action: FooterAction::ToggleActionMenu,
				key: "⌘K".into(),
				label: "Actions".into(),
				active: self.action_menu_open,
			});
		}
		hints
	}

	fn has_completable_path_target(&self) -> bool {
		!self.action_menu_open
			&& self.mode == ModeId::FileSearch
			&& is_file_path_query(&self.query)
			&& matches!(
				self.file_path_kind,
				Some(FilePathMatchKind::Directory | FilePathMatchKind::Prefix { .. })
			)
			&& matches!(
				self.selected_entry(),
				Some(ActiveEntry::Indexed(hit)) if matches!(hit.record.payload, ItemPayload::File { .. })
			)
	}

	fn complete_selected_path(&mut self, now_secs: u64, effects: &mut Vec<Effect>) {
		if self.file_path_loading || !self.has_completable_path_target() {
			return;
		}
		let Some(ActiveEntry::Indexed(hit)) = self.selected_entry() else {
			return;
		};
		let ItemPayload::File { path, is_dir, .. } = &hit.record.payload else {
			return;
		};

		let completed = format_completed_path(
			&self.query,
			path,
			*is_dir,
			self.file_path_home_dir.as_deref(),
		);
		if completed == self.query {
			return;
		}

		self.query = completed;
		self.history_cursor = None;
		self.selection_pinned_by_user = false;
		self.dispatch_mode_query(effects);
		self.recompute_entries(now_secs);
	}

	fn close_action_menu(&mut self) {
		self.action_menu_open = false;
		self.action_menu_query.clear();
		self.action_menu_selected = 0;
	}

	fn clear_mode_async_state(&mut self) {
		self.file_candidates.clear();
		self.file_path_candidates.clear();
		self.file_path_kind = None;
		self.file_path_home_dir = None;
		self.file_path_loading = false;
		self.dict_entries.clear();
		self.dict_error = None;
		self.dict_loading = false;
		self.dict_had_empty_result = false;
		self.suppressed_dict_history_headwords.clear();
	}

	fn can_fetch_exchange_rates(&self, now_secs: u64) -> bool {
		if self.exchange_rates_in_flight {
			return false;
		}
		if let Some(last_fail) = self.last_exchange_rates_failure_secs
			&& now_secs.saturating_sub(last_fail) < EXCHANGE_RATES_RETRY_COOLDOWN_SECS
		{
			return false;
		}
		true
	}

	fn flush_calc_effects(&mut self, effects: &mut Vec<Effect>) {
		if self.pending_exchange_rates_fetch && self.can_fetch_exchange_rates(self.last_now_secs) {
			self.pending_exchange_rates_fetch = false;
			self.exchange_rates_in_flight = true;
			self.exchange_rates_error = None;
			effects.push(Effect::FetchExchangeRates);
		}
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
		ActiveEntry::Calculator(_) | ActiveEntry::CalculatorStatus(_) => CALC_ROW_ID,
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowSectionGroup {
	CurrentDesktop,
	OtherSpace(u64),
	Recent,
}

fn entry_is_current_space_window(entry: &ActiveEntry) -> bool {
	matches!(
		entry,
		ActiveEntry::Indexed(hit)
			if matches!(
				&hit.record.payload,
				ItemPayload::Window { space, .. } if space.as_ref().is_none_or(|s| s.is_current)
			)
	)
}

fn entry_section_group(
	entry: &ActiveEntry,
	has_preceding_rows: bool,
) -> (RowSectionGroup, Option<String>) {
	if let ActiveEntry::Indexed(hit) = entry
		&& let ItemPayload::Window { space, .. } = &hit.record.payload
	{
		return match space {
			Some(space) if !space.is_current => (
				RowSectionGroup::OtherSpace(space.id),
				Some(space.label.clone()),
			),
			_ => (RowSectionGroup::CurrentDesktop, None),
		};
	}
	(
		RowSectionGroup::Recent,
		has_preceding_rows.then(|| "Recent".into()),
	)
}

fn entry_to_row(
	entry: &ActiveEntry,
	show_badge: bool,
	show_icon: bool,
	section_header: Option<String>,
) -> ResultRow {
	match entry {
		ActiveEntry::Indexed(hit) => {
			let (kind, badge) = match hit.record.kind {
				ItemKind::App => (RowKind::App, "App"),
				ItemKind::Window => (RowKind::Window, "Window"),
				ItemKind::File => (RowKind::File, "File"),
				ItemKind::Command => (RowKind::Command, "Command"),
				ItemKind::SystemSetting => (RowKind::SystemSetting, "System Settings"),
				ItemKind::Disk => (RowKind::Disk, "Disk"),
			};
			let matched_alias = hit
				.matched_alias
				.as_ref()
				.filter(|alias| {
					hit
						.record
						.subtitle
						.as_deref()
						.is_none_or(|sub| !sub.eq_ignore_ascii_case(alias))
				})
				.cloned();
			let alias_highlights = if matched_alias.is_some() {
				hit
					.alias_spans
					.iter()
					.map(|r| HighlightSpan {
						start: r.start as u32,
						end: r.end as u32,
					})
					.collect()
			} else {
				Vec::new()
			};
			ResultRow {
				id: hit.record.id.clone(),
				kind,
				section_header,
				title: hit.record.title.clone(),
				subtitle: hit.record.subtitle.clone(),
				badge: show_badge.then(|| badge.into()),
				icon_key: show_icon.then(|| hit.record.icon_key.clone()),
				highlights: hit
					.title_spans
					.iter()
					.map(|r| HighlightSpan {
						start: r.start as u32,
						end: r.end as u32,
					})
					.collect(),
				matched_alias,
				alias_highlights,
			}
		}
		ActiveEntry::Dictionary(dict) => ResultRow {
			id: format!("dict:{}", dict.headword),
			kind: RowKind::DictionaryEntry,
			section_header,
			title: dict.headword.clone(),
			subtitle: dict.summary().map(str::to_owned),
			badge: show_badge.then(|| dict.source.clone().unwrap_or_else(|| "Dict".into())),
			icon_key: show_icon.then(|| "symbol:book.closed".into()),
			highlights: Vec::new(),
			matched_alias: None,
			alias_highlights: Vec::new(),
		},
		ActiveEntry::Calculator(calc) => ResultRow {
			id: CALC_ROW_ID.into(),
			kind: RowKind::Calculator,
			section_header,
			title: calc.formatted.clone(),
			subtitle: Some(calc.expression.clone()),
			badge: show_badge.then(|| calc.category.into()),
			icon_key: show_icon.then(|| "symbol:equal".into()),
			highlights: Vec::new(),
			matched_alias: None,
			alias_highlights: Vec::new(),
		},
		ActiveEntry::CalculatorStatus(status) => match status {
			CalcStatusEntry::LoadingExchangeRates { expression } => ResultRow {
				id: CALC_ROW_ID.into(),
				kind: RowKind::Calculator,
				section_header,
				title: "Loading exchange rates…".into(),
				subtitle: Some(expression.clone()),
				badge: show_badge.then(|| "Currency".into()),
				icon_key: show_icon.then(|| "symbol:arrow.triangle.2.circlepath".into()),
				highlights: Vec::new(),
				matched_alias: None,
				alias_highlights: Vec::new(),
			},
			CalcStatusEntry::ExchangeRatesUnavailable { expression, error } => ResultRow {
				id: CALC_ROW_ID.into(),
				kind: RowKind::Calculator,
				section_header,
				title: "Exchange rates unavailable".into(),
				subtitle: error.clone().or_else(|| Some(expression.clone())),
				badge: show_badge.then(|| "Currency".into()),
				icon_key: show_icon.then(|| "symbol:exclamationmark.triangle".into()),
				highlights: Vec::new(),
				matched_alias: None,
				alias_highlights: Vec::new(),
			},
			CalcStatusEntry::IncompatibleUnits { expression } => ResultRow {
				id: CALC_ROW_ID.into(),
				kind: RowKind::Calculator,
				section_header,
				title: "Error: incompatible units".into(),
				subtitle: Some(expression.clone()),
				badge: show_badge.then(|| "Calculator".into()),
				icon_key: show_icon.then(|| "symbol:exclamationmark.triangle".into()),
				highlights: Vec::new(),
				matched_alias: None,
				alias_highlights: Vec::new(),
			},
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

fn destructive_action(id: &str, title: &str, shortcut: Option<&str>) -> ActionItem {
	ActionItem {
		id: id.into(),
		title: title.into(),
		shortcut: shortcut.map(str::to_owned),
		destructive: true,
		children: Vec::new(),
	}
}

fn move_index(current: usize, delta: i32, len: usize) -> usize {
	if len == 0 {
		return 0;
	}
	current.saturating_add_signed(delta as isize).min(len - 1)
}

fn move_index_wrapping(current: usize, delta: i32, len: usize) -> usize {
	if len == 0 {
		return 0;
	}
	let len_i = len as isize;
	(current as isize + delta as isize).rem_euclid(len_i) as usize
}

fn is_windows_drive_path(path: &str) -> bool {
	let bytes = path.as_bytes();
	bytes.len() >= 3
		&& bytes[0].is_ascii_alphabetic()
		&& bytes[1] == b':'
		&& matches!(bytes[2], b'/' | b'\\')
}

fn is_windows_path(path: &str) -> bool {
	is_windows_drive_path(path) || path.starts_with("\\\\")
}

fn is_file_path_query(query: &str) -> bool {
	query.starts_with('/')
		|| query.starts_with('~')
		|| query.starts_with('\\')
		|| is_windows_drive_path(query)
}

fn format_completed_path(
	current_query: &str,
	item_path: &str,
	is_dir: bool,
	home_dir: Option<&str>,
) -> String {
	let windows_paths = is_windows_path(item_path)
		|| home_dir.is_some_and(is_windows_path)
		|| current_query.starts_with('\\')
		|| current_query.starts_with("~\\");

	if !windows_paths {
		let mut base = if current_query.starts_with('~')
			&& let Some(home) = home_dir.map(|h| h.trim_end_matches('/'))
			&& !home.is_empty()
		{
			if item_path == home {
				"~".to_owned()
			} else if let Some(rest) = item_path.strip_prefix(home)
				&& rest.starts_with('/')
			{
				format!("~{rest}")
			} else {
				item_path.to_owned()
			}
		} else {
			item_path.to_owned()
		};

		if is_dir && !base.ends_with('/') {
			base.push('/');
		}
		return base;
	}

	let sep = if current_query.contains('/') && !current_query.contains('\\') {
		'/'
	} else {
		'\\'
	};
	let format_seps = |raw: &str| {
		if sep == '/' {
			raw.replace('\\', "/")
		} else {
			raw.replace('/', "\\")
		}
	};

	let mut base = if current_query.starts_with('~')
		&& let Some(raw_home) = home_dir
	{
		let home_norm = raw_home.replace('/', "\\");
		let home = home_norm.trim_end_matches('\\');
		let item_norm = item_path.replace('/', "\\");
		if home.len() > 2 && item_norm == home {
			"~".to_owned()
		} else if home.len() > 2
			&& let Some(rest) = item_norm.strip_prefix(home)
			&& rest.starts_with('\\')
		{
			format!("~{}", format_seps(rest))
		} else {
			format_seps(item_path)
		}
	} else {
		format_seps(item_path)
	};

	if is_dir && !base.ends_with(sep) {
		base.push(sep);
	}
	base
}

fn prefix_match_end_byte(text: &str, prefix: &str) -> Option<usize> {
	if prefix.is_empty() {
		return Some(0);
	}

	let mut prefix_lower = prefix.chars().flat_map(char::to_lowercase);
	let mut next_expected = prefix_lower.next();

	for (byte_idx, ch) in text.char_indices() {
		for lc in ch.to_lowercase() {
			match next_expected {
				Some(exp) if exp == lc => {
					next_expected = prefix_lower.next();
				}
				Some(_) => return None,
				None => return Some(byte_idx + ch.len_utf8()),
			}
		}
		if next_expected.is_none() {
			return Some(byte_idx + ch.len_utf8());
		}
	}

	None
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
				space: None,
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
		let (view, _) = state.step(InputEvent::Navigate { delta: 1 });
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
				Effect::PersistHistory,
				Effect::HidePanel,
			]
		);
		assert_eq!(state.frecency().get("com.tencent.weread").unwrap().count, 1);
		assert_eq!(
			state
				.frecency()
				.get_for_query("com.tencent.weread", "wx")
				.unwrap()
				.count,
			1
		);
		assert_eq!(state.history().queries(), &["wx"]);
	}

	#[test]
	fn replay_dictionary_prefix_mode_split_detail_and_stale_response_drop() {
		let mut state = LauncherState::default();
		let _ = state.step(InputEvent::PanelShown {
			now_secs: 100,
			current_input_source: None,
		});

		// Typing "d ser" enters Dictionary mode and emits QueryDictionary(req 1).
		// While the first lookup is in flight, avoid flashing "No Definitions Found".
		let (view, effects) = state.step(InputEvent::QueryChanged {
			text: "d ser".into(),
			now_secs: 101,
		});
		assert_eq!(view.mode, ModeId::Dictionary);
		assert_eq!(view.mode_pill.as_deref(), Some("Dictionary"));
		assert_eq!(view.query, "ser");
		assert_eq!(view.detail_pane, None);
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

		// Stale reply for req 1 must be ignored and keep loading state intact.
		let (view, _) = state.step(InputEvent::DictionaryResults {
			request_id: 1,
			entries: vec![DictEntry::plain("ser", "stale", None::<&str>)],
			error: None,
		});
		assert!(view.results.is_empty());
		assert_eq!(view.detail_pane, None);

		// An empty reply for the latest request clears loading and shows the empty message.
		let (view, _) = state.step(InputEvent::DictionaryResults {
			request_id: 2,
			entries: Vec::new(),
			error: None,
		});
		assert!(matches!(
			view.detail_pane,
			Some(DetailPane::Message { ref title, .. }) if title == "No Definitions Found"
		));

		// Re-querying "serendipity" issues req 3 and populates results once resolved.
		let (_, _) = state.step(InputEvent::QueryChanged {
			text: "serendipity".into(),
			now_secs: 103,
		});

		// Fresh reply for req 3 populates results and the horizontal split detail pane.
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
			request_id: 3,
			entries: vec![entry.clone()],
			error: None,
		});
		assert_eq!(view.results.len(), 1);
		assert_eq!(view.window_tier, WindowTier::Expanded);
		assert_eq!(
			view.detail_pane,
			Some(DetailPane::Dictionary {
				entry: entry.clone()
			})
		);
		assert!(
			view
				.footer_hints
				.iter()
				.all(|hint| hint.label != "Exit Mode")
		);

		// Escape directly closes the panel, records the matched dictionary entry,
		// and does not record the bare mode prefix into default query history.
		let (view, effects) = state.step(InputEvent::Cancel);
		assert!(!view.visible);
		assert!(view.query.is_empty());
		assert_eq!(view.mode, ModeId::Default);
		assert_eq!(effects, vec![Effect::PersistHistory, Effect::HidePanel]);
		assert!(state.history().queries().is_empty());
		assert_eq!(
			state.history().recent_dict_entries(),
			std::slice::from_ref(&entry)
		);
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
		assert_eq!(view.action_menu.items.len(), 4);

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
				Effect::PersistHistory,
				Effect::HidePanel,
			]
		);
		assert!(state.history().queries().is_empty());
		assert_eq!(state.history().recent_files().len(), 1);
		assert_eq!(state.history().recent_files()[0].title, "todo.md");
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
		let (view, effects) = state.step(InputEvent::OpenSettings { group: None });
		assert!(view.settings_open);
		assert!(view.settings_schema.is_some());
		assert_eq!(effects, vec![Effect::OpenSettingsWindow { group: None }]);

		// Targeting a specific settings group forwards it through the open effect.
		let (view, effects) = state.step(InputEvent::OpenSettings {
			group: Some("about".into()),
		});
		assert!(view.settings_open);
		assert_eq!(
			effects,
			vec![Effect::OpenSettingsWindow {
				group: Some("about".into()),
			}]
		);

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
		let (view, _) = state.step(InputEvent::Navigate { delta: 1 });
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

		// Cancelling an active query directly hides the panel, records the query,
		// and restores the previous input source before HidePanel.
		let (_, _) = state.step(InputEvent::QueryChanged {
			text: "saf".into(),
			now_secs: 103,
		});
		let (view, effects) = state.step(InputEvent::Cancel);
		assert!(!view.visible);
		assert_eq!(
			effects,
			vec![
				Effect::PersistHistory,
				Effect::RestoreInputSource {
					previous_source_id: "com.apple.inputmethod.SCIM.ITABC".into(),
					expected_current_source_id: "com.apple.keylayout.ABC".into(),
				},
				Effect::HidePanel,
			]
		);
		assert_eq!(state.history().queries(), &["saf"]);

		// Confirming an app restores the previous input source BEFORE launching the app.
		let (_, _) = state.step(InputEvent::PanelShown {
			now_secs: 104,
			current_input_source: Some("com.apple.inputmethod.SCIM.ITABC".into()),
		});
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
				Effect::PersistHistory,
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
	fn panel_input_source_skips_restore_after_switching_away_and_back() {
		let config = Config {
			panel_input_source: Some("com.apple.keylayout.ABC".into()),
			..Config::default()
		};
		let mut state = LauncherState::new(config);
		let _ = state.step(InputEvent::AppsUpdated {
			items: vec![app_record("com.apple.Safari", "Safari", &[])],
			now_secs: 100,
		});

		// Notifications while hidden are ignored.
		assert!(!state.record_input_source_change("com.apple.inputmethod.SCIM.ITABC"));

		// An echo notification matching the applied input source keeps restore armed.
		let (_, _) = state.step(InputEvent::PanelShown {
			now_secs: 100,
			current_input_source: Some("com.apple.inputmethod.SCIM.ITABC".into()),
		});
		assert!(!state.record_input_source_change("com.apple.keylayout.ABC"));
		let (_, effects) = state.step(InputEvent::Cancel);
		assert_eq!(
			effects,
			vec![
				Effect::RestoreInputSource {
					previous_source_id: "com.apple.inputmethod.SCIM.ITABC".into(),
					expected_current_source_id: "com.apple.keylayout.ABC".into(),
				},
				Effect::HidePanel,
			]
		);

		// Switching away from ABC and then back to ABC cancels restore on Cancel.
		let (_, _) = state.step(InputEvent::PanelShown {
			now_secs: 101,
			current_input_source: Some("com.apple.inputmethod.SCIM.ITABC".into()),
		});
		assert!(state.record_input_source_change("com.apple.inputmethod.SCIM.ITABC"));
		assert!(!state.record_input_source_change("com.apple.keylayout.ABC"));
		let (_, effects) = state.step(InputEvent::Cancel);
		assert_eq!(effects, vec![Effect::HidePanel]);

		// Switching away via InputEvent and back to ABC also skips restore on Confirm.
		let (_, _) = state.step(InputEvent::PanelShown {
			now_secs: 102,
			current_input_source: Some("com.apple.inputmethod.SCIM.ITABC".into()),
		});
		let (_, effects) = state.step(InputEvent::InputSourceChanged {
			source_id: "com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese".into(),
		});
		assert!(effects.is_empty());
		let (_, effects) = state.step(InputEvent::InputSourceChanged {
			source_id: "com.apple.keylayout.ABC".into(),
		});
		assert!(effects.is_empty());
		let (_, _) = state.step(InputEvent::QueryChanged {
			text: "saf".into(),
			now_secs: 102,
		});
		let (_, effects) = state.step(InputEvent::Confirm { now_secs: 103 });
		assert_eq!(
			effects,
			vec![
				Effect::LaunchApp {
					path: "/Applications/Safari.app".into(),
					bundle_id: Some("com.apple.Safari".into()),
				},
				Effect::PersistFrecency,
				Effect::PersistHistory,
				Effect::HidePanel,
			]
		);

		// Next panel session starts fresh and restores again if the user never switches.
		let (_, _) = state.step(InputEvent::PanelShown {
			now_secs: 104,
			current_input_source: Some("com.apple.inputmethod.SCIM.ITABC".into()),
		});
		let (_, effects) = state.step(InputEvent::PanelHidden);
		assert_eq!(
			effects,
			vec![Effect::RestoreInputSource {
				previous_source_id: "com.apple.inputmethod.SCIM.ITABC".into(),
				expected_current_source_id: "com.apple.keylayout.ABC".into(),
			}]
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

		// Disable empty-query windows: only recent apps remain, and typed default search excludes windows.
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
		assert!(view.results.is_empty());

		// Window switcher mode (`w `) still finds open windows even when empty-query windows are disabled.
		let (view, _) = state.step(InputEvent::QueryChanged {
			text: "w rust".into(),
			now_secs: 102,
		});
		assert_eq!(view.mode, ModeId::Windows);
		assert_eq!(view.results.len(), 1);
		assert_eq!(view.results[0].id, "win:42");

		// Clearing the query shows all open windows in window mode, and Backspace on empty returns to recent-only default state.
		let (view, _) = state.step(InputEvent::QueryChanged {
			text: String::new(),
			now_secs: 102,
		});
		assert_eq!(view.mode, ModeId::Windows);
		assert_eq!(view.results.len(), 1);
		assert_eq!(view.results[0].id, "win:42");

		let (view, _) = state.step(InputEvent::BackspaceOnEmpty);
		assert_eq!(view.mode, ModeId::Default);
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
		let (view, _) = state.step(InputEvent::Navigate { delta: -1 });
		assert_eq!(view.selected_index, Some(0));

		// Moving down stops at the last item without wrapping back to the top.
		let (view, _) = state.step(InputEvent::Navigate { delta: 1 });
		assert_eq!(view.selected_index, Some(1));
		let (view, _) = state.step(InputEvent::Navigate { delta: 1 });
		assert_eq!(view.selected_index, Some(2));
		let (view, _) = state.step(InputEvent::Navigate { delta: 1 });
		assert_eq!(view.selected_index, Some(2));

		// Moving up returns to the top and clamps at index 0.
		let (view, _) = state.step(InputEvent::Navigate { delta: -2 });
		assert_eq!(view.selected_index, Some(0));
		let (view, _) = state.step(InputEvent::Navigate { delta: -1 });
		assert_eq!(view.selected_index, Some(0));

		// Action menu navigation also clamps at both ends.
		let (view, _) = state.step(InputEvent::ToggleActionMenu);
		assert!(view.action_menu.open);
		assert_eq!(view.action_menu.items.len(), 4);
		assert_eq!(view.action_menu.selected_index, Some(0));

		let (view, _) = state.step(InputEvent::Navigate { delta: -1 });
		assert_eq!(view.action_menu.selected_index, Some(0));

		let (view, _) = state.step(InputEvent::Navigate { delta: 3 });
		assert_eq!(view.action_menu.selected_index, Some(3));
		let (view, _) = state.step(InputEvent::Navigate { delta: 1 });
		assert_eq!(view.action_menu.selected_index, Some(3));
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
		let (view, _) = state.step(InputEvent::Navigate { delta: -1 });
		assert_eq!(view.selected_index, Some(0));

		let (view, _) = state.step(InputEvent::WindowsUpdated {
			items: vec![window_record("win:1", "Alpha", 1, 100)],
			now_secs: 102,
		});
		assert_eq!(view.selected_index, Some(0));
		assert_eq!(view.results[0].id, "win:1");
	}

	#[test]
	fn shell_style_query_history_navigation_and_space_exit() {
		let mut history = HistoryStore::new();
		history.record_query("f");
		history.record_query("foo");
		// MRU order: ["foo", "f"]

		let mut state = LauncherState::with_persisted(Config::default(), FrecencyStore::new(), history);
		let _ = state.step(InputEvent::AppsUpdated {
			items: vec![
				app_record("com.example.foo1", "FooAlpha", &[]),
				app_record("com.example.foo2", "FooBeta", &[]),
			],
			now_secs: 100,
		});
		let _ = state.step(InputEvent::WindowsUpdated {
			items: vec![
				window_record("win:1", "WinOne", 1, 100),
				window_record("win:2", "WinTwo", 2, 101),
			],
			now_secs: 100,
		});

		let (view, _) = state.step(InputEvent::PanelShown {
			now_secs: 101,
			current_input_source: None,
		});
		assert!(view.query.is_empty());
		assert_eq!(view.selected_index, Some(0));

		// Moving down in the empty-query list and pressing Up returns to index 0 before entering history.
		let (view, _) = state.step(InputEvent::Navigate { delta: 1 });
		assert_eq!(view.selected_index, Some(1));
		let (view, _) = state.step(InputEvent::Navigate { delta: -1 });
		assert_eq!(view.selected_index, Some(0));
		assert!(view.query.is_empty());

		// Pressing Up at index 0 with empty input recalls the most recent query.
		let (view, _) = state.step(InputEvent::Navigate { delta: -1 });
		assert_eq!(view.query, "foo");
		assert_eq!(view.results.len(), 2);
		assert_eq!(view.selected_index, Some(0));

		// Pressing Up again recalls the older entry ("f") and clamps at the oldest entry.
		let (view, _) = state.step(InputEvent::Navigate { delta: -1 });
		assert_eq!(view.query, "f");
		assert_eq!(view.mode, ModeId::Default);
		let (view, _) = state.step(InputEvent::Navigate { delta: -1 });
		assert_eq!(view.query, "f");

		// Pressing Down steps forward to newer history ("foo"), then clears back to empty query.
		let (view, _) = state.step(InputEvent::Navigate { delta: 1 });
		assert_eq!(view.query, "foo");
		let (view, _) = state.step(InputEvent::Navigate { delta: 1 });
		assert!(view.query.is_empty());
		assert_eq!(view.selected_index, Some(0));

		// One more Down navigates the empty-query result list normally.
		let (view, _) = state.step(InputEvent::Navigate { delta: 1 });
		assert!(view.query.is_empty());
		assert_eq!(view.selected_index, Some(1));

		// Return to top, recall "foo", then press Space to exit history mode and pick the 2nd result.
		let _ = state.step(InputEvent::Navigate { delta: -1 });
		let (view, _) = state.step(InputEvent::Navigate { delta: -1 });
		assert_eq!(view.query, "foo");
		let (view, _) = state.step(InputEvent::QueryChanged {
			text: "foo ".into(),
			now_secs: 102,
		});
		assert_eq!(view.results.len(), 2);
		let (view, _) = state.step(InputEvent::Navigate { delta: 1 });
		assert_eq!(view.query, "foo ");
		assert_eq!(view.selected_index, Some(1));

		// Non-empty query at index 0 does not enter history on Up.
		let _ = state.step(InputEvent::Navigate { delta: -1 });
		let (view, _) = state.step(InputEvent::Navigate { delta: -1 });
		assert_eq!(view.query, "foo ");
		assert_eq!(view.selected_index, Some(0));

		// Recall "f" from default query history and press Space to enter FileSearch mode immediately.
		let _ = state.step(InputEvent::QueryChanged {
			text: String::new(),
			now_secs: 103,
		});
		let _ = state.step(InputEvent::Navigate { delta: -1 });
		let (view, _) = state.step(InputEvent::Navigate { delta: -1 });
		assert_eq!(view.query, "f");
		let (view, _) = state.step(InputEvent::QueryChanged {
			text: "f ".into(),
			now_secs: 103,
		});
		assert_eq!(view.mode, ModeId::FileSearch);
		assert!(view.query.is_empty());
	}

	#[test]
	fn prefix_modes_show_recent_items_on_empty_query_and_record_only_after_use() {
		let mut state = LauncherState::default();
		let _ = state.step(InputEvent::PanelShown {
			now_secs: 100,
			current_input_source: None,
		});

		// Entering and immediately cancelling FileSearch or Dictionary records nothing.
		let (view, effects) = state.step(InputEvent::QueryChanged {
			text: "f ".into(),
			now_secs: 101,
		});
		assert_eq!(view.mode, ModeId::FileSearch);
		assert!(view.results.is_empty());
		assert!(effects.is_empty());
		let (_, effects) = state.step(InputEvent::BackspaceOnEmpty);
		assert!(effects.is_empty());
		assert!(state.history().queries().is_empty());

		// Performing an action in FileSearch records the recent file without adding bare "f" to query history.
		let _ = state.step(InputEvent::QueryChanged {
			text: "f notes".into(),
			now_secs: 102,
		});
		let _ = state.step(InputEvent::FileSearchResults {
			request_id: 2,
			items: vec![file_record("notes.md", "/Users/dev/notes.md")],
			now_secs: 103,
		});
		let (_, effects) = state.step(InputEvent::Confirm { now_secs: 104 });
		assert!(effects.contains(&Effect::PersistHistory));
		assert!(state.history().queries().is_empty());

		// Re-entering FileSearch with empty query displays the recent file and preview immediately;
		// pressing Up at index 0 stays in FileSearch without triggering default query history.
		let _ = state.step(InputEvent::PanelShown {
			now_secs: 105,
			current_input_source: None,
		});
		let (view, _) = state.step(InputEvent::QueryChanged {
			text: "f ".into(),
			now_secs: 106,
		});
		assert_eq!(view.mode, ModeId::FileSearch);
		assert!(view.query.is_empty());
		assert_eq!(view.results.len(), 1);
		assert_eq!(view.results[0].title, "notes.md");
		assert!(matches!(
			view.detail_pane,
			Some(DetailPane::FilePreview { ref name, .. }) if name == "notes.md"
		));
		let (view, _) = state.step(InputEvent::Navigate { delta: -1 });
		assert!(view.query.is_empty());
		assert_eq!(view.selected_index, Some(0));

		// Dictionary lookup dismissed via PanelHidden records the entry without adding bare "d" to query history.
		let _ = state.step(InputEvent::BackspaceOnEmpty);
		let (_, effects) = state.step(InputEvent::QueryChanged {
			text: "d rust".into(),
			now_secs: 107,
		});
		let dict_req_id = match effects.first() {
			Some(Effect::QueryDictionary { request_id, .. }) => *request_id,
			other => panic!("expected QueryDictionary effect, got {other:?}"),
		};
		let entry = DictEntry::plain("rust", "a systems programming language", Some("Dict"));
		let _ = state.step(InputEvent::DictionaryResults {
			request_id: dict_req_id,
			entries: vec![entry.clone()],
			error: None,
		});
		let (hidden_view, effects) = state.step(InputEvent::PanelHidden);
		assert!(!hidden_view.visible);
		assert_eq!(hidden_view.mode, ModeId::Default);
		assert!(hidden_view.query.is_empty());
		assert!(hidden_view.results.is_empty());
		assert!(hidden_view.detail_pane.is_none());
		assert_eq!(effects, vec![Effect::PersistHistory]);
		assert!(state.history().queries().is_empty());
		assert_eq!(
			state.history().recent_dict_entries(),
			std::slice::from_ref(&entry)
		);

		// Re-opening starts fresh in Default mode, and entering Dictionary with empty
		// query immediately shows the recent entry.
		let (reopened, _) = state.step(InputEvent::PanelShown {
			now_secs: 108,
			current_input_source: None,
		});
		assert_eq!(reopened.mode, ModeId::Default);
		assert!(reopened.query.is_empty());
		let (view, _) = state.step(InputEvent::QueryChanged {
			text: "d ".into(),
			now_secs: 109,
		});
		assert_eq!(view.mode, ModeId::Dictionary);
		assert!(view.query.is_empty());
		assert_eq!(view.results.len(), 1);
		assert_eq!(view.results[0].title, "rust");
		assert_eq!(view.detail_pane, Some(DetailPane::Dictionary { entry }));
	}

	#[test]
	fn panel_hidden_resets_query_mode_and_transient_ui_state() {
		let mut state = LauncherState::default();
		let _ = state.step(InputEvent::AppsUpdated {
			items: vec![IndexRecord {
				id: "app:safari".into(),
				kind: ItemKind::App,
				title: "Safari".into(),
				subtitle: Some("/Applications/Safari.app".into()),
				aliases: vec![],
				icon_key: "/Applications/Safari.app".into(),
				payload: ItemPayload::App {
					bundle_id: Some("com.apple.Safari".into()),
					path: "/Applications/Safari.app".into(),
				},
			}],
			now_secs: 100,
		});

		// Default-mode query and open action menu are cleared when dismissed externally.
		let _ = state.step(InputEvent::PanelShown {
			now_secs: 101,
			current_input_source: None,
		});
		let _ = state.step(InputEvent::QueryChanged {
			text: "saf".into(),
			now_secs: 102,
		});
		let (view, _) = state.step(InputEvent::ToggleActionMenu);
		assert!(view.action_menu.open);

		let (hidden, effects) = state.step(InputEvent::PanelHidden);
		assert!(!hidden.visible);
		assert_eq!(hidden.mode, ModeId::Default);
		assert!(hidden.query.is_empty());
		assert!(!hidden.action_menu.open);
		assert!(hidden.results.is_empty());
		assert_eq!(hidden.window_tier, WindowTier::Compact);
		assert_eq!(effects, vec![Effect::PersistHistory]);
		assert_eq!(state.history().queries(), &["saf"]);

		let (reopened, _) = state.step(InputEvent::PanelShown {
			now_secs: 103,
			current_input_source: None,
		});
		assert!(reopened.visible);
		assert_eq!(reopened.mode, ModeId::Default);
		assert!(reopened.query.is_empty());
		assert!(!reopened.action_menu.open);

		// Prefix mode with an active query resets to Default on PanelHidden without recording a bare prefix.
		let (file_view, _) = state.step(InputEvent::QueryChanged {
			text: "f report".into(),
			now_secs: 104,
		});
		assert_eq!(file_view.mode, ModeId::FileSearch);
		assert_eq!(file_view.query, "report");

		let (hidden, effects) = state.step(InputEvent::PanelHidden);
		assert_eq!(hidden.mode, ModeId::Default);
		assert!(hidden.query.is_empty());
		assert!(effects.is_empty());
		assert_eq!(state.history().queries(), &["saf"]);

		let (reopened, _) = state.step(InputEvent::PanelShown {
			now_secs: 105,
			current_input_source: None,
		});
		assert_eq!(reopened.mode, ModeId::Default);
		assert!(reopened.query.is_empty());
	}

	#[test]
	fn escape_and_dismiss_save_default_queries_without_saving_special_mode_prefixes() {
		let mut state = LauncherState::default();
		let _ = state.step(InputEvent::AppsUpdated {
			items: vec![app_record("com.apple.Safari", "Safari", &[])],
			now_secs: 100,
		});

		// Escape with open action menu closes only the action menu and keeps the query intact.
		let _ = state.step(InputEvent::PanelShown {
			now_secs: 101,
			current_input_source: None,
		});
		let _ = state.step(InputEvent::QueryChanged {
			text: "saf".into(),
			now_secs: 102,
		});
		let (view, _) = state.step(InputEvent::ToggleActionMenu);
		assert!(view.action_menu.open);

		let (view, effects) = state.step(InputEvent::Cancel);
		assert!(view.visible);
		assert!(!view.action_menu.open);
		assert_eq!(view.query, "saf");
		assert!(effects.is_empty());
		assert!(state.history().queries().is_empty());

		// Pressing Escape again directly closes the panel and records the default-mode query.
		let (view, effects) = state.step(InputEvent::Cancel);
		assert!(!view.visible);
		assert!(view.query.is_empty());
		assert_eq!(effects, vec![Effect::PersistHistory, Effect::HidePanel]);
		assert_eq!(state.history().queries(), &["saf"]);

		// Typing text matching a mode prefix keyword in Default mode (without entering the mode)
		// is saved as a dismissed query and replaces the previous dismissed query instead of stacking.
		let _ = state.step(InputEvent::PanelShown {
			now_secs: 103,
			current_input_source: None,
		});
		let (view, _) = state.step(InputEvent::QueryChanged {
			text: "f".into(),
			now_secs: 104,
		});
		assert_eq!(view.mode, ModeId::Default);
		let (view, effects) = state.step(InputEvent::Cancel);
		assert!(!view.visible);
		assert_eq!(effects, vec![Effect::PersistHistory, Effect::HidePanel]);
		assert_eq!(state.history().queries(), &["f"]);

		// Dismissing with whitespace-only default query does not persist history.
		let _ = state.step(InputEvent::PanelShown {
			now_secs: 105,
			current_input_source: None,
		});
		let _ = state.step(InputEvent::QueryChanged {
			text: "   ".into(),
			now_secs: 106,
		});
		let (view, effects) = state.step(InputEvent::Cancel);
		assert!(!view.visible);
		assert_eq!(effects, vec![Effect::HidePanel]);
		assert_eq!(state.history().queries(), &["f"]);

		// Escape inside Windows or FileSearch mode closes directly without recording bare prefixes.
		for prefix_query in ["w ", "w safari", "f ", "f notes"] {
			let _ = state.step(InputEvent::PanelShown {
				now_secs: 107,
				current_input_source: None,
			});
			let (mode_view, _) = state.step(InputEvent::QueryChanged {
				text: prefix_query.into(),
				now_secs: 108,
			});
			assert_ne!(mode_view.mode, ModeId::Default);
			assert!(
				mode_view
					.footer_hints
					.iter()
					.all(|hint| hint.label != "Exit Mode")
			);

			let (hidden, effects) = state.step(InputEvent::Cancel);
			assert!(!hidden.visible);
			assert_eq!(hidden.mode, ModeId::Default);
			assert!(hidden.query.is_empty());
			assert_eq!(effects, vec![Effect::HidePanel]);
			assert_eq!(state.history().queries(), &["f"]);
		}
	}

	#[test]
	fn consecutive_dismissals_replace_previous_dismissed_query_until_confirmed() {
		let mut state = LauncherState::default();
		let _ = state.step(InputEvent::AppsUpdated {
			items: vec![
				app_record("com.apple.Safari", "Safari", &[]),
				app_record("com.tencent.xinWeChat", "WeChat", &[]),
			],
			now_secs: 100,
		});

		// First Cancel records a dismissed query.
		let _ = state.step(InputEvent::PanelShown {
			now_secs: 101,
			current_input_source: None,
		});
		let _ = state.step(InputEvent::QueryChanged {
			text: "typo1".into(),
			now_secs: 102,
		});
		let (_, effects) = state.step(InputEvent::Cancel);
		assert_eq!(effects, vec![Effect::PersistHistory, Effect::HidePanel]);
		assert_eq!(state.history().queries(), &["typo1"]);

		// Subsequent PanelHidden replaces the previous dismissed query.
		let _ = state.step(InputEvent::PanelShown {
			now_secs: 103,
			current_input_source: None,
		});
		let _ = state.step(InputEvent::QueryChanged {
			text: "saf".into(),
			now_secs: 104,
		});
		let (_, effects) = state.step(InputEvent::PanelHidden);
		assert_eq!(effects, vec![Effect::PersistHistory]);
		assert_eq!(state.history().queries(), &["saf"]);

		// Confirming the same query promotes it so a later dismissal does not overwrite it.
		let _ = state.step(InputEvent::PanelShown {
			now_secs: 105,
			current_input_source: None,
		});
		let _ = state.step(InputEvent::QueryChanged {
			text: "saf".into(),
			now_secs: 106,
		});
		let (_, effects) = state.step(InputEvent::Confirm { now_secs: 107 });
		assert!(effects.contains(&Effect::PersistHistory));
		assert_eq!(state.history().queries(), &["saf"]);

		// Dismissing a new query now prepends ahead of the confirmed entry, and a second dismiss
		// replaces only that newest dismissed entry.
		let _ = state.step(InputEvent::PanelShown {
			now_secs: 108,
			current_input_source: None,
		});
		let _ = state.step(InputEvent::QueryChanged {
			text: "draft1".into(),
			now_secs: 109,
		});
		let (_, effects) = state.step(InputEvent::Cancel);
		assert_eq!(effects, vec![Effect::PersistHistory, Effect::HidePanel]);
		assert_eq!(state.history().queries(), &["draft1", "saf"]);

		let _ = state.step(InputEvent::PanelShown {
			now_secs: 110,
			current_input_source: None,
		});
		let _ = state.step(InputEvent::QueryChanged {
			text: "draft2".into(),
			now_secs: 111,
		});
		let (_, effects) = state.step(InputEvent::Cancel);
		assert_eq!(effects, vec![Effect::PersistHistory, Effect::HidePanel]);
		assert_eq!(state.history().queries(), &["draft2", "saf"]);
		assert_eq!(
			state.take_pending_history_events(),
			vec![
				HistoryEvent::DismissedQuery("typo1".into()),
				HistoryEvent::DismissedQuery("saf".into()),
				HistoryEvent::Query("saf".into()),
				HistoryEvent::DismissedQuery("draft1".into()),
				HistoryEvent::DismissedQuery("draft2".into()),
			]
		);
	}

	#[test]
	fn windows_pruned_drops_closed_windows_and_preserves_live_ones() {
		let mut state = LauncherState::default();
		let win_a = IndexRecord {
			id: "win:101".into(),
			kind: ItemKind::Window,
			title: "Terminal".into(),
			subtitle: Some("Ghostty".into()),
			aliases: vec!["Ghostty".into()],
			icon_key: "pid:10".into(),
			payload: ItemPayload::Window {
				window_id: 101,
				app_name: "Ghostty".into(),
				pid: 10,
				space: None,
			},
		};
		let win_b = IndexRecord {
			id: "win:202".into(),
			kind: ItemKind::Window,
			title: "Notes".into(),
			subtitle: Some("Notes".into()),
			aliases: Vec::new(),
			icon_key: "pid:20".into(),
			payload: ItemPayload::Window {
				window_id: 202,
				app_name: "Notes".into(),
				pid: 20,
				space: None,
			},
		};

		let _ = state.step(InputEvent::WindowsUpdated {
			items: vec![win_a, win_b],
			now_secs: 100,
		});
		let (view, _) = state.step(InputEvent::PanelShown {
			now_secs: 100,
			current_input_source: None,
		});
		assert_eq!(view.results.len(), 2);

		// Pruning with only window 202 removes closed window 101 immediately.
		let (view, _) = state.step(InputEvent::WindowsPruned {
			live_window_ids: vec![202, 999],
			now_secs: 101,
		});
		assert_eq!(view.results.len(), 1);
		assert_eq!(view.results[0].id, "win:202");

		// Pruning with an empty live set removes all remaining windows.
		let (view, _) = state.step(InputEvent::WindowsPruned {
			live_window_ids: Vec::new(),
			now_secs: 102,
		});
		assert!(view.results.is_empty());
	}

	#[test]
	fn inline_calculator_evaluates_copies_and_avoids_false_positives() {
		let mut state = LauncherState::default();
		let _ = state.step(InputEvent::AppsUpdated {
			items: vec![
				app_record("com.pixelmator", "Pixelmator", &[]),
				app_record("com.apple.Safari", "Safari", &[]),
			],
			now_secs: 100,
		});
		let _ = state.step(InputEvent::PanelShown {
			now_secs: 100,
			current_input_source: None,
		});

		// Bare numbers, bare single-letter constants, and bare units do not hijack search.
		for trivial in ["2025", "e", "min", "s"] {
			let (view, _) = state.step(InputEvent::QueryChanged {
				text: trivial.into(),
				now_secs: 101,
			});
			assert!(
				view.results.iter().all(|r| r.kind != RowKind::Calculator),
				"expected no calculator row for trivial query {trivial:?}"
			);
		}

		// Bare word constant `pi` does not displace matching app `Pixelmator`.
		let (view, _) = state.step(InputEvent::QueryChanged {
			text: "pi".into(),
			now_secs: 102,
		});
		assert_eq!(view.results[0].kind, RowKind::App);
		assert_eq!(view.results[0].title, "Pixelmator");
		assert_eq!(view.results.last().unwrap().kind, RowKind::Calculator);

		// Dimensional calculation surfaces at index 0 with copy actions.
		let (view, _) = state.step(InputEvent::QueryChanged {
			text: "5000 MiB / 50 Mbps".into(),
			now_secs: 103,
		});
		assert_eq!(view.results.len(), 1);
		assert_eq!(view.results[0].kind, RowKind::Calculator);
		assert_eq!(view.results[0].title, "838.8608 s");
		assert_eq!(
			view.results[0].subtitle.as_deref(),
			Some("5000 MiB / 50 Mbps")
		);
		assert_eq!(view.results[0].badge.as_deref(), Some("Time"));

		// Action menu offers Copy Result, Copy Number Only, and Copy Expression.
		let (menu_view, _) = state.step(InputEvent::ToggleActionMenu);
		assert!(menu_view.action_menu.open);
		let titles: Vec<&str> = menu_view
			.action_menu
			.items
			.iter()
			.map(|item| item.title.as_str())
			.collect();
		assert_eq!(
			titles,
			vec!["Copy Result", "Copy Number Only", "Copy Expression"]
		);

		// Triggering Copy Number Only copies the bare scalar without the unit.
		let (_, effects) = state.step(InputEvent::TriggerAction {
			action_id: ACTION_CALC_COPY_VALUE.into(),
			now_secs: 104,
		});
		assert!(effects.contains(&Effect::CopyText {
			text: "838.8608".into(),
		}));
		assert!(effects.contains(&Effect::HidePanel));
		assert_eq!(state.history().queries(), ["5000 MiB / 50 Mbps"]);

		// Primary confirm copies the full formatted result.
		let _ = state.step(InputEvent::PanelShown {
			now_secs: 105,
			current_input_source: None,
		});
		let (view, _) = state.step(InputEvent::QueryChanged {
			text: "2^3!".into(),
			now_secs: 105,
		});
		assert_eq!(view.results[0].title, "64");
		let (_, effects) = state.step(InputEvent::Confirm { now_secs: 106 });
		assert!(effects.contains(&Effect::CopyText { text: "64".into() }));

		// Currency queries evaluate once exchange rates are populated on the state.
		state.set_exchange_rates(ExchangeRates::new("USD", [("CNY".into(), 6.71)], 100));
		let _ = state.step(InputEvent::PanelShown {
			now_secs: 107,
			current_input_source: None,
		});
		let (view, _) = state.step(InputEvent::QueryChanged {
			text: "1 usd in rmb".into(),
			now_secs: 107,
		});
		assert_eq!(view.results[0].kind, RowKind::Calculator);
		assert_eq!(view.results[0].title, "6.71 CNY");
		assert_eq!(view.results[0].badge.as_deref(), Some("Currency"));
	}

	#[test]
	fn currency_queries_trigger_fetch_deduplicate_and_refresh_when_stale() {
		let mut state = LauncherState::default();
		let _ = state.step(InputEvent::PanelShown {
			now_secs: 1_000,
			current_input_source: None,
		});

		// Bare currency unit `usd` must not trigger a network fetch.
		let (view, effects) = state.step(InputEvent::QueryChanged {
			text: "usd".into(),
			now_secs: 1_000,
		});
		assert!(view.results.is_empty());
		assert!(effects.is_empty());

		// Real currency expression emits FetchExchangeRates and renders a loading row.
		let (view, effects) = state.step(InputEvent::QueryChanged {
			text: "1 usd in rmb".into(),
			now_secs: 1_001,
		});
		assert_eq!(effects, vec![Effect::FetchExchangeRates]);
		assert_eq!(view.results[0].title, "Loading exchange rates…");
		assert_eq!(view.results[0].badge.as_deref(), Some("Currency"));

		// Additional edits while in flight do not emit duplicate fetches.
		let (view, effects) = state.step(InputEvent::QueryChanged {
			text: "10 usd in rmb".into(),
			now_secs: 1_002,
		});
		assert!(effects.is_empty());
		assert_eq!(view.results[0].title, "Loading exchange rates…");

		// Fetch failure surfaces an error row with a Retry action and suppresses auto-refetch during cooldown.
		let (view, effects) = state.step(InputEvent::ExchangeRatesUpdated {
			rates: None,
			error: Some("offline".into()),
			now_secs: 1_003,
		});
		assert!(effects.is_empty());
		assert_eq!(view.results[0].title, "Exchange rates unavailable");
		assert_eq!(view.results[0].subtitle.as_deref(), Some("offline"));

		// Confirming the error row retries immediately.
		let (view, effects) = state.step(InputEvent::Confirm { now_secs: 1_004 });
		assert_eq!(effects, vec![Effect::FetchExchangeRates]);
		assert_eq!(view.results[0].title, "Loading exchange rates…");

		// Successful response updates the visible result immediately.
		let rates = ExchangeRates::new("USD", [("CNY".into(), 6.71)], 1_005);
		let (view, effects) = state.step(InputEvent::ExchangeRatesUpdated {
			rates: Some(rates),
			error: None,
			now_secs: 1_005,
		});
		assert!(effects.is_empty());
		assert_eq!(view.results[0].title, "67.1 CNY");

		// Stale cached rates still evaluate immediately while triggering a background refresh.
		let stale_now = 1_005 + ashley_calc::DEFAULT_EXCHANGE_RATE_TTL_SECS + 10;
		let (view, effects) = state.step(InputEvent::QueryChanged {
			text: "1 usd in rmb".into(),
			now_secs: stale_now,
		});
		assert_eq!(view.results[0].title, "6.71 CNY");
		assert_eq!(effects, vec![Effect::FetchExchangeRates]);

		// Incompatible unit conversions display a clear error row with no copy action.
		let (view, effects) = state.step(InputEvent::QueryChanged {
			text: "1 usd in kg".into(),
			now_secs: 1_006,
		});
		assert!(effects.is_empty());
		assert_eq!(view.results[0].kind, RowKind::Calculator);
		assert_eq!(view.results[0].title, "Error: incompatible units");
		assert_eq!(view.results[0].subtitle.as_deref(), Some("1 usd in kg"));
		let (_, confirm_effects) = state.step(InputEvent::Confirm { now_secs: 1_006 });
		assert!(confirm_effects.is_empty());

		// Physical dimension mismatch shows the same error immediately without needing rates.
		let (view, _) = state.step(InputEvent::QueryChanged {
			text: "1 m + 2 s".into(),
			now_secs: 1_007,
		});
		assert_eq!(view.results[0].title, "Error: incompatible units");
	}

	#[test]
	fn default_mode_excludes_windows_on_typed_query_and_window_mode_handles_switching() {
		let mut state = LauncherState::default();
		let _ = state.step(InputEvent::AppsUpdated {
			items: vec![app_record("com.apple.Safari", "Safari", &[])],
			now_secs: 100,
		});
		let _ = state.step(InputEvent::WindowsUpdated {
			items: vec![
				window_record("win:10", "Rust Docs", 10, 500),
				window_record("win:20", "Safari Home", 20, 500),
			],
			now_secs: 100,
		});

		// Empty default query still surfaces open windows.
		let (view, _) = state.step(InputEvent::PanelShown {
			now_secs: 101,
			current_input_source: None,
		});
		assert_eq!(view.mode, ModeId::Default);
		assert_eq!(
			view
				.results
				.iter()
				.map(|r| r.id.as_str())
				.collect::<Vec<_>>(),
			vec!["win:10", "win:20"]
		);

		// Typed default query matches apps/commands only and excludes open windows.
		let (view, _) = state.step(InputEvent::QueryChanged {
			text: "safari".into(),
			now_secs: 102,
		});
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
			now_secs: 103,
		});
		assert!(view.results.is_empty());

		// Entering window mode via `w ` lists all open windows immediately with no detail pane.
		let (view, effects) = state.step(InputEvent::QueryChanged {
			text: "w ".into(),
			now_secs: 104,
		});
		assert_eq!(view.mode, ModeId::Windows);
		assert_eq!(view.mode_pill.as_deref(), Some("Windows"));
		assert!(view.query.is_empty());
		assert!(view.detail_pane.is_none());
		assert!(effects.is_empty());
		assert_eq!(
			view
				.results
				.iter()
				.map(|r| r.id.as_str())
				.collect::<Vec<_>>(),
			vec!["win:10", "win:20"]
		);

		// Pressing Backspace on empty returns to default mode without recording history.
		let (view, effects) = state.step(InputEvent::BackspaceOnEmpty);
		assert_eq!(view.mode, ModeId::Default);
		assert!(effects.is_empty());
		assert!(state.history().queries().is_empty());

		// Typing `w safari` enters window mode with remainder query and excludes the Safari app.
		let (view, effects) = state.step(InputEvent::QueryChanged {
			text: "w safari".into(),
			now_secs: 105,
		});
		assert_eq!(view.mode, ModeId::Windows);
		assert_eq!(view.query, "safari");
		assert!(effects.is_empty());
		assert_eq!(
			view
				.results
				.iter()
				.map(|r| r.id.as_str())
				.collect::<Vec<_>>(),
			vec!["win:20"]
		);

		// Live window updates and pruning refresh results while in window mode.
		let (view, _) = state.step(InputEvent::WindowsUpdated {
			items: vec![
				window_record("win:10", "Rust Docs", 10, 500),
				window_record("win:20", "Safari Home", 20, 500),
				window_record("win:30", "Safari Tabs", 30, 500),
			],
			now_secs: 106,
		});
		assert_eq!(
			view
				.results
				.iter()
				.map(|r| r.id.as_str())
				.collect::<Vec<_>>(),
			vec!["win:20", "win:30"]
		);

		let (view, _) = state.step(InputEvent::WindowsPruned {
			live_window_ids: vec![10, 30],
			now_secs: 107,
		});
		assert_eq!(
			view
				.results
				.iter()
				.map(|r| r.id.as_str())
				.collect::<Vec<_>>(),
			vec!["win:30"]
		);

		// Confirming focuses the window, records frecency, does not record bare `"w"`, and hides panel.
		let (view, effects) = state.step(InputEvent::Confirm { now_secs: 108 });
		assert!(!view.visible);
		assert_eq!(view.mode, ModeId::Default);
		assert_eq!(
			effects,
			vec![
				Effect::FocusWindow {
					window_id: 30,
					pid: 500,
				},
				Effect::PersistFrecency,
				Effect::HidePanel,
			]
		);
		assert_eq!(state.frecency().get("win:30").unwrap().count, 1);
		assert!(state.history().queries().is_empty());
	}

	#[test]
	fn dictionary_first_keystroke_keeps_history_visible_until_results_arrive() {
		let mut history = HistoryStore::new();
		let cached = DictEntry::plain("apple", "A round fruit.", Some("macOS Dictionary"));
		history.record_dict_entry(cached.clone());

		let mut state = LauncherState::with_persisted(Config::default(), FrecencyStore::new(), history);
		let _ = state.step(InputEvent::PanelShown {
			now_secs: 100,
			current_input_source: None,
		});

		// Entering Dictionary mode with empty query displays recent history.
		let (view, effects) = state.step(InputEvent::QueryChanged {
			text: "d ".into(),
			now_secs: 101,
		});
		assert!(effects.is_empty());
		assert_eq!(view.mode, ModeId::Dictionary);
		assert_eq!(view.window_tier, WindowTier::Expanded);
		assert_eq!(view.results.len(), 1);
		assert_eq!(view.results[0].title, "apple");
		assert_eq!(
			view.detail_pane,
			Some(DetailPane::Dictionary {
				entry: cached.clone()
			})
		);

		// Typing the first character dispatches a lookup without clearing the list
		// or collapsing the split detail pane while results are in flight.
		let (view, effects) = state.step(InputEvent::QueryChanged {
			text: "s".into(),
			now_secs: 102,
		});
		assert_eq!(
			effects,
			vec![Effect::QueryDictionary {
				request_id: 2,
				query: "s".into(),
				limit: 20,
			}]
		);
		assert_eq!(view.window_tier, WindowTier::Expanded);
		assert_eq!(view.results.len(), 1);
		assert_eq!(view.results[0].title, "apple");
		assert_eq!(
			view.detail_pane,
			Some(DetailPane::Dictionary {
				entry: cached.clone()
			})
		);

		// Fresh results replace the preserved history items smoothly.
		let fresh = DictEntry::plain("serendipity", "Happy chance.", Some("macOS Dictionary"));
		let (view, _) = state.step(InputEvent::DictionaryResults {
			request_id: 2,
			entries: vec![fresh.clone()],
			error: None,
		});
		assert_eq!(view.results.len(), 1);
		assert_eq!(view.results[0].title, "serendipity");
		assert_eq!(
			view.detail_pane,
			Some(DetailPane::Dictionary { entry: fresh })
		);

		// An empty result shows the empty-state message and keeps it steady while
		// refining the unmatched query so the panel does not bounce.
		let _ = state.step(InputEvent::QueryChanged {
			text: "zzzz".into(),
			now_secs: 103,
		});
		let (view, _) = state.step(InputEvent::DictionaryResults {
			request_id: 3,
			entries: Vec::new(),
			error: None,
		});
		assert!(view.results.is_empty());
		assert!(matches!(
			view.detail_pane,
			Some(DetailPane::Message { ref title, .. }) if title == "No Definitions Found"
		));

		let (view, _) = state.step(InputEvent::QueryChanged {
			text: "zzzzz".into(),
			now_secs: 104,
		});
		assert_eq!(view.window_tier, WindowTier::Expanded);
		assert!(matches!(
			view.detail_pane,
			Some(DetailPane::Message { ref title, .. }) if title == "No Definitions Found"
		));
	}

	#[test]
	fn hides_row_badges_in_special_modes_and_keeps_them_in_default_mode() {
		let mut history = HistoryStore::new();
		history.record_dict_entry(DictEntry::plain(
			"apple",
			"A round fruit.",
			Some("macOS Dictionary"),
		));

		let mut state = LauncherState::with_persisted(Config::default(), FrecencyStore::new(), history);
		let _ = state.step(InputEvent::AppsUpdated {
			items: vec![app_record("com.apple.Safari", "Safari", &[])],
			now_secs: 100,
		});
		let _ = state.step(InputEvent::WindowsUpdated {
			items: vec![window_record("win:1", "GitHub", 1, 100)],
			now_secs: 100,
		});

		// Default mode preserves category badges to distinguish mixed result kinds.
		let (default_empty, _) = state.step(InputEvent::PanelShown {
			now_secs: 101,
			current_input_source: None,
		});
		assert!(
			default_empty
				.results
				.iter()
				.any(|row| row.kind == RowKind::Window && row.badge.as_deref() == Some("Window"))
		);

		let (default_app, _) = state.step(InputEvent::QueryChanged {
			text: "Safari".into(),
			now_secs: 102,
		});
		assert_eq!(default_app.results[0].kind, RowKind::App);
		assert_eq!(default_app.results[0].badge.as_deref(), Some("App"));

		// Windows (`w `) mode omits the redundant "Window" badge.
		let (windows_view, _) = state.step(InputEvent::QueryChanged {
			text: "w ".into(),
			now_secs: 103,
		});
		assert_eq!(windows_view.mode, ModeId::Windows);
		assert_eq!(windows_view.results.len(), 1);
		assert_eq!(windows_view.results[0].badge, None);

		// Exit Windows mode and enter FileSearch (`f `) mode.
		let _ = state.step(InputEvent::BackspaceOnEmpty);
		let (_, effects) = state.step(InputEvent::QueryChanged {
			text: "f ".into(),
			now_secs: 104,
		});
		assert!(effects.is_empty());
		let (_, effects) = state.step(InputEvent::QueryChanged {
			text: "readme".into(),
			now_secs: 105,
		});
		let file_request_id = match effects.first() {
			Some(Effect::SearchFiles { request_id, .. }) => *request_id,
			other => panic!("expected SearchFiles effect, got {other:?}"),
		};
		let (files_view, _) = state.step(InputEvent::FileSearchResults {
			request_id: file_request_id,
			items: vec![file_record("README.md", "/tmp/README.md")],
			now_secs: 105,
		});
		assert_eq!(files_view.mode, ModeId::FileSearch);
		assert_eq!(files_view.results.len(), 1);
		assert_eq!(files_view.results[0].badge, None);

		// Exit FileSearch mode and enter Dictionary (`d `) mode.
		let _ = state.step(InputEvent::QueryChanged {
			text: String::new(),
			now_secs: 106,
		});
		let _ = state.step(InputEvent::BackspaceOnEmpty);
		let (dict_history_view, _) = state.step(InputEvent::QueryChanged {
			text: "d ".into(),
			now_secs: 107,
		});
		assert_eq!(dict_history_view.mode, ModeId::Dictionary);
		assert_eq!(dict_history_view.results.len(), 1);
		assert_eq!(dict_history_view.results[0].badge, None);

		let (_, effects) = state.step(InputEvent::QueryChanged {
			text: "serendipity".into(),
			now_secs: 108,
		});
		let dict_request_id = match effects.first() {
			Some(Effect::QueryDictionary { request_id, .. }) => *request_id,
			other => panic!("expected QueryDictionary effect, got {other:?}"),
		};
		let (dict_view, _) = state.step(InputEvent::DictionaryResults {
			request_id: dict_request_id,
			entries: vec![DictEntry::plain(
				"serendipity",
				"Happy chance.",
				Some("macOS Dictionary"),
			)],
			error: None,
		});
		assert_eq!(dict_view.results.len(), 1);
		assert_eq!(dict_view.results[0].badge, None);
	}

	#[test]
	fn hides_row_icons_in_dictionary_mode_and_keeps_them_elsewhere() {
		let mut history = HistoryStore::new();
		history.record_dict_entry(DictEntry::plain(
			"apple",
			"A round fruit.",
			Some("macOS Dictionary"),
		));

		let mut state = LauncherState::with_persisted(Config::default(), FrecencyStore::new(), history);
		let _ = state.step(InputEvent::AppsUpdated {
			items: vec![app_record("com.apple.Safari", "Safari", &[])],
			now_secs: 100,
		});
		let _ = state.step(InputEvent::WindowsUpdated {
			items: vec![window_record("win:1", "GitHub", 1, 100)],
			now_secs: 100,
		});
		let _ = state.step(InputEvent::DisksUpdated {
			items: vec![disk_record(
				"Backup",
				"/Volumes/Backup",
				"External Disk",
				&[],
			)],
			now_secs: 100,
		});

		let _ = state.step(InputEvent::PanelShown {
			now_secs: 101,
			current_input_source: None,
		});
		let (default_app, _) = state.step(InputEvent::QueryChanged {
			text: "Safari".into(),
			now_secs: 102,
		});
		assert!(default_app.results[0].icon_key.is_some());

		let (windows_view, _) = state.step(InputEvent::QueryChanged {
			text: "w ".into(),
			now_secs: 103,
		});
		assert!(windows_view.results[0].icon_key.is_some());

		let _ = state.step(InputEvent::BackspaceOnEmpty);
		let (eject_view, _) = state.step(InputEvent::QueryChanged {
			text: "e ".into(),
			now_secs: 104,
		});
		assert!(eject_view.results[0].icon_key.is_some());

		let _ = state.step(InputEvent::BackspaceOnEmpty);
		let (_, effects) = state.step(InputEvent::QueryChanged {
			text: "f readme".into(),
			now_secs: 105,
		});
		let file_request_id = match effects.first() {
			Some(Effect::SearchFiles { request_id, .. }) => *request_id,
			other => panic!("expected SearchFiles effect, got {other:?}"),
		};
		let (files_view, _) = state.step(InputEvent::FileSearchResults {
			request_id: file_request_id,
			items: vec![file_record("README.md", "/tmp/README.md")],
			now_secs: 105,
		});
		assert!(files_view.results[0].icon_key.is_some());

		// Dictionary (`d `) mode omits redundant row icons for both recent history and lookup hits.
		let _ = state.step(InputEvent::QueryChanged {
			text: String::new(),
			now_secs: 106,
		});
		let _ = state.step(InputEvent::BackspaceOnEmpty);
		let (dict_history_view, _) = state.step(InputEvent::QueryChanged {
			text: "d ".into(),
			now_secs: 107,
		});
		assert_eq!(dict_history_view.mode, ModeId::Dictionary);
		assert_eq!(dict_history_view.results.len(), 1);
		assert_eq!(dict_history_view.results[0].icon_key, None);

		let (_, effects) = state.step(InputEvent::QueryChanged {
			text: "serendipity".into(),
			now_secs: 108,
		});
		let dict_request_id = match effects.first() {
			Some(Effect::QueryDictionary { request_id, .. }) => *request_id,
			other => panic!("expected QueryDictionary effect, got {other:?}"),
		};
		let (dict_view, _) = state.step(InputEvent::DictionaryResults {
			request_id: dict_request_id,
			entries: vec![DictEntry::plain(
				"serendipity",
				"Happy chance.",
				Some("macOS Dictionary"),
			)],
			error: None,
		});
		assert_eq!(dict_view.results.len(), 1);
		assert_eq!(dict_view.results[0].icon_key, None);
	}

	#[test]
	fn replay_system_setting_search_confirm_and_actions() {
		let mut state = LauncherState::default();
		let _ = state.step(InputEvent::SystemSettingsUpdated {
			items: vec![
				IndexRecord {
					id: "setting:com.apple.Mouse-Settings.extension".into(),
					kind: ItemKind::SystemSetting,
					title: "Mouse".into(),
					subtitle: Some("System Settings".into()),
					aliases: vec!["鼠标".into(), "滑鼠".into()],
					icon_key: "file:/System/Library/ExtensionKit/Extensions/MouseExtension.appex".into(),
					payload: ItemPayload::SystemSetting {
						url: Some("x-apple.systempreferences:com.apple.Mouse-Settings.extension".into()),
						path: None,
					},
				},
				IndexRecord {
					id: "setting:prefpane:com.oracle.java.JavaControlPanel".into(),
					kind: ItemKind::SystemSetting,
					title: "Java".into(),
					subtitle: Some("System Settings".into()),
					aliases: Vec::new(),
					icon_key: "file:/Library/PreferencePanes/JavaControlPanel.prefPane".into(),
					payload: ItemPayload::SystemSetting {
						url: None,
						path: Some("/Library/PreferencePanes/JavaControlPanel.prefPane".into()),
					},
				},
			],
			now_secs: 100,
		});

		let _ = state.step(InputEvent::PanelShown {
			now_secs: 100,
			current_input_source: None,
		});

		// Bilingual Chinese pinyin matches Mouse and displays the System Settings badge.
		let (view, _) = state.step(InputEvent::QueryChanged {
			text: "shubiao".into(),
			now_secs: 101,
		});
		assert_eq!(view.results.len(), 1);
		assert_eq!(view.results[0].kind, RowKind::SystemSetting);
		assert_eq!(view.results[0].title, "Mouse");
		assert_eq!(view.results[0].badge.as_deref(), Some("System Settings"));
		assert_eq!(view.results[0].matched_alias.as_deref(), Some("鼠标"));

		// Action menu offers Open System Setting and Copy Settings URL (no Reveal for system URL items).
		let (menu_view, _) = state.step(InputEvent::ToggleActionMenu);
		let action_ids: Vec<&str> = menu_view
			.action_menu
			.items
			.iter()
			.map(|a| a.id.as_str())
			.collect();
		assert_eq!(
			action_ids,
			vec![
				ACTION_OPEN_SYSTEM_SETTING,
				ACTION_COPY_URL,
				ACTION_RESET_RANKING,
			]
		);

		// Trigger Copy Settings URL.
		let (_, effects) = state.step(InputEvent::TriggerAction {
			action_id: ACTION_COPY_URL.into(),
			now_secs: 102,
		});
		assert_eq!(
			effects,
			vec![
				Effect::CopyText {
					text: "x-apple.systempreferences:com.apple.Mouse-Settings.extension".into(),
				},
				Effect::PersistHistory,
				Effect::HidePanel,
			]
		);

		// Confirming opens the URL and records frecency.
		let _ = state.step(InputEvent::PanelShown {
			now_secs: 103,
			current_input_source: None,
		});
		let _ = state.step(InputEvent::QueryChanged {
			text: "mouse".into(),
			now_secs: 104,
		});
		let (_, effects) = state.step(InputEvent::Confirm { now_secs: 105 });
		assert_eq!(
			effects,
			vec![
				Effect::OpenUrl {
					url: "x-apple.systempreferences:com.apple.Mouse-Settings.extension".into(),
				},
				Effect::PersistFrecency,
				Effect::PersistHistory,
				Effect::HidePanel,
			]
		);
		assert_eq!(
			state
				.frecency()
				.get("setting:com.apple.Mouse-Settings.extension")
				.unwrap()
				.count,
			1
		);

		// Recently opened system settings appear on empty default query when show_recent is enabled.
		let (recent_view, _) = state.step(InputEvent::PanelShown {
			now_secs: 106,
			current_input_source: None,
		});
		assert_eq!(recent_view.results.len(), 1);
		assert_eq!(recent_view.results[0].title, "Mouse");

		// Third-party .prefPane opens via OpenFile and supports Reveal in File Manager + Copy Path.
		let _ = state.step(InputEvent::QueryChanged {
			text: "java".into(),
			now_secs: 107,
		});
		let (pref_menu, _) = state.step(InputEvent::ToggleActionMenu);
		let pref_action_ids: Vec<&str> = pref_menu
			.action_menu
			.items
			.iter()
			.map(|a| a.id.as_str())
			.collect();
		assert_eq!(
			pref_action_ids,
			vec![
				ACTION_OPEN_SYSTEM_SETTING,
				ACTION_REVEAL_PATH,
				ACTION_COPY_PATH,
				ACTION_RESET_RANKING,
			]
		);
		let _ = state.step(InputEvent::ToggleActionMenu);
		let (_, effects) = state.step(InputEvent::Confirm { now_secs: 108 });
		assert_eq!(
			effects,
			vec![
				Effect::OpenFile {
					path: "/Library/PreferencePanes/JavaControlPanel.prefPane".into(),
				},
				Effect::PersistFrecency,
				Effect::PersistHistory,
				Effect::HidePanel,
			]
		);
	}

	fn disk_record(
		title: &str,
		mount_point: &str,
		kind_label: &str,
		aliases: &[&str],
	) -> IndexRecord {
		IndexRecord {
			id: format!("disk:{mount_point}"),
			kind: ItemKind::Disk,
			title: title.into(),
			subtitle: Some(format!("{kind_label} · {mount_point}")),
			aliases: aliases.iter().map(|s| (*s).to_owned()).collect(),
			icon_key: format!("volume:{mount_point}"),
			payload: ItemPayload::Disk {
				mount_point: mount_point.into(),
				bsd_name: Some("disk4s1".into()),
				whole_disk: Some("disk4".into()),
				kind_label: kind_label.into(),
				size_bytes: Some(1_000_000_000),
			},
		}
	}

	#[test]
	fn default_mode_runs_eject_all_disks_command() {
		let mut state = LauncherState::default();
		let _ = state.step(InputEvent::PanelShown {
			now_secs: 100,
			current_input_source: None,
		});

		// Match by English title.
		let (view, _) = state.step(InputEvent::QueryChanged {
			text: "eject all".into(),
			now_secs: 101,
		});
		assert_eq!(view.mode, ModeId::Default);
		assert_eq!(view.results[0].id, "cmd:eject-all-disks");
		assert_eq!(view.results[0].title, "Eject All Disks");
		assert_eq!(view.results[0].badge.as_deref(), Some("Command"));

		// Without Chinese in preferred languages, Simplified Chinese aliases are not attached.
		let (en_only_zh_query, _) = state.step(InputEvent::QueryChanged {
			text: "tanchu".into(),
			now_secs: 102,
		});
		assert!(en_only_zh_query.results.is_empty());

		// Enabling Simplified Chinese exposes Simplified Chinese aliases (and excludes Traditional).
		state.set_preferred_languages(&["zh-Hans-US", "en-US"]);
		let (zh_view, _) = state.step(InputEvent::QueryChanged {
			text: "tanchu".into(),
			now_secs: 103,
		});
		assert_eq!(zh_view.results[0].id, "cmd:eject-all-disks");

		let (view, effects) = state.step(InputEvent::Confirm { now_secs: 104 });
		assert!(!view.visible);
		assert_eq!(
			effects,
			vec![
				Effect::PersistFrecency,
				Effect::PersistHistory,
				Effect::EjectAllDisks,
				Effect::HidePanel,
			]
		);
		assert_eq!(
			state.frecency().get("cmd:eject-all-disks").unwrap().count,
			1
		);
	}

	#[test]
	fn replay_eject_prefix_mode_filters_and_ejects_selected_disk() {
		let mut state = LauncherState::default();
		let _ = state.step(InputEvent::PanelShown {
			now_secs: 100,
			current_input_source: None,
		});

		// Entering Eject mode with no mounted disks shows the empty placeholder and requests a refresh.
		let (empty_view, effects) = state.step(InputEvent::QueryChanged {
			text: "e ".into(),
			now_secs: 101,
		});
		assert_eq!(empty_view.mode, ModeId::Eject);
		assert_eq!(empty_view.mode_pill.as_deref(), Some("Eject"));
		assert_eq!(empty_view.placeholder, "No ejectable disks");
		assert_eq!(empty_view.window_tier, WindowTier::Compact);
		assert!(empty_view.results.is_empty());
		assert_eq!(effects, vec![Effect::RefreshDisks]);

		// Delivering mounted removable disks updates the open Eject mode immediately.
		let (view, _) = state.step(InputEvent::DisksUpdated {
			items: vec![
				disk_record(
					"SanDisk Extreme",
					"/Volumes/SanDisk Extreme",
					"External Drive",
					&["External Drive", "外置硬盘", "USB"],
				),
				disk_record(
					"Firefox",
					"/Volumes/Firefox",
					"Disk Image",
					&["Disk Image", "磁盘镜像", "dmg"],
				),
			],
			now_secs: 102,
		});
		assert_eq!(view.placeholder, "Search ejectable disks…");
		assert_eq!(view.window_tier, WindowTier::Expanded);
		assert_eq!(view.results.len(), 2);
		assert!(view.results.iter().all(|r| r.badge.is_none()));
		assert_eq!(view.results[0].kind, RowKind::Disk);

		// Filtering in Eject mode does not re-emit RefreshDisks on every keystroke.
		let (filtered, effects) = state.step(InputEvent::QueryChanged {
			text: "dmg".into(),
			now_secs: 103,
		});
		assert!(effects.is_empty());
		assert_eq!(filtered.results.len(), 1);
		assert_eq!(filtered.results[0].title, "Firefox");

		// Action menu offers Eject Disk, Reveal in File Manager, and Copy Path.
		let (menu_view, _) = state.step(InputEvent::ToggleActionMenu);
		let action_ids: Vec<&str> = menu_view
			.action_menu
			.items
			.iter()
			.map(|a| a.id.as_str())
			.collect();
		assert_eq!(
			action_ids,
			vec![
				ACTION_EJECT_DISK,
				ACTION_REVEAL_PATH,
				ACTION_COPY_PATH,
				ACTION_RESET_RANKING,
			]
		);

		let (_, copy_effects) = state.step(InputEvent::TriggerAction {
			action_id: ACTION_COPY_PATH.into(),
			now_secs: 104,
		});
		assert_eq!(
			copy_effects,
			vec![
				Effect::CopyText {
					text: "/Volumes/Firefox".into(),
				},
				Effect::HidePanel,
			]
		);

		// Re-open, enter Eject mode via prefix with query, and confirm ejection.
		let _ = state.step(InputEvent::PanelShown {
			now_secs: 105,
			current_input_source: None,
		});
		let (view, enter_effects) = state.step(InputEvent::QueryChanged {
			text: "e sandisk".into(),
			now_secs: 106,
		});
		assert_eq!(view.mode, ModeId::Eject);
		assert_eq!(view.query, "sandisk");
		assert_eq!(enter_effects, vec![Effect::RefreshDisks]);
		assert_eq!(view.results.len(), 1);
		assert_eq!(view.results[0].title, "SanDisk Extreme");

		let (view, effects) = state.step(InputEvent::Confirm { now_secs: 107 });
		assert!(!view.visible);
		assert_eq!(
			effects,
			vec![
				Effect::EjectDisk {
					mount_point: "/Volumes/SanDisk Extreme".into(),
					bsd_name: Some("disk4s1".into()),
				},
				Effect::PersistFrecency,
				Effect::HidePanel,
			]
		);
		// Eject mode must never record its query into default-mode query history.
		assert!(state.history().queries().is_empty());

		// Backspace on empty input exits Eject mode cleanly back to Default.
		let _ = state.step(InputEvent::PanelShown {
			now_secs: 108,
			current_input_source: None,
		});
		let _ = state.step(InputEvent::EnterMode {
			mode: ModeId::Eject,
			now_secs: 109,
		});
		let (back_view, _) = state.step(InputEvent::BackspaceOnEmpty);
		assert_eq!(back_view.mode, ModeId::Default);
	}

	#[test]
	fn suppresses_matched_alias_chip_when_subtitle_already_shows_it() {
		let mut state = LauncherState::new(Config::default());
		let calc = IndexRecord {
			id: "app:com.apple.calculator".into(),
			kind: ItemKind::App,
			title: "计算器".into(),
			subtitle: Some("Calculator".into()),
			aliases: vec!["Calculator".into(), "計算機".into()],
			icon_key: "app:/System/Applications/Calculator.app".into(),
			payload: ItemPayload::App {
				bundle_id: Some("com.apple.calculator".into()),
				path: "/System/Applications/Calculator.app".into(),
			},
		};
		let _ = state.step(InputEvent::AppsUpdated {
			items: vec![calc],
			now_secs: 200,
		});
		let _ = state.step(InputEvent::PanelShown {
			now_secs: 200,
			current_input_source: None,
		});

		// Matching the English alias already rendered as the subtitle hides the duplicate chip.
		let (en_view, _) = state.step(InputEvent::QueryChanged {
			text: "calc".into(),
			now_secs: 201,
		});
		assert_eq!(en_view.results[0].title, "计算器");
		assert_eq!(en_view.results[0].subtitle.as_deref(), Some("Calculator"));
		assert_eq!(en_view.results[0].matched_alias, None);
		assert!(en_view.results[0].alias_highlights.is_empty());

		// Matching another alias (such as Traditional Chinese) still surfaces the alias and its highlight spans.
		let (tw_view, _) = state.step(InputEvent::QueryChanged {
			text: "計算".into(),
			now_secs: 202,
		});
		assert_eq!(tw_view.results[0].title, "计算器");
		assert_eq!(tw_view.results[0].subtitle.as_deref(), Some("Calculator"));
		assert_eq!(tw_view.results[0].matched_alias.as_deref(), Some("計算機"));
		assert_eq!(
			tw_view.results[0].alias_highlights,
			vec![HighlightSpan {
				start: 0,
				end: "計算".len() as u32,
			}]
		);
	}

	#[test]
	fn replay_query_aware_frecency_keeps_per_query_winners_separate() {
		let mut state = LauncherState::default();
		let _ = state.step(InputEvent::AppsUpdated {
			items: vec![app_record(
				"com.apple.systempreferences",
				"System Settings",
				&["系统设置"],
			)],
			now_secs: 1_000,
		});

		// Pick Ashley Settings 10 times via "ash".
		for i in 0..10 {
			let t = 1_000 + i * 10;
			let _ = state.step(InputEvent::PanelShown {
				now_secs: t,
				current_input_source: None,
			});
			let (view, _) = state.step(InputEvent::QueryChanged {
				text: "ash".into(),
				now_secs: t + 1,
			});
			assert_eq!(view.results[0].title, "Ashley Settings");
			let _ = state.step(InputEvent::Confirm { now_secs: t + 2 });
		}

		// Pick System Settings 3 times via "set".
		for i in 0..3 {
			let t = 1_200 + i * 10;
			let _ = state.step(InputEvent::PanelShown {
				now_secs: t,
				current_input_source: None,
			});
			let (view, _) = state.step(InputEvent::QueryChanged {
				text: "set".into(),
				now_secs: t + 1,
			});
			let idx = view
				.results
				.iter()
				.position(|row| row.title == "System Settings")
				.expect("System Settings row");
			let _ = state.step(InputEvent::SelectIndex { index: idx as u32 });
			let _ = state.step(InputEvent::Confirm { now_secs: t + 2 });
		}

		// Searching "set" now ranks System Settings above Ashley Settings despite lower global count.
		let _ = state.step(InputEvent::PanelShown {
			now_secs: 1_300,
			current_input_source: None,
		});
		let (view, _) = state.step(InputEvent::QueryChanged {
			text: "set".into(),
			now_secs: 1_301,
		});
		assert_eq!(view.results[0].title, "System Settings");
		assert_eq!(view.results[1].title, "Ashley Settings");
	}

	#[test]
	fn action_menu_keeps_footer_hints_and_marks_actions_button_active() {
		let mut state = LauncherState::default();
		let _ = state.step(InputEvent::AppsUpdated {
			items: vec![app_record("com.apple.Safari", "Safari", &[])],
			now_secs: 100,
		});
		let _ = state.step(InputEvent::PanelShown {
			now_secs: 101,
			current_input_source: None,
		});
		let (view, _) = state.step(InputEvent::QueryChanged {
			text: "saf".into(),
			now_secs: 102,
		});

		assert_eq!(
			view.footer_hints,
			vec![
				FooterHint {
					action: FooterAction::TriggerAction {
						action_id: ACTION_LAUNCH_APP.into(),
					},
					key: "↩".into(),
					label: "Launch Application".into(),
					active: false,
				},
				FooterHint {
					action: FooterAction::ToggleActionMenu,
					key: "⌘K".into(),
					label: "Actions".into(),
					active: false,
				},
			]
		);

		let (open_view, _) = state.step(InputEvent::ToggleActionMenu);
		assert!(open_view.action_menu.open);
		assert_eq!(
			open_view.footer_hints,
			vec![
				FooterHint {
					action: FooterAction::TriggerAction {
						action_id: ACTION_LAUNCH_APP.into(),
					},
					key: "↩".into(),
					label: "Launch Application".into(),
					active: false,
				},
				FooterHint {
					action: FooterAction::ToggleActionMenu,
					key: "⌘K".into(),
					label: "Actions".into(),
					active: true,
				},
			]
		);

		let (closed_view, _) = state.step(InputEvent::Cancel);
		assert!(!closed_view.action_menu.open);
		assert_eq!(closed_view.footer_hints, view.footer_hints);
	}

	fn dir_record(name: &str, path: &str) -> IndexRecord {
		IndexRecord {
			id: format!("file:{path}"),
			kind: ItemKind::File,
			title: name.into(),
			subtitle: Some(path.into()),
			aliases: Vec::new(),
			icon_key: format!("file:{path}"),
			payload: ItemPayload::File {
				path: path.into(),
				is_dir: true,
				size_bytes: None,
				modified_unix_secs: Some(1_700_000_000),
			},
		}
	}

	#[test]
	fn file_mode_path_query_lists_directory_and_tab_fills_selected_path() {
		let mut state = LauncherState::default();
		let _ = state.step(InputEvent::PanelShown {
			now_secs: 100,
			current_input_source: None,
		});

		let (view, effects) = state.step(InputEvent::QueryChanged {
			text: "f ~/".into(),
			now_secs: 101,
		});
		assert_eq!(view.mode, ModeId::FileSearch);
		assert_eq!(view.query, "~/");
		assert_eq!(
			effects,
			vec![Effect::MatchFilePath {
				request_id: 1,
				query: "~/".into(),
				limit: FILE_PATH_MATCH_LIMIT,
			}]
		);

		// Tab is ignored while the path lookup is still in flight.
		let (in_flight_view, in_flight_effects) =
			state.step(InputEvent::CompleteSelection { now_secs: 102 });
		assert_eq!(in_flight_view.query, "~/");
		assert!(in_flight_effects.is_empty());

		let (view, _) = state.step(InputEvent::FilePathResults {
			request_id: 1,
			kind: FilePathMatchKind::Directory,
			home_dir: Some("/Users/dev".into()),
			items: vec![
				dir_record("Projects", "/Users/dev/Projects"),
				file_record("notes.txt", "/Users/dev/notes.txt"),
			],
			now_secs: 103,
		});
		assert_eq!(view.results.len(), 2);
		assert_eq!(view.results[0].title, "Projects");
		assert_eq!(view.results[1].title, "notes.txt");
		assert!(
			view
				.footer_hints
				.iter()
				.any(|h| h.action == FooterAction::CompletePath && h.key == "⇥")
		);

		// Tab on a directory fills `~/Projects/` and immediately queries its contents.
		let (view, effects) = state.step(InputEvent::CompleteSelection { now_secs: 104 });
		assert_eq!(view.query, "~/Projects/");
		assert_eq!(
			effects,
			vec![Effect::MatchFilePath {
				request_id: 2,
				query: "~/Projects/".into(),
				limit: FILE_PATH_MATCH_LIMIT,
			}]
		);
		// Previous entries stay visible while the new directory loads so the panel does not flash.
		assert_eq!(view.results.len(), 2);

		let (view, _) = state.step(InputEvent::FilePathResults {
			request_id: 2,
			kind: FilePathMatchKind::Directory,
			home_dir: Some("/Users/dev".into()),
			items: vec![file_record("README.md", "/Users/dev/Projects/README.md")],
			now_secs: 105,
		});
		assert_eq!(view.results.len(), 1);
		assert_eq!(view.results[0].title, "README.md");

		// Tab on a file fills its path without a trailing slash.
		let (view, effects) = state.step(InputEvent::CompleteSelection { now_secs: 106 });
		assert_eq!(view.query, "~/Projects/README.md");
		assert_eq!(
			effects,
			vec![Effect::MatchFilePath {
				request_id: 3,
				query: "~/Projects/README.md".into(),
				limit: FILE_PATH_MATCH_LIMIT,
			}]
		);

		// Exact file result displays only that file and disables Tab completion.
		let (view, _) = state.step(InputEvent::FilePathResults {
			request_id: 3,
			kind: FilePathMatchKind::File,
			home_dir: Some("/Users/dev".into()),
			items: vec![file_record("README.md", "/Users/dev/Projects/README.md")],
			now_secs: 107,
		});
		assert_eq!(view.results.len(), 1);
		assert!(
			!view
				.footer_hints
				.iter()
				.any(|h| h.action == FooterAction::CompletePath)
		);
		let (after_tab, tab_effects) = state.step(InputEvent::CompleteSelection { now_secs: 108 });
		assert_eq!(after_tab.query, "~/Projects/README.md");
		assert!(tab_effects.is_empty());
	}

	#[test]
	fn file_mode_path_prefix_highlights_and_preserves_slash_style() {
		let mut state = LauncherState::default();
		let _ = state.step(InputEvent::PanelShown {
			now_secs: 100,
			current_input_source: None,
		});
		let _ = state.step(InputEvent::EnterMode {
			mode: ModeId::FileSearch,
			now_secs: 101,
		});

		let (_, effects) = state.step(InputEvent::QueryChanged {
			text: "/Users/dev/中文".into(),
			now_secs: 102,
		});
		assert_eq!(
			effects,
			vec![Effect::MatchFilePath {
				request_id: 2,
				query: "/Users/dev/中文".into(),
				limit: FILE_PATH_MATCH_LIMIT,
			}]
		);

		let (view, _) = state.step(InputEvent::FilePathResults {
			request_id: 2,
			kind: FilePathMatchKind::Prefix {
				prefix: "中文".into(),
			},
			home_dir: Some("/Users/dev".into()),
			items: vec![dir_record("中文目录", "/Users/dev/中文目录")],
			now_secs: 103,
		});
		assert_eq!(view.results.len(), 1);
		assert_eq!(
			view.results[0].highlights,
			vec![HighlightSpan { start: 0, end: 6 }]
		);

		// Slash-rooted queries keep absolute paths rather than rewriting to `~`.
		let (view, effects) = state.step(InputEvent::CompleteSelection { now_secs: 104 });
		assert_eq!(view.query, "/Users/dev/中文目录/");
		assert_eq!(
			effects,
			vec![Effect::MatchFilePath {
				request_id: 3,
				query: "/Users/dev/中文目录/".into(),
				limit: FILE_PATH_MATCH_LIMIT,
			}]
		);

		// Switching back to a normal search query uses SearchFiles again.
		let (_, effects) = state.step(InputEvent::QueryChanged {
			text: "readme".into(),
			now_secs: 105,
		});
		assert!(matches!(
			effects.as_slice(),
			[Effect::SearchFiles {
				request_id: 4,
				query,
				..
			}] if query == "readme"
		));
	}

	#[test]
	fn file_mode_windows_drive_and_tilde_paths_complete_with_matching_separators() {
		let mut state = LauncherState::default();
		let _ = state.step(InputEvent::PanelShown {
			now_secs: 100,
			current_input_source: None,
		});
		let _ = state.step(InputEvent::EnterMode {
			mode: ModeId::FileSearch,
			now_secs: 101,
		});

		// Forward-slash `~/...` against a Windows home directory preserves `/` on Tab completion.
		let (_, effects) = state.step(InputEvent::QueryChanged {
			text: "~/pro".into(),
			now_secs: 102,
		});
		assert_eq!(
			effects,
			vec![Effect::MatchFilePath {
				request_id: 2,
				query: "~/pro".into(),
				limit: FILE_PATH_MATCH_LIMIT,
			}]
		);
		let _ = state.step(InputEvent::FilePathResults {
			request_id: 2,
			kind: FilePathMatchKind::Prefix {
				prefix: "pro".into(),
			},
			home_dir: Some("C:\\Users\\dev".into()),
			items: vec![dir_record("Projects", "C:\\Users\\dev\\Projects")],
			now_secs: 103,
		});
		let (view, effects) = state.step(InputEvent::CompleteSelection { now_secs: 104 });
		assert_eq!(view.query, "~/Projects/");
		assert_eq!(
			effects,
			vec![Effect::MatchFilePath {
				request_id: 3,
				query: "~/Projects/".into(),
				limit: FILE_PATH_MATCH_LIMIT,
			}]
		);

		// Native Windows drive paths trigger MatchFilePath and complete with `\`.
		let (_, effects) = state.step(InputEvent::QueryChanged {
			text: "C:\\Users\\dev\\pro".into(),
			now_secs: 105,
		});
		assert_eq!(
			effects,
			vec![Effect::MatchFilePath {
				request_id: 4,
				query: "C:\\Users\\dev\\pro".into(),
				limit: FILE_PATH_MATCH_LIMIT,
			}]
		);
		let _ = state.step(InputEvent::FilePathResults {
			request_id: 4,
			kind: FilePathMatchKind::Prefix {
				prefix: "pro".into(),
			},
			home_dir: Some("C:\\Users\\dev".into()),
			items: vec![dir_record("Projects", "C:\\Users\\dev\\Projects")],
			now_secs: 106,
		});
		let (view, _) = state.step(InputEvent::CompleteSelection { now_secs: 107 });
		assert_eq!(view.query, "C:\\Users\\dev\\Projects\\");
	}

	#[test]
	fn window_focus_changes_order_empty_default_and_window_mode_identically() {
		let mut state = LauncherState::default();
		let _ = state.step(InputEvent::WindowsUpdated {
			items: vec![
				window_record("win:1", "Editor", 1, 100),
				window_record("win:2", "Browser", 2, 101),
				window_record("win:3", "Terminal", 3, 102),
			],
			now_secs: 100,
		});
		let _ = state.step(InputEvent::WindowFocusChanged { window_id: Some(1) });
		let _ = state.step(InputEvent::WindowFocusChanged { window_id: Some(2) });
		let _ = state.step(InputEvent::WindowFocusChanged { window_id: Some(3) });

		let (default_view, _) = state.step(InputEvent::PanelShown {
			now_secs: 101,
			current_input_source: None,
		});
		assert_eq!(
			default_view
				.results
				.iter()
				.map(|r| r.id.as_str())
				.collect::<Vec<_>>(),
			vec!["win:3", "win:2", "win:1"]
		);

		let (window_view, _) = state.step(InputEvent::QueryChanged {
			text: "w ".into(),
			now_secs: 102,
		});
		assert_eq!(window_view.mode, ModeId::Windows);
		assert_eq!(
			window_view
				.results
				.iter()
				.map(|r| r.id.as_str())
				.collect::<Vec<_>>(),
			vec!["win:3", "win:2", "win:1"]
		);

		// Clearing focus (e.g. clicking Finder Desktop) preserves the MRU sequence.
		let (desktop_view, _) = state.step(InputEvent::WindowFocusChanged { window_id: None });
		assert_eq!(
			desktop_view
				.results
				.iter()
				.map(|r| r.id.as_str())
				.collect::<Vec<_>>(),
			vec!["win:3", "win:2", "win:1"]
		);
	}

	#[test]
	fn quick_window_switcher_wraps_skips_history_and_supports_blind_toggle() {
		let mut state = LauncherState::default();
		let _ = state.step(InputEvent::WindowsUpdated {
			items: vec![
				window_record("win:1", "Editor", 1, 100),
				window_record("win:2", "Browser", 2, 101),
				window_record("win:3", "Terminal", 3, 102),
			],
			now_secs: 100,
		});
		let _ = state.step(InputEvent::WindowFocusChanged { window_id: Some(1) });
		let _ = state.step(InputEvent::WindowFocusChanged { window_id: Some(2) });
		let _ = state.step(InputEvent::WindowFocusChanged { window_id: Some(3) });

		// First Cmd+Tab enters Windows mode directly and selects index 1 (previous window).
		let (view, effects) = state.step(InputEvent::WindowSwitcherStep {
			delta: 1,
			now_secs: 101,
		});
		assert!(view.visible);
		assert_eq!(view.mode, ModeId::Windows);
		assert_eq!(view.selected_index, Some(1));
		assert!(effects.is_empty());

		// Stepping forward wraps around past the end back to index 0.
		let (view, _) = state.step(InputEvent::WindowSwitcherStep {
			delta: 1,
			now_secs: 101,
		});
		assert_eq!(view.selected_index, Some(2));
		let (view, _) = state.step(InputEvent::WindowSwitcherStep {
			delta: 1,
			now_secs: 101,
		});
		assert_eq!(view.selected_index, Some(0));

		// Stepping backward wraps around from index 0 to the last item.
		let (view, _) = state.step(InputEvent::WindowSwitcherStep {
			delta: -1,
			now_secs: 101,
		});
		assert_eq!(view.selected_index, Some(2));

		// Confirming focuses the selected window, skips history/frecency persistence,
		// and optimistically advances MRU for rapid back-to-back blind switching.
		let (view, effects) = state.step(InputEvent::Confirm { now_secs: 102 });
		assert!(!view.visible);
		assert_eq!(
			effects,
			vec![
				Effect::FocusWindow {
					window_id: 1,
					pid: 100,
				},
				Effect::HidePanel,
			]
		);
		assert!(state.history().queries().is_empty());
		assert!(state.frecency().get("win:1").is_none());

		// Immediate second blind Cmd+Tab toggles back to window 3 without waiting on OS focus events.
		let (view, _) = state.step(InputEvent::WindowSwitcherStep {
			delta: 1,
			now_secs: 103,
		});
		assert_eq!(
			view
				.results
				.iter()
				.map(|r| r.id.as_str())
				.collect::<Vec<_>>(),
			vec!["win:1", "win:3", "win:2"]
		);
		assert_eq!(view.selected_index, Some(1));
		let (_, effects) = state.step(InputEvent::Confirm { now_secs: 103 });
		assert_eq!(
			effects,
			vec![
				Effect::FocusWindow {
					window_id: 3,
					pid: 102,
				},
				Effect::HidePanel,
			]
		);

		// When focus is on Finder Desktop (`None`), first Cmd+Tab targets index 0 (most recent window).
		let _ = state.step(InputEvent::WindowFocusChanged { window_id: None });
		let (view, _) = state.step(InputEvent::WindowSwitcherStep {
			delta: 1,
			now_secs: 104,
		});
		assert_eq!(view.selected_index, Some(0));
		let _ = state.step(InputEvent::Cancel);

		// Normal summoning keeps wrap-around disabled (clamped at bounds).
		let (view, _) = state.step(InputEvent::PanelShown {
			now_secs: 105,
			current_input_source: None,
		});
		assert_eq!(view.selected_index, Some(0));
		let (view, _) = state.step(InputEvent::QueryChanged {
			text: "w ".into(),
			now_secs: 106,
		});
		assert_eq!(view.selected_index, Some(0));
		let (view, _) = state.step(InputEvent::Navigate { delta: -1 });
		assert_eq!(view.selected_index, Some(0));
		let (view, _) = state.step(InputEvent::Navigate { delta: 10 });
		assert_eq!(view.selected_index, Some(2));
		let (view, _) = state.step(InputEvent::Navigate { delta: 1 });
		assert_eq!(view.selected_index, Some(2));
	}

	#[test]
	fn quick_window_switcher_confirms_cleanly_when_no_windows_exist() {
		let mut state = LauncherState::default();
		let (view, _) = state.step(InputEvent::WindowSwitcherStep {
			delta: 1,
			now_secs: 100,
		});
		assert!(view.visible);
		assert_eq!(view.selected_index, None);

		let (view, effects) = state.step(InputEvent::Confirm { now_secs: 101 });
		assert!(!view.visible);
		assert_eq!(effects, vec![Effect::HidePanel]);
	}

	#[test]
	fn fast_window_sync_backfills_newly_opened_window_for_immediate_blind_roundtrip() {
		let mut state = LauncherState::default();
		let _ = state.step(InputEvent::WindowsUpdated {
			items: vec![
				window_record("win:1", "Editor", 1, 100),
				window_record("win:2", "Browser", 2, 101),
			],
			now_secs: 100,
		});
		let _ = state.step(InputEvent::WindowFocusChanged { window_id: Some(1) });
		let _ = state.step(InputEvent::WindowFocusChanged { window_id: Some(2) });

		// User opens a brand-new window 3 and immediately presses Cmd+Tab before any
		// async focus notification or full AX enumeration completes.
		let _ = state.step(InputEvent::WindowsSynced {
			live_window_ids: vec![1, 2, 3],
			candidate_windows: vec![
				window_record("win:3", "New Window", 3, 102),
				window_record("win:2", "Stale CG Title", 2, 101),
			],
			focus_update: crate::WindowFocusUpdate::Window(3),
			active_space_ids: Vec::new(),
			now_secs: 101,
		});

		// First blind Cmd+Tab switches from newly opened window 3 to previous window 2,
		// while preserving existing cached titles (win:2 stays "Browser", not "Stale CG Title").
		let (view, _) = state.step(InputEvent::WindowSwitcherStep {
			delta: 1,
			now_secs: 101,
		});
		assert_eq!(
			view
				.results
				.iter()
				.map(|r| (r.id.as_str(), r.title.as_str()))
				.collect::<Vec<_>>(),
			vec![
				("win:3", "New Window"),
				("win:2", "Browser"),
				("win:1", "Editor"),
			]
		);
		assert_eq!(view.selected_index, Some(1));

		let (_, effects) = state.step(InputEvent::Confirm { now_secs: 101 });
		assert_eq!(
			effects,
			vec![
				Effect::FocusWindow {
					window_id: 2,
					pid: 101,
				},
				Effect::HidePanel,
			]
		);

		// Immediate second blind Cmd+Tab toggles straight back to newly opened window 3.
		let (view, _) = state.step(InputEvent::WindowSwitcherStep {
			delta: 1,
			now_secs: 102,
		});
		assert_eq!(
			view
				.results
				.iter()
				.map(|r| r.id.as_str())
				.collect::<Vec<_>>(),
			vec!["win:2", "win:3", "win:1"]
		);
		assert_eq!(view.selected_index, Some(1));
		let (_, effects) = state.step(InputEvent::Confirm { now_secs: 102 });
		assert_eq!(
			effects,
			vec![
				Effect::FocusWindow {
					window_id: 3,
					pid: 102,
				},
				Effect::HidePanel,
			]
		);
	}

	#[test]
	fn hidden_panel_background_updates_defer_recompute_until_shown() {
		let mut state = LauncherState::default();
		assert!(!state.view_state().visible);

		// Background updates while hidden update index/MRU without materializing rows.
		let (view, _) = state.step(InputEvent::WindowsUpdated {
			items: vec![
				window_record("win:1", "Editor", 1, 100),
				window_record("win:2", "Browser", 2, 101),
			],
			now_secs: 100,
		});
		assert!(view.results.is_empty());

		assert!(state.record_window_focus(Some(1)));
		assert!(state.record_window_focus(Some(2)));
		assert!(state.view_state().results.is_empty());
		assert_eq!(state.focused_window_id(), Some(2));

		// Summoning materializes the updated MRU window ordering immediately.
		let (shown, _) = state.step(InputEvent::PanelShown {
			now_secs: 101,
			current_input_source: None,
		});
		assert_eq!(
			shown
				.results
				.iter()
				.map(|r| r.id.as_str())
				.collect::<Vec<_>>(),
			vec!["win:2", "win:1"]
		);
	}

	#[test]
	fn file_mode_action_menu_removes_item_from_history_and_preserves_selection() {
		let mut history = HistoryStore::new();
		history.record_file(RecentFile {
			title: "c.txt".into(),
			subtitle: Some("~/docs".into()),
			path: "/Users/dev/docs/c.txt".into(),
			is_dir: false,
			size_bytes: Some(30),
			modified_unix_secs: Some(300),
		});
		history.record_file(RecentFile {
			title: "b.txt".into(),
			subtitle: Some("~/docs".into()),
			path: "/Users/dev/docs/b.txt".into(),
			is_dir: false,
			size_bytes: Some(20),
			modified_unix_secs: Some(200),
		});
		history.record_file(RecentFile {
			title: "a.txt".into(),
			subtitle: Some("~/docs".into()),
			path: "/Users/dev/docs/a.txt".into(),
			is_dir: false,
			size_bytes: Some(10),
			modified_unix_secs: Some(100),
		});

		let mut state = LauncherState::with_persisted(Config::default(), FrecencyStore::new(), history);
		let _ = state.step(InputEvent::PanelShown {
			now_secs: 100,
			current_input_source: None,
		});
		let (view, _) = state.step(InputEvent::QueryChanged {
			text: "f ".into(),
			now_secs: 101,
		});
		assert_eq!(view.mode, ModeId::FileSearch);
		assert_eq!(
			view
				.results
				.iter()
				.map(|r| r.title.as_str())
				.collect::<Vec<_>>(),
			vec!["a.txt", "b.txt", "c.txt"]
		);

		// Select middle item (`b.txt`) and open Cmd+K menu.
		let _ = state.step(InputEvent::Navigate { delta: 1 });
		let (menu_view, _) = state.step(InputEvent::ToggleActionMenu);
		assert!(menu_view.action_menu.open);
		let remove_item = menu_view
			.action_menu
			.items
			.iter()
			.find(|item| item.id == ACTION_REMOVE_FROM_HISTORY)
			.expect("Remove from History should appear for files in history");
		assert_eq!(remove_item.title, "Remove from History");
		assert!(remove_item.destructive);
		assert_eq!(remove_item.shortcut, None);

		// Filter for "remove" and confirm.
		let (filtered, _) = state.step(InputEvent::ActionMenuQueryChanged {
			text: "remove".into(),
		});
		assert_eq!(filtered.action_menu.items.len(), 1);
		assert_eq!(filtered.action_menu.items[0].id, ACTION_REMOVE_FROM_HISTORY);

		let (after_remove, effects) = state.step(InputEvent::Confirm { now_secs: 102 });
		assert!(after_remove.visible);
		assert!(!after_remove.action_menu.open);
		assert_eq!(effects, vec![Effect::PersistHistory]);
		assert_eq!(
			after_remove
				.results
				.iter()
				.map(|r| r.title.as_str())
				.collect::<Vec<_>>(),
			vec!["a.txt", "c.txt"]
		);
		// Selection stays at index 1 (`c.txt`), which slid into the removed slot.
		assert_eq!(after_remove.selected_index, Some(1));
		assert_eq!(
			state.take_pending_history_events(),
			vec![HistoryEvent::RemoveFile("/Users/dev/docs/b.txt".into())]
		);

		// Removing the last item (`c.txt`) clamps selection to index 0 (`a.txt`).
		let (after_last, effects) = state.step(InputEvent::TriggerAction {
			action_id: ACTION_REMOVE_FROM_HISTORY.into(),
			now_secs: 103,
		});
		assert!(after_last.visible);
		assert_eq!(effects, vec![Effect::PersistHistory]);
		assert_eq!(
			after_last
				.results
				.iter()
				.map(|r| r.title.as_str())
				.collect::<Vec<_>>(),
			vec!["a.txt"]
		);
		assert_eq!(after_last.selected_index, Some(0));

		// Removing the final item collapses back to Compact tier with empty history.
		let (after_empty, effects) = state.step(InputEvent::TriggerAction {
			action_id: ACTION_REMOVE_FROM_HISTORY.into(),
			now_secs: 104,
		});
		assert!(after_empty.visible);
		assert_eq!(effects, vec![Effect::PersistHistory]);
		assert!(after_empty.results.is_empty());
		assert_eq!(after_empty.selected_index, None);
		assert_eq!(after_empty.detail_pane, None);
		assert_eq!(after_empty.window_tier, WindowTier::Compact);
		assert!(state.history().recent_files().is_empty());
	}

	#[test]
	fn file_mode_non_empty_query_shows_remove_from_history_only_for_recorded_files() {
		let mut history = HistoryStore::new();
		history.record_file(RecentFile {
			title: "note.md".into(),
			subtitle: Some("~/docs".into()),
			path: "/Users/dev/docs/note.md".into(),
			is_dir: false,
			size_bytes: Some(10),
			modified_unix_secs: Some(100),
		});

		let mut state = LauncherState::with_persisted(Config::default(), FrecencyStore::new(), history);
		let _ = state.step(InputEvent::PanelShown {
			now_secs: 100,
			current_input_source: None,
		});
		let (_, effects) = state.step(InputEvent::QueryChanged {
			text: "f note".into(),
			now_secs: 101,
		});
		let req_id = match effects[0] {
			Effect::SearchFiles { request_id, .. } => request_id,
			_ => panic!("expected SearchFiles"),
		};
		let (view, _) = state.step(InputEvent::FileSearchResults {
			request_id: req_id,
			items: vec![
				file_record("note.md", "/Users/dev/docs/note.md"),
				file_record("notebook.md", "/Users/dev/docs/notebook.md"),
			],
			now_secs: 102,
		});
		assert_eq!(
			view
				.results
				.iter()
				.map(|r| r.title.as_str())
				.collect::<Vec<_>>(),
			vec!["note.md", "notebook.md"]
		);

		// Recorded file (`note.md`) exposes Remove from History.
		let (menu_recorded, _) = state.step(InputEvent::ToggleActionMenu);
		assert!(
			menu_recorded
				.action_menu
				.items
				.iter()
				.any(|item| item.id == ACTION_REMOVE_FROM_HISTORY)
		);
		let _ = state.step(InputEvent::ToggleActionMenu);

		// Unrecorded file (`notebook.md`) does not expose Remove from History.
		let _ = state.step(InputEvent::Navigate { delta: 1 });
		let (menu_unrecorded, _) = state.step(InputEvent::ToggleActionMenu);
		assert!(
			!menu_unrecorded
				.action_menu
				.items
				.iter()
				.any(|item| item.id == ACTION_REMOVE_FROM_HISTORY)
		);
		let _ = state.step(InputEvent::ToggleActionMenu);

		// Removing `note.md` drops it from history while keeping search results visible,
		// and hides Remove from History on subsequent menu opens.
		let _ = state.step(InputEvent::Navigate { delta: -1 });
		let (after_remove, effects) = state.step(InputEvent::TriggerAction {
			action_id: ACTION_REMOVE_FROM_HISTORY.into(),
			now_secs: 103,
		});
		assert!(after_remove.visible);
		assert_eq!(effects, vec![Effect::PersistHistory]);
		assert!(state.history().recent_files().is_empty());
		assert_eq!(after_remove.results.len(), 2);

		let (menu_after, _) = state.step(InputEvent::ToggleActionMenu);
		assert!(
			!menu_after
				.action_menu
				.items
				.iter()
				.any(|item| item.id == ACTION_REMOVE_FROM_HISTORY)
		);
	}

	#[test]
	fn dictionary_mode_action_menu_removes_entry_from_history_and_suppresses_dismiss_readd() {
		let apple = DictEntry::plain("apple", "a fruit", Some("macOS"));
		let banana = DictEntry::plain("banana", "a yellow fruit", Some("macOS"));
		let mut history = HistoryStore::new();
		history.record_dict_entry(banana.clone());
		history.record_dict_entry(apple.clone());

		let mut state = LauncherState::with_persisted(Config::default(), FrecencyStore::new(), history);
		let _ = state.step(InputEvent::PanelShown {
			now_secs: 100,
			current_input_source: None,
		});
		let (view, _) = state.step(InputEvent::QueryChanged {
			text: "d ".into(),
			now_secs: 101,
		});
		assert_eq!(view.mode, ModeId::Dictionary);
		assert_eq!(
			view
				.results
				.iter()
				.map(|r| r.title.as_str())
				.collect::<Vec<_>>(),
			vec!["apple", "banana"]
		);

		// Empty-query dictionary history exposes destructive Remove from History.
		let (menu_view, _) = state.step(InputEvent::ToggleActionMenu);
		let remove_item = menu_view
			.action_menu
			.items
			.iter()
			.find(|item| item.id == ACTION_REMOVE_FROM_HISTORY)
			.expect("Remove from History should appear for dictionary history items");
		assert!(remove_item.destructive);

		let (after_remove, effects) = state.step(InputEvent::TriggerAction {
			action_id: ACTION_REMOVE_FROM_HISTORY.into(),
			now_secs: 102,
		});
		assert!(after_remove.visible);
		assert!(!after_remove.action_menu.open);
		assert_eq!(effects, vec![Effect::PersistHistory]);
		assert_eq!(
			after_remove
				.results
				.iter()
				.map(|r| r.title.as_str())
				.collect::<Vec<_>>(),
			vec!["banana"]
		);
		assert_eq!(
			after_remove.detail_pane,
			Some(DetailPane::Dictionary {
				entry: banana.clone()
			})
		);
		assert_eq!(
			state.take_pending_history_events(),
			vec![HistoryEvent::RemoveDictEntry("apple".into())]
		);

		// Non-empty query for recorded word (`banana`) allows removal and must not
		// silently re-add `banana` to history when dismissing the panel.
		let (_, effects) = state.step(InputEvent::QueryChanged {
			text: "banana".into(),
			now_secs: 103,
		});
		let req_id = match effects[0] {
			Effect::QueryDictionary { request_id, .. } => request_id,
			_ => panic!("expected QueryDictionary"),
		};
		let _ = state.step(InputEvent::DictionaryResults {
			request_id: req_id,
			entries: vec![banana.clone()],
			error: None,
		});
		let (menu_view, _) = state.step(InputEvent::ToggleActionMenu);
		assert!(
			menu_view
				.action_menu
				.items
				.iter()
				.any(|item| item.id == ACTION_REMOVE_FROM_HISTORY)
		);
		let (_, effects) = state.step(InputEvent::TriggerAction {
			action_id: ACTION_REMOVE_FROM_HISTORY.into(),
			now_secs: 104,
		});
		assert_eq!(effects, vec![Effect::PersistHistory]);
		assert!(state.history().recent_dict_entries().is_empty());

		let (_, dismiss_effects) = state.step(InputEvent::Cancel);
		assert_eq!(dismiss_effects, vec![Effect::HidePanel]);
		assert!(state.history().recent_dict_entries().is_empty());
	}

	#[test]
	fn action_menu_reset_ranking_clears_item_frecency_and_reranks_in_place() {
		let mut frecency = FrecencyStore::new();
		for ts in [100, 101, 102] {
			frecency.record_use_for_query("app:safebox", "saf", ts);
		}
		let mut state = LauncherState::with_frecency(Config::default(), frecency);
		let _ = state.step(InputEvent::AppsUpdated {
			items: vec![
				app_record("app:safari", "Safari", &[]),
				app_record("app:safebox", "My Safebox", &[]),
			],
			now_secs: 109,
		});
		let _ = state.step(InputEvent::PanelShown {
			now_secs: 110,
			current_input_source: None,
		});

		// Frecency boosts "My Safebox" above prefix match "Safari" for "saf".
		let (view, _) = state.step(InputEvent::QueryChanged {
			text: "saf".into(),
			now_secs: 111,
		});
		assert_eq!(
			view
				.results
				.iter()
				.map(|r| r.id.as_str())
				.collect::<Vec<_>>(),
			vec!["app:safebox", "app:safari"]
		);

		// Open Cmd+K, filter for "rank", and confirm Reset Ranking.
		let (menu_view, _) = state.step(InputEvent::ToggleActionMenu);
		let reset_item = menu_view
			.action_menu
			.items
			.iter()
			.find(|item| item.id == ACTION_RESET_RANKING)
			.expect("Reset Ranking should appear for indexed items");
		assert_eq!(reset_item.title, "Reset Ranking");
		assert!(!reset_item.destructive);
		assert_eq!(reset_item.shortcut, None);

		let (filtered, _) = state.step(InputEvent::ActionMenuQueryChanged {
			text: "rank".into(),
		});
		assert_eq!(filtered.action_menu.items.len(), 1);
		assert_eq!(filtered.action_menu.items[0].id, ACTION_RESET_RANKING);

		let (after_reset, effects) = state.step(InputEvent::Confirm { now_secs: 112 });
		assert!(after_reset.visible);
		assert!(!after_reset.action_menu.open);
		assert_eq!(effects, vec![Effect::PersistFrecency]);
		assert_eq!(
			after_reset
				.results
				.iter()
				.map(|r| r.id.as_str())
				.collect::<Vec<_>>(),
			vec!["app:safari", "app:safebox"]
		);
		assert_eq!(after_reset.selected_index, Some(0));
		assert_eq!(state.frecency().get("app:safebox"), None);
		assert_eq!(state.frecency().get_for_query("app:safebox", "saf"), None);
		assert_eq!(
			state.take_pending_frecency_events(),
			vec![FrecencyEvent::ResetItem {
				item_id: "app:safebox".into(),
			}]
		);
	}

	#[test]
	fn action_menu_reset_ranking_is_always_shown_for_indexed_items_and_noops_without_history() {
		let mut state = LauncherState::new(Config::default());
		let _ = state.step(InputEvent::AppsUpdated {
			items: vec![app_record("app:safari", "Safari", &[])],
			now_secs: 99,
		});
		let _ = state.step(InputEvent::PanelShown {
			now_secs: 100,
			current_input_source: None,
		});
		let (view, _) = state.step(InputEvent::QueryChanged {
			text: "saf".into(),
			now_secs: 101,
		});
		assert_eq!(view.results.len(), 1);

		// Even with zero frecency history, Reset Ranking is visible on indexed items.
		let (menu_view, _) = state.step(InputEvent::ToggleActionMenu);
		assert!(
			menu_view
				.action_menu
				.items
				.iter()
				.any(|item| item.id == ACTION_RESET_RANKING)
		);

		// Triggering it is an implicit no-op: closes the menu, keeps panel open, no persistence effect.
		let (after_noop, effects) = state.step(InputEvent::TriggerAction {
			action_id: ACTION_RESET_RANKING.into(),
			now_secs: 102,
		});
		assert!(after_noop.visible);
		assert!(!after_noop.action_menu.open);
		assert!(effects.is_empty());
		assert!(state.take_pending_frecency_events().is_empty());
		assert_eq!(after_noop.results.len(), 1);
		assert_eq!(after_noop.selected_index, Some(0));

		// Calculator and Dictionary rows do not expose Reset Ranking.
		let _ = state.step(InputEvent::QueryChanged {
			text: "1 + 2".into(),
			now_secs: 103,
		});
		let (calc_menu, _) = state.step(InputEvent::ToggleActionMenu);
		assert!(
			!calc_menu
				.action_menu
				.items
				.iter()
				.any(|item| item.id == ACTION_RESET_RANKING)
		);
		let _ = state.step(InputEvent::ToggleActionMenu);

		let (_, effects) = state.step(InputEvent::QueryChanged {
			text: "d apple".into(),
			now_secs: 104,
		});
		let req_id = match effects[0] {
			Effect::QueryDictionary { request_id, .. } => request_id,
			_ => panic!("expected QueryDictionary"),
		};
		let _ = state.step(InputEvent::DictionaryResults {
			request_id: req_id,
			entries: vec![DictEntry::plain("apple", "a fruit", Some("macOS"))],
			error: None,
		});
		let (dict_menu, _) = state.step(InputEvent::ToggleActionMenu);
		assert!(
			!dict_menu
				.action_menu
				.items
				.iter()
				.any(|item| item.id == ACTION_RESET_RANKING)
		);
	}

	#[test]
	fn action_menu_reset_ranking_removes_item_from_default_empty_query_recent_list() {
		let mut frecency = FrecencyStore::new();
		frecency.record_use("app:safari", 100);
		frecency.record_use("app:notes", 200);
		let mut state = LauncherState::with_frecency(Config::default(), frecency);
		let _ = state.step(InputEvent::AppsUpdated {
			items: vec![
				app_record("app:safari", "Safari", &[]),
				app_record("app:notes", "Notes", &[]),
			],
			now_secs: 209,
		});
		let (view, _) = state.step(InputEvent::PanelShown {
			now_secs: 210,
			current_input_source: None,
		});
		assert_eq!(
			view
				.results
				.iter()
				.map(|r| r.id.as_str())
				.collect::<Vec<_>>(),
			vec!["app:notes", "app:safari"]
		);

		let (after_first, effects) = state.step(InputEvent::TriggerAction {
			action_id: ACTION_RESET_RANKING.into(),
			now_secs: 211,
		});
		assert!(after_first.visible);
		assert_eq!(effects, vec![Effect::PersistFrecency]);
		assert_eq!(
			after_first
				.results
				.iter()
				.map(|r| r.id.as_str())
				.collect::<Vec<_>>(),
			vec!["app:safari"]
		);
		assert_eq!(after_first.selected_index, Some(0));

		let (after_second, effects) = state.step(InputEvent::TriggerAction {
			action_id: ACTION_RESET_RANKING.into(),
			now_secs: 212,
		});
		assert!(after_second.visible);
		assert_eq!(effects, vec![Effect::PersistFrecency]);
		assert!(after_second.results.is_empty());
		assert_eq!(after_second.selected_index, None);
		assert_eq!(after_second.window_tier, WindowTier::Compact);
	}

	fn spaced_window_record(
		window_id: u64,
		title: &str,
		app_name: &str,
		pid: u32,
		space: Option<crate::WindowSpace>,
	) -> IndexRecord {
		IndexRecord {
			id: format!("win:{window_id}"),
			kind: ItemKind::Window,
			title: title.into(),
			subtitle: Some(app_name.into()),
			aliases: vec![app_name.into()],
			icon_key: format!("pid:{pid}"),
			payload: ItemPayload::Window {
				window_id,
				app_name: app_name.into(),
				pid,
				space,
			},
		}
	}

	#[test]
	fn windows_group_by_space_with_section_headers_for_empty_typed_and_default_queries() {
		let mut state = LauncherState::default();
		let space1 = crate::WindowSpace {
			id: 1,
			label: "Desktop 1".into(),
			order: 0,
			is_current: true,
		};
		let space2 = crate::WindowSpace {
			id: 3,
			label: "Desktop 2".into(),
			order: 1,
			is_current: false,
		};
		let space3 = crate::WindowSpace {
			id: 4,
			label: "Safari".into(),
			order: 2,
			is_current: false,
		};

		let _ = state.step(InputEvent::AppsUpdated {
			items: vec![app_record("app:notes", "Notes", &[])],
			now_secs: 100,
		});
		// Seed one recent app for Default empty query.
		let _ = state.step(InputEvent::PanelShown {
			now_secs: 100,
			current_input_source: None,
		});
		let _ = state.step(InputEvent::QueryChanged {
			text: "Notes".into(),
			now_secs: 100,
		});
		let _ = state.step(InputEvent::Confirm { now_secs: 101 });

		let _ = state.step(InputEvent::WindowsUpdated {
			items: vec![
				spaced_window_record(10, "Zed", "Zed", 10, Some(space1.clone())),
				spaced_window_record(11, "Telegram", "Telegram", 11, None),
				spaced_window_record(20, "Brave Docs", "Brave", 20, Some(space2.clone())),
				spaced_window_record(21, "Brave Mail", "Brave", 20, Some(space2.clone())),
				spaced_window_record(30, "Safari Fullscreen", "Safari", 30, Some(space3.clone())),
			],
			now_secs: 102,
		});
		// Focus order: 21 (Desktop 2) -> 11 (sticky/current) -> 10 (Desktop 1).
		let _ = state.step(InputEvent::WindowFocusChanged {
			window_id: Some(21),
		});
		let _ = state.step(InputEvent::WindowFocusChanged {
			window_id: Some(11),
		});
		let _ = state.step(InputEvent::WindowFocusChanged {
			window_id: Some(10),
		});

		// Default mode empty query: current desktop (no header) -> Desktop 2 -> Safari -> Recent.
		let (default_view, _) = state.step(InputEvent::PanelShown {
			now_secs: 103,
			current_input_source: None,
		});
		assert_eq!(
			default_view
				.results
				.iter()
				.map(|r| (r.id.as_str(), r.section_header.as_deref()))
				.collect::<Vec<_>>(),
			vec![
				("win:10", None),
				("win:11", None),
				("win:21", Some("Desktop 2")),
				("win:20", None),
				("win:30", Some("Safari")),
				("app:notes", Some("Recent")),
			]
		);

		// Windows mode empty query omits Recent and keeps space headers.
		let (win_view, _) = state.step(InputEvent::QueryChanged {
			text: "w ".into(),
			now_secs: 104,
		});
		assert_eq!(
			win_view
				.results
				.iter()
				.map(|r| (r.id.as_str(), r.section_header.as_deref()))
				.collect::<Vec<_>>(),
			vec![
				("win:10", None),
				("win:11", None),
				("win:21", Some("Desktop 2")),
				("win:20", None),
				("win:30", Some("Safari")),
			]
		);

		// Typed query in Windows mode stays grouped and hides groups with no matches.
		let (typed_view, _) = state.step(InputEvent::QueryChanged {
			text: "brave".into(),
			now_secs: 105,
		});
		assert_eq!(
			typed_view
				.results
				.iter()
				.map(|r| (r.id.as_str(), r.section_header.as_deref()))
				.collect::<Vec<_>>(),
			vec![("win:20", Some("Desktop 2")), ("win:21", None)]
		);
	}

	#[test]
	fn quick_window_switcher_blind_step_stays_in_current_desktop_when_only_one_window() {
		let mut state = LauncherState::default();
		let space1 = crate::WindowSpace {
			id: 1,
			label: "Desktop 1".into(),
			order: 0,
			is_current: true,
		};
		let space2 = crate::WindowSpace {
			id: 3,
			label: "Desktop 2".into(),
			order: 1,
			is_current: false,
		};

		let _ = state.step(InputEvent::WindowsUpdated {
			items: vec![
				spaced_window_record(10, "Zed", "Zed", 10, Some(space1)),
				spaced_window_record(20, "Brave", "Brave", 20, Some(space2.clone())),
				spaced_window_record(21, "Terminal", "Ghostty", 21, Some(space2)),
			],
			now_secs: 100,
		});
		let _ = state.step(InputEvent::WindowFocusChanged {
			window_id: Some(10),
		});

		// Current desktop has only 1 window (win:10): blind Cmd+Tab selects back to index 0.
		let (view, _) = state.step(InputEvent::WindowSwitcherStep {
			delta: 1,
			now_secs: 101,
		});
		assert_eq!(
			view
				.results
				.iter()
				.map(|r| (r.id.as_str(), r.section_header.as_deref()))
				.collect::<Vec<_>>(),
			vec![
				("win:10", None),
				("win:20", Some("Desktop 2")),
				("win:21", None),
			]
		);
		assert_eq!(view.selected_index, Some(0));

		// Subsequent Tab steps while holding Cmd cycle across all desktop groups.
		let (view, _) = state.step(InputEvent::WindowSwitcherStep {
			delta: 1,
			now_secs: 101,
		});
		assert_eq!(view.selected_index, Some(1));
		let (view, _) = state.step(InputEvent::WindowSwitcherStep {
			delta: 1,
			now_secs: 101,
		});
		assert_eq!(view.selected_index, Some(2));
		let (view, _) = state.step(InputEvent::WindowSwitcherStep {
			delta: 1,
			now_secs: 101,
		});
		assert_eq!(view.selected_index, Some(0));
		let _ = state.step(InputEvent::Cancel);

		// Fast sync across a Space transition flips Desktop 2 to current (no header)
		// and Desktop 1 to an off-Space group ("Desktop 1") immediately.
		let _ = state.step(InputEvent::WindowsSynced {
			live_window_ids: vec![10, 20, 21],
			candidate_windows: Vec::new(),
			focus_update: crate::WindowFocusUpdate::Window(20),
			active_space_ids: vec![3],
			now_secs: 102,
		});
		let (view, _) = state.step(InputEvent::WindowSwitcherStep {
			delta: 1,
			now_secs: 102,
		});
		assert_eq!(
			view
				.results
				.iter()
				.map(|r| (r.id.as_str(), r.section_header.as_deref()))
				.collect::<Vec<_>>(),
			vec![
				("win:20", None),
				("win:21", None),
				("win:10", Some("Desktop 1")),
			]
		);
		// Desktop 2 has 2 windows, so blind Cmd+Tab selects index 1 (win:21) on Desktop 2.
		assert_eq!(view.selected_index, Some(1));
	}
}
