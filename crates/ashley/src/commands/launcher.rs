use std::io::{self, IsTerminal};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use ashley_calc::ExchangeRates;
use ashley_core::{
	Config, DetailPane, Effect, FilePathMatchKind, FrecencyStore, HistoryStore, IndexRecord,
	InputEvent, LauncherState, ResultRow, RowKind, ViewState,
};
use ashley_dict::DictEntry;
#[cfg(target_os = "macos")]
use ashley_dict::{DictionaryProvider, LookupRequest};
use ashley_platform::file_index::{FileIndexConfig, FileIndexService};
use ashley_platform::files::{FileSearchRequest, match_file_path, search_files};
use ashley_platform::storage::{self, FrecencyJournal, HistoryJournal};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, List, ListItem, Paragraph, Wrap};
use unicode_width::UnicodeWidthStr;

use crate::tui::highlight::{highlighted_spans, truncate_to_width};
use crate::tui::input::TextInput;
use crate::tui::terminal::TuiTerminal;
use crate::{config, effects, exchange_rates};

enum LauncherMsg {
	Terminal(Event),
	TerminalError(String),
	#[cfg(target_os = "macos")]
	AppsUpdated {
		generation: u64,
		items: Vec<IndexRecord>,
	},
	#[cfg(target_os = "macos")]
	AppsDirectoryChanged,
	#[cfg(target_os = "macos")]
	SystemSettingsUpdated(Vec<IndexRecord>),
	#[cfg(target_os = "macos")]
	WindowsUpdated(Vec<IndexRecord>),
	#[cfg(target_os = "macos")]
	DisksUpdated(Vec<IndexRecord>),
	#[cfg(target_os = "macos")]
	DictionaryResults {
		request_id: u64,
		entries: Vec<DictEntry>,
		error: Option<String>,
	},
	#[cfg(target_os = "macos")]
	ActionFeedback(String),
	FileSearchResults {
		request_id: u64,
		items: Vec<IndexRecord>,
	},
	FilePathResults {
		request_id: u64,
		kind: FilePathMatchKind,
		home_dir: Option<String>,
		items: Vec<IndexRecord>,
	},
	ExchangeRatesUpdated {
		rates: Option<ExchangeRates>,
		error: Option<String>,
	},
}

enum PendingEditor {
	Config(PathBuf),
	File(PathBuf),
}

struct PersistedStores {
	config_path: Option<PathBuf>,
	rates_path: Option<PathBuf>,
	frecency_journal: Option<FrecencyJournal>,
	history_journal: Option<HistoryJournal>,
}

impl PersistedStores {
	fn open(
		data_dir: Option<&Path>,
	) -> (
		Config,
		FrecencyStore,
		HistoryStore,
		Option<ExchangeRates>,
		Self,
	) {
		let Some(dir) = data_dir else {
			return (
				Config::default(),
				FrecencyStore::new(),
				HistoryStore::new(),
				None,
				Self {
					config_path: None,
					rates_path: None,
					frecency_journal: None,
					history_journal: None,
				},
			);
		};

		let config_path = dir.join("config.toml");
		let config = storage::load_config_from(&config_path).unwrap_or_default();

		let frecency_journal = storage::open_frecency_journal_in(dir).ok();
		let history_journal = storage::open_history_journal_in(dir).ok();

		let frecency = frecency_journal
			.as_ref()
			.map(|j| j.state().clone())
			.unwrap_or_default();
		let mut history = history_journal
			.as_ref()
			.map(|j| j.state().clone())
			.unwrap_or_default();
		storage::prune_missing_files(&mut history);

		let rates_path = dir.join("exchange_rates.json");
		let rates = exchange_rates::load_cached(&rates_path);

		(
			config,
			frecency,
			history,
			rates,
			Self {
				config_path: Some(config_path),
				rates_path: Some(rates_path),
				frecency_journal,
				history_journal,
			},
		)
	}

	fn persist_frecency(&mut self, state: &mut LauncherState) {
		let pending = state.take_pending_frecency_events();
		if pending.is_empty() {
			return;
		}
		if let Some(journal) = self.frecency_journal.as_mut() {
			if journal.append_batch(pending.clone()).is_ok() {
				state.replace_frecency(journal.state().clone());
			} else {
				state.restore_pending_frecency_events(pending);
			}
		}
	}

	fn persist_history(&mut self, state: &mut LauncherState) {
		let pending = state.take_pending_history_events();
		if pending.is_empty() {
			return;
		}
		if let Some(journal) = self.history_journal.as_mut() {
			if journal.append_batch(pending.clone()).is_ok() {
				let mut synced = journal.state().clone();
				storage::prune_missing_files(&mut synced);
				state.replace_history(synced);
			} else {
				state.restore_pending_history_events(pending);
			}
		}
	}
}

struct TuiLauncher {
	state: LauncherState,
	view: ViewState,
	stores: PersistedStores,
	file_index: Option<Arc<FileIndexService>>,
	query_input: TextInput,
	action_menu_input: TextInput,
	scroll: usize,
	last_list_height: usize,
	exit_requested: bool,
	should_exit: bool,
	#[cfg(target_os = "macos")]
	apps_refresh_generation: u64,
	pending_editor: Option<PendingEditor>,
	toast_message: Option<String>,
	tx: mpsc::Sender<LauncherMsg>,
}

impl TuiLauncher {
	fn open(data_dir: Option<&Path>, tx: mpsc::Sender<LauncherMsg>, now_secs: u64) -> Self {
		let (cfg, frecency, history, rates, stores) = PersistedStores::open(data_dir);
		let file_index = data_dir.map(|dir| {
			let idx_cfg = FileIndexConfig::from_raw(&cfg.search_paths, &cfg.excluded_paths);
			Arc::new(FileIndexService::new(dir.to_path_buf(), idx_cfg))
		});
		let mut state = LauncherState::with_persisted(cfg, frecency, history);
		state.set_preferred_languages(&ashley_platform::system_preferred_languages());
		if let Some(rates) = rates {
			state.set_exchange_rates(rates);
		}
		let (view, effects) = state.step(InputEvent::PanelShown {
			now_secs,
			current_input_source: None,
		});
		let mut launcher = Self {
			state,
			view,
			stores,
			file_index,
			query_input: TextInput::default(),
			action_menu_input: TextInput::default(),
			scroll: 0,
			last_list_height: 12,
			exit_requested: false,
			should_exit: false,
			#[cfg(target_os = "macos")]
			apps_refresh_generation: 0,
			pending_editor: None,
			toast_message: None,
			tx,
		};
		launcher.sync_inputs_from_view();
		launcher.execute_effects(effects, now_secs);
		launcher
	}

	fn spawn_platform_discovery(&mut self) {
		if let Some(svc) = self.file_index.as_ref() {
			svc.start();
		}

		#[cfg(target_os = "macos")]
		{
			self.spawn_apps_refresh();

			let tx_settings = self.tx.clone();
			thread::spawn(move || {
				let items = ashley_platform::macos::system_settings::discover_system_settings();
				let _ = tx_settings.send(LauncherMsg::SystemSettingsUpdated(items));
			});

			self.spawn_window_refresh();

			thread::spawn(|| {
				ashley_platform::macos::dictionary::MacSystemDictionary::warm_up();
			});
		}
	}

	#[cfg(target_os = "macos")]
	fn spawn_apps_refresh(&mut self) {
		self.apps_refresh_generation = self.apps_refresh_generation.wrapping_add(1);
		let generation = self.apps_refresh_generation;
		let tx_apps = self.tx.clone();
		thread::spawn(move || {
			let items = ashley_platform::macos::apps::discover_apps();
			let _ = tx_apps.send(LauncherMsg::AppsUpdated { generation, items });
		});
	}

	fn spawn_window_refresh(&self) {
		#[cfg(target_os = "macos")]
		{
			let tx = self.tx.clone();
			thread::spawn(move || {
				let items = ashley_platform::macos::windows::enumerate_windows(&[]);
				let _ = tx.send(LauncherMsg::WindowsUpdated(items));
			});
		}
	}

	#[cfg(target_os = "macos")]
	fn spawn_disk_refresh(&self) {
		let tx = self.tx.clone();
		thread::spawn(move || {
			let items = ashley_platform::macos::disks::enumerate_ejectable_disks();
			let _ = tx.send(LauncherMsg::DisksUpdated(items));
		});
	}

	fn reload_config_from_disk(&mut self, path: &Path) {
		match storage::load_config_from(path) {
			Ok(cfg) => {
				if let Some(svc) = self.file_index.as_ref() {
					svc.reconfigure(&cfg.search_paths, &cfg.excluded_paths);
				}
				self.state.replace_config(cfg);
				self.view = self.state.view_state();
				self.sync_inputs_from_view();
				self.ensure_selected_visible();
				self.toast_message = Some(format!("Reloaded {}", path.display()));
			}
			Err(err) => {
				self.toast_message = Some(format!("Config reload failed: {err}"));
			}
		}
	}

	fn sync_journals(&mut self) {
		if let Some(journal) = self.stores.frecency_journal.as_mut()
			&& journal.sync().ok() == Some(true)
		{
			self.state.replace_frecency(journal.state().clone());
		}
		if let Some(journal) = self.stores.history_journal.as_mut()
			&& journal.sync().ok() == Some(true)
		{
			let mut synced = journal.state().clone();
			storage::prune_missing_files(&mut synced);
			self.state.replace_history(synced);
		}
	}

	fn selected_file_path(&self) -> Option<PathBuf> {
		let idx = self.view.selected_index? as usize;
		let row = self.view.results.get(idx)?;
		if row.kind != RowKind::File {
			return None;
		}
		row.id.strip_prefix("file:").map(PathBuf::from)
	}

	fn dispatch(&mut self, event: InputEvent, now_secs: u64) {
		let (view, effects) = self.state.step(event);
		self.view = view;
		self.sync_inputs_from_view();
		self.ensure_selected_visible();
		self.execute_effects(effects, now_secs);
	}

	fn sync_inputs_from_view(&mut self) {
		if self.view.query != self.query_input.text() {
			self.query_input = TextInput::new(&self.view.query);
		}
		if self.view.action_menu.open {
			if self.view.action_menu.filter_query != self.action_menu_input.text() {
				self.action_menu_input = TextInput::new(&self.view.action_menu.filter_query);
			}
		} else if !self.action_menu_input.text().is_empty() {
			self.action_menu_input = TextInput::default();
		}
	}

	fn ensure_selected_visible(&mut self) {
		let Some(selected) = self.view.selected_index.map(|i| i as usize) else {
			self.scroll = 0;
			return;
		};
		let Some((row_line, has_header)) = visual_line_for_result(&self.view.results, selected) else {
			self.scroll = 0;
			return;
		};
		let top_line = if has_header {
			row_line.saturating_sub(1)
		} else {
			row_line
		};
		let height = self.last_list_height.max(1);
		if top_line < self.scroll {
			self.scroll = top_line;
		} else if row_line >= self.scroll + height {
			self.scroll = row_line + 1 - height;
		}
	}

	fn handle_key(&mut self, key: KeyEvent, now_secs: u64) {
		if key.kind == KeyEventKind::Release {
			return;
		}
		self.toast_message = None;

		let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
		let alt = key.modifiers.contains(KeyModifiers::ALT);

		// Ctrl+C always dismisses immediately.
		if ctrl && key.code == KeyCode::Char('c') {
			self.exit_requested = true;
			self.dispatch(InputEvent::PanelHidden, now_secs);
			self.should_exit = true;
			return;
		}

		if self.view.action_menu.open {
			self.handle_action_menu_key(key, ctrl, alt, now_secs);
			return;
		}

		match key.code {
			KeyCode::Esc => {
				self.exit_requested = true;
				self.dispatch(InputEvent::Cancel, now_secs);
			}
			KeyCode::Enter => self.dispatch(InputEvent::Confirm { now_secs }, now_secs),
			KeyCode::Tab => self.dispatch(InputEvent::CompleteSelection { now_secs }, now_secs),
			KeyCode::Char('k') if ctrl => self.dispatch(InputEvent::ToggleActionMenu, now_secs),
			KeyCode::Char('o') if ctrl => {
				if let Some(path) = self.selected_file_path() {
					self.pending_editor = Some(PendingEditor::File(path));
				}
			}
			KeyCode::Down => self.dispatch(InputEvent::Navigate { delta: 1 }, now_secs),
			KeyCode::Up => self.dispatch(InputEvent::Navigate { delta: -1 }, now_secs),
			KeyCode::Char('n') if ctrl => {
				self.dispatch(InputEvent::Navigate { delta: 1 }, now_secs);
			}
			KeyCode::Char('p') if ctrl => {
				self.dispatch(InputEvent::Navigate { delta: -1 }, now_secs);
			}
			KeyCode::PageDown => {
				let delta = self.last_list_height.max(1) as i32;
				self.dispatch(InputEvent::Navigate { delta }, now_secs);
			}
			KeyCode::PageUp => {
				let delta = -(self.last_list_height.max(1) as i32);
				self.dispatch(InputEvent::Navigate { delta }, now_secs);
			}
			KeyCode::Left => self.query_input.move_left(),
			KeyCode::Right => self.query_input.move_right(),
			KeyCode::Home => self.query_input.move_home(),
			KeyCode::End => self.query_input.move_end(),
			KeyCode::Char('a') if ctrl => self.query_input.move_home(),
			KeyCode::Char('e') if ctrl => self.query_input.move_end(),
			KeyCode::Backspace if alt => {
				if self.query_input.delete_word_backward() {
					let text = self.query_input.text().to_owned();
					self.dispatch(InputEvent::QueryChanged { text, now_secs }, now_secs);
				}
			}
			KeyCode::Backspace => {
				if self.query_input.text().is_empty() {
					self.dispatch(InputEvent::BackspaceOnEmpty, now_secs);
				} else if self.query_input.backspace() {
					let text = self.query_input.text().to_owned();
					self.dispatch(InputEvent::QueryChanged { text, now_secs }, now_secs);
				}
			}
			KeyCode::Delete => {
				if self.query_input.delete() {
					let text = self.query_input.text().to_owned();
					self.dispatch(InputEvent::QueryChanged { text, now_secs }, now_secs);
				}
			}
			KeyCode::Char('w') if ctrl => {
				if self.query_input.delete_word_backward() {
					let text = self.query_input.text().to_owned();
					self.dispatch(InputEvent::QueryChanged { text, now_secs }, now_secs);
				}
			}
			KeyCode::Char('u') if ctrl => {
				if self.query_input.clear_to_start() {
					let text = self.query_input.text().to_owned();
					self.dispatch(InputEvent::QueryChanged { text, now_secs }, now_secs);
				}
			}
			KeyCode::Char(ch) if !ctrl && !alt => {
				if self.query_input.insert_char(ch) {
					let text = self.query_input.text().to_owned();
					self.dispatch(InputEvent::QueryChanged { text, now_secs }, now_secs);
				}
			}
			_ => {}
		}
	}

	fn handle_action_menu_key(&mut self, key: KeyEvent, ctrl: bool, alt: bool, now_secs: u64) {
		match key.code {
			KeyCode::Esc => self.dispatch(InputEvent::Cancel, now_secs),
			KeyCode::Char('k') if ctrl => self.dispatch(InputEvent::ToggleActionMenu, now_secs),
			KeyCode::Enter => self.dispatch(InputEvent::Confirm { now_secs }, now_secs),
			KeyCode::Down => self.dispatch(InputEvent::Navigate { delta: 1 }, now_secs),
			KeyCode::Up => self.dispatch(InputEvent::Navigate { delta: -1 }, now_secs),
			KeyCode::Char('n') if ctrl => {
				self.dispatch(InputEvent::Navigate { delta: 1 }, now_secs);
			}
			KeyCode::Char('p') if ctrl => {
				self.dispatch(InputEvent::Navigate { delta: -1 }, now_secs);
			}
			KeyCode::Left => self.action_menu_input.move_left(),
			KeyCode::Right => self.action_menu_input.move_right(),
			KeyCode::Backspace => {
				if self.action_menu_input.backspace() {
					let text = self.action_menu_input.text().to_owned();
					self.dispatch(InputEvent::ActionMenuQueryChanged { text }, now_secs);
				}
			}
			KeyCode::Char('u') if ctrl => {
				if self.action_menu_input.clear_to_start() {
					let text = self.action_menu_input.text().to_owned();
					self.dispatch(InputEvent::ActionMenuQueryChanged { text }, now_secs);
				}
			}
			KeyCode::Char(ch) if !ctrl && !alt => {
				if self.action_menu_input.insert_char(ch) {
					let text = self.action_menu_input.text().to_owned();
					self.dispatch(InputEvent::ActionMenuQueryChanged { text }, now_secs);
				}
			}
			_ => {}
		}
	}

	fn handle_paste(&mut self, raw: &str, now_secs: u64) {
		self.toast_message = None;
		if self.view.action_menu.open {
			if self.action_menu_input.insert_str(raw) {
				let text = self.action_menu_input.text().to_owned();
				self.dispatch(InputEvent::ActionMenuQueryChanged { text }, now_secs);
			}
		} else if self.query_input.insert_str(raw) {
			let text = self.query_input.text().to_owned();
			self.dispatch(InputEvent::QueryChanged { text, now_secs }, now_secs);
		}
	}

	fn execute_effects(&mut self, effects_batch: Vec<Effect>, now_secs: u64) {
		for effect in effects_batch {
			match effect {
				Effect::PersistFrecency => self.stores.persist_frecency(&mut self.state),
				Effect::PersistHistory => self.stores.persist_history(&mut self.state),
				Effect::CopyText { text } => match effects::copy_to_clipboard(&text) {
					Ok(()) => self.toast_message = Some(format!("Copied: {text}")),
					Err(err) => self.toast_message = Some(format!("Copy failed ({err}): {text}")),
				},
				Effect::LaunchApp { .. }
				| Effect::FocusWindow { .. }
				| Effect::OpenFile { .. }
				| Effect::OpenUrl { .. }
				| Effect::RevealFile { .. } => {
					self.execute_os_action(effect);
				}
				Effect::EjectDisk { .. } | Effect::EjectAllDisks => {
					self.spawn_disk_eject(effect);
				}
				Effect::SearchFiles {
					request_id,
					query,
					paths,
					excluded_paths,
					limit,
				} => {
					let tx = self.tx.clone();
					let file_index = self.file_index.clone();
					let fuzzy = self.state.config().fuzzy_pinyin.into();
					thread::spawn(move || {
						let req = FileSearchRequest {
							query,
							paths,
							excluded_paths,
							limit: limit as usize,
						};
						let items = match file_index {
							Some(svc) => svc.search(&req, fuzzy),
							None => search_files(&req),
						};
						let _ = tx.send(LauncherMsg::FileSearchResults { request_id, items });
					});
				}
				Effect::MatchFilePath {
					request_id,
					query,
					limit,
				} => {
					let tx = self.tx.clone();
					thread::spawn(move || {
						let matched = match_file_path(&query, limit as usize);
						let _ = tx.send(LauncherMsg::FilePathResults {
							request_id,
							kind: matched.kind,
							home_dir: matched.home_dir,
							items: matched.items,
						});
					});
				}
				Effect::FetchExchangeRates => {
					let tx = self.tx.clone();
					let rates_path = self.stores.rates_path.clone();
					thread::spawn(move || match exchange_rates::fetch_latest(now_secs) {
						Ok(rates) => {
							if let Some(path) = rates_path.as_deref() {
								let _ = exchange_rates::save_cached(path, &rates);
							}
							let _ = tx.send(LauncherMsg::ExchangeRatesUpdated {
								rates: Some(rates),
								error: None,
							});
						}
						Err(err) => {
							let _ = tx.send(LauncherMsg::ExchangeRatesUpdated {
								rates: None,
								error: Some(err),
							});
						}
					});
				}
				Effect::QueryDictionary {
					request_id,
					query,
					limit,
				} => {
					#[cfg(target_os = "macos")]
					{
						let tx = self.tx.clone();
						thread::spawn(move || {
							let req = LookupRequest {
								query,
								limit: limit as usize,
							};
							let (entries, error) =
								match ashley_platform::macos::dictionary::MacSystemDictionary.lookup(&req) {
									Ok(entries) => (entries, None),
									Err(err) => (Vec::new(), Some(err.to_string())),
								};
							let _ = tx.send(LauncherMsg::DictionaryResults {
								request_id,
								entries,
								error,
							});
						});
					}
					#[cfg(not(target_os = "macos"))]
					{
						let _ = (query, limit);
						self.dispatch(
							InputEvent::DictionaryResults {
								request_id,
								entries: Vec::new(),
								error: Some(
									"Offline dictionary is not yet configured for this platform.".to_owned(),
								),
							},
							now_secs,
						);
					}
				}
				Effect::RefreshDisks => {
					#[cfg(target_os = "macos")]
					self.spawn_disk_refresh();
					#[cfg(not(target_os = "macos"))]
					self.dispatch(
						InputEvent::DisksUpdated {
							items: Vec::new(),
							now_secs,
						},
						now_secs,
					);
				}
				Effect::RefreshIndex => {
					if let Some(svc) = self.file_index.as_ref() {
						svc.refresh();
					}
					self.spawn_platform_discovery();
					self.toast_message = Some("Refreshing index…".to_owned());
				}
				Effect::OpenSettingsWindow { .. } => {
					if let Some(path) = self.stores.config_path.clone() {
						if let Err(err) = ensure_config_file_exists(&path, self.state.config()) {
							self.toast_message = Some(err);
						} else {
							self.pending_editor = Some(PendingEditor::Config(path));
						}
					} else {
						self.toast_message = Some("Could not determine Ashley config directory".to_owned());
					}
					self.dispatch(InputEvent::CloseSettings, now_secs);
				}
				Effect::HidePanel => {
					if self.exit_requested {
						self.should_exit = true;
					} else {
						// Keep the TUI open after executing an action so the user can
						// issue follow-up queries without re-invoking `ashley`.
						self.sync_journals();
						self.spawn_window_refresh();
						self.dispatch(
							InputEvent::PanelShown {
								now_secs,
								current_input_source: None,
							},
							now_secs,
						);
					}
				}
				Effect::CloseSettingsWindow
				| Effect::PersistConfig { .. }
				| Effect::SelectInputSource { .. }
				| Effect::RestoreInputSource { .. } => {}
			}
		}
	}

	fn execute_os_action(&mut self, effect: Effect) {
		#[cfg(target_os = "macos")]
		{
			let success_label = match &effect {
				Effect::LaunchApp { path, .. } => format!("Launched {path}"),
				Effect::FocusWindow { .. } => "Switched window".to_owned(),
				Effect::OpenFile { path } => format!("Opened {path}"),
				Effect::OpenUrl { url } => format!("Opened {url}"),
				Effect::RevealFile { path } => format!("Revealed {path}"),
				_ => String::new(),
			};
			match ashley_platform::macos::effects::execute_effect(&effect) {
				Ok(()) => {
					if !success_label.is_empty() {
						self.toast_message = Some(success_label);
					}
				}
				Err(err) => self.toast_message = Some(err.to_string()),
			}
		}
		#[cfg(not(target_os = "macos"))]
		{
			match effect {
				Effect::OpenFile { path } | Effect::LaunchApp { path, .. } => {
					match effects::open_target(&path) {
						Ok(()) => self.toast_message = Some(format!("Opened {path}")),
						Err(err) => self.toast_message = Some(err),
					}
				}
				Effect::OpenUrl { url } => match effects::open_target(&url) {
					Ok(()) => self.toast_message = Some(format!("Opened {url}")),
					Err(err) => self.toast_message = Some(err),
				},
				Effect::RevealFile { path } => match effects::reveal_file(&path) {
					Ok(()) => self.toast_message = Some(format!("Revealed {path}")),
					Err(err) => self.toast_message = Some(err),
				},
				Effect::FocusWindow { .. } => {
					self.toast_message =
						Some("Window switching is not supported on this platform".to_owned());
				}
				_ => {}
			}
		}
	}

	fn spawn_disk_eject(&mut self, effect: Effect) {
		#[cfg(target_os = "macos")]
		{
			let label = match &effect {
				Effect::EjectDisk { mount_point, .. } => format!("Ejected {mount_point}"),
				Effect::EjectAllDisks => "Ejected all disks".to_owned(),
				_ => return,
			};
			self.toast_message = Some("Ejecting…".to_owned());
			let tx = self.tx.clone();
			thread::spawn(move || {
				let msg = match ashley_platform::macos::effects::execute_effect(&effect) {
					Ok(()) => label,
					Err(err) => err.to_string(),
				};
				let _ = tx.send(LauncherMsg::ActionFeedback(msg));
				let disks = ashley_platform::macos::disks::enumerate_ejectable_disks();
				let _ = tx.send(LauncherMsg::DisksUpdated(disks));
			});
		}
		#[cfg(not(target_os = "macos"))]
		{
			let _ = effect;
			self.toast_message = Some("Disk ejection is not supported on this platform".to_owned());
		}
	}

	fn render(&mut self, frame: &mut Frame<'_>) {
		let area = frame.area();
		let chunks = Layout::default()
			.direction(Direction::Vertical)
			.constraints([
				Constraint::Length(3),
				Constraint::Min(3),
				Constraint::Length(1),
			])
			.split(area);

		self.render_search_bar(frame, chunks[0]);
		self.render_body(frame, chunks[1]);
		self.render_footer(frame, chunks[2]);

		if self.view.action_menu.open {
			self.render_action_menu(frame, area);
		}
	}

	fn render_search_bar(&self, frame: &mut Frame<'_>, area: Rect) {
		let block = Block::bordered()
			.border_type(BorderType::Rounded)
			.border_style(Style::default().fg(Color::Cyan))
			.title(Span::styled(
				" Ashley ",
				Style::default()
					.fg(Color::Cyan)
					.add_modifier(Modifier::BOLD),
			));
		let inner = block.inner(area);
		frame.render_widget(block, area);

		let mut spans = Vec::new();
		let mut prefix_width = 1usize;
		spans.push(Span::raw(" "));

		if let Some(pill) = &self.view.mode_pill {
			let pill_text = format!(" {pill} ");
			prefix_width += pill_text.width() + 1;
			spans.push(Span::styled(
				pill_text,
				Style::default()
					.bg(Color::Cyan)
					.fg(Color::Black)
					.add_modifier(Modifier::BOLD),
			));
			spans.push(Span::raw(" "));
		}

		let query_budget = usize::from(inner.width).saturating_sub(prefix_width);
		let cursor_col = if self.query_input.text().is_empty() {
			let (placeholder, _) = truncate_to_width(&self.view.placeholder, query_budget);
			spans.push(Span::styled(
				placeholder.to_owned(),
				Style::default().fg(Color::DarkGray),
			));
			0
		} else {
			let (visible, col) = self.query_input.visible_slice(query_budget);
			spans.push(Span::raw(visible.to_owned()));
			col
		};

		frame.render_widget(Paragraph::new(Line::from(spans)), inner);

		if !self.view.action_menu.open && inner.width > 0 {
			let cursor_x = inner.x.saturating_add(
				(prefix_width + cursor_col).min(usize::from(inner.width.saturating_sub(1))) as u16,
			);
			frame.set_cursor_position(Position::new(cursor_x, inner.y));
		}
	}

	fn render_body(&mut self, frame: &mut Frame<'_>, area: Rect) {
		let show_split = self.view.detail_pane.is_some() && area.width >= 64;
		if show_split {
			let panes = Layout::default()
				.direction(Direction::Horizontal)
				.constraints([Constraint::Percentage(45), Constraint::Percentage(55)])
				.split(area);
			self.render_results(frame, panes[0]);
			if let Some(detail) = &self.view.detail_pane {
				render_detail_pane(frame, panes[1], detail);
			}
		} else {
			self.render_results(frame, area);
		}
	}

	fn render_results(&mut self, frame: &mut Frame<'_>, area: Rect) {
		let block = Block::bordered()
			.border_type(BorderType::Rounded)
			.border_style(Style::default().fg(Color::DarkGray));
		let inner = block.inner(area);
		frame.render_widget(block, area);

		let list_height = usize::from(inner.height).max(1);
		self.last_list_height = list_height;
		self.ensure_selected_visible();

		if self.view.results.is_empty() {
			let empty_text = if self.view.query.trim().is_empty() && self.view.mode_pill.is_none() {
				"Search apps, settings, or expressions — or type 'w ', 'f ', 'd ', 'e ' for modes."
			} else {
				"No matching results."
			};
			frame.render_widget(
				Paragraph::new(Line::from(Span::styled(
					format!(" {empty_text}"),
					Style::default().fg(Color::DarkGray),
				)))
				.wrap(Wrap { trim: false }),
				inner,
			);
			return;
		}

		let selected_idx = self.view.selected_index.map(|i| i as usize);
		let row_width = usize::from(inner.width);

		let mut visual_items: Vec<ListItem<'static>> = Vec::with_capacity(self.view.results.len());
		for (idx, row) in self.view.results.iter().enumerate() {
			if let Some(header) = row.section_header.as_deref().filter(|s| !s.is_empty()) {
				visual_items.push(render_section_header(header, row_width));
			}
			visual_items.push(render_result_row(row, selected_idx == Some(idx), row_width));
		}

		let items: Vec<ListItem<'static>> = visual_items
			.into_iter()
			.skip(self.scroll)
			.take(list_height)
			.collect();

		frame.render_widget(List::new(items), inner);
	}

	fn render_footer(&self, frame: &mut Frame<'_>, area: Rect) {
		let mut spans = Vec::new();
		spans.push(Span::raw(" "));

		if let Some(status) = &self.view.status_message {
			spans.push(Span::styled(
				status.clone(),
				Style::default().fg(Color::Yellow),
			));
		} else if let Some(toast) = &self.toast_message {
			spans.push(Span::styled(
				toast.clone(),
				Style::default()
					.fg(Color::Green)
					.add_modifier(Modifier::BOLD),
			));
		} else if !self.view.footer_hints.is_empty() {
			for (idx, hint) in self.view.footer_hints.iter().enumerate() {
				if idx > 0 {
					spans.push(Span::styled("  ·  ", Style::default().fg(Color::DarkGray)));
				}
				let key_label = format_terminal_shortcut(&hint.key);
				spans.push(Span::styled(
					format!("[{key_label}]"),
					Style::default()
						.fg(Color::Cyan)
						.add_modifier(Modifier::BOLD),
				));
				spans.push(Span::styled(
					format!(" {}", hint.label),
					Style::default().fg(Color::Gray),
				));
			}
			if self.selected_file_path().is_some() {
				spans.push(Span::styled("  ·  ", Style::default().fg(Color::DarkGray)));
				spans.push(Span::styled(
					"[Ctrl+O]",
					Style::default()
						.fg(Color::Cyan)
						.add_modifier(Modifier::BOLD),
				));
				spans.push(Span::styled(" Edit", Style::default().fg(Color::Gray)));
			}
			spans.push(Span::styled(
				"  ·  [Esc] quit",
				Style::default().fg(Color::DarkGray),
			));
		} else {
			spans.push(Span::styled(
				"w windows  ·  f files  ·  d dict  ·  e eject  ·  Ctrl+K actions  ·  Esc quit",
				Style::default().fg(Color::DarkGray),
			));
		}

		frame.render_widget(Paragraph::new(Line::from(spans)), area);
	}

	fn render_action_menu(&self, frame: &mut Frame<'_>, area: Rect) {
		let popup_width = area.width.clamp(24, 48).min(area.width);
		let item_rows = self.view.action_menu.items.len().clamp(1, 10) as u16;
		let popup_height = (item_rows + 4).min(area.height);

		let x = area
			.x
			.saturating_add(area.width.saturating_sub(popup_width + 1));
		let y = area
			.y
			.saturating_add(area.height.saturating_sub(popup_height + 1));
		let popup = Rect::new(x, y, popup_width, popup_height);

		frame.render_widget(Clear, popup);
		let block = Block::bordered()
			.border_type(BorderType::Rounded)
			.border_style(Style::default().fg(Color::Yellow))
			.title(Span::styled(
				" Actions ",
				Style::default()
					.fg(Color::Yellow)
					.add_modifier(Modifier::BOLD),
			));
		let inner = block.inner(popup);
		frame.render_widget(block, popup);

		let parts = Layout::default()
			.direction(Direction::Vertical)
			.constraints([
				Constraint::Length(1),
				Constraint::Length(1),
				Constraint::Min(1),
			])
			.split(inner);

		let prompt = "> ";
		let filter_budget = usize::from(parts[0].width).saturating_sub(prompt.width());
		let (visible_filter, col) = self.action_menu_input.visible_slice(filter_budget);
		let filter_line = if self.action_menu_input.text().is_empty() {
			Line::from(vec![
				Span::styled(prompt, Style::default().fg(Color::Yellow)),
				Span::styled("Filter actions…", Style::default().fg(Color::DarkGray)),
			])
		} else {
			Line::from(vec![
				Span::styled(prompt, Style::default().fg(Color::Yellow)),
				Span::raw(visible_filter.to_owned()),
			])
		};
		frame.render_widget(Paragraph::new(filter_line), parts[0]);

		if parts[0].width > 0 {
			let cursor_x = parts[0].x.saturating_add(
				(prompt.width() + col).min(usize::from(parts[0].width.saturating_sub(1))) as u16,
			);
			frame.set_cursor_position(Position::new(cursor_x, parts[0].y));
		}

		frame.render_widget(
			Paragraph::new(Span::styled(
				"─".repeat(usize::from(parts[1].width)),
				Style::default().fg(Color::DarkGray),
			)),
			parts[1],
		);

		let selected = self.view.action_menu.selected_index.map(|i| i as usize);
		let items: Vec<ListItem<'static>> = if self.view.action_menu.items.is_empty() {
			vec![ListItem::new(Line::from(Span::styled(
				" No matching actions",
				Style::default().fg(Color::DarkGray),
			)))]
		} else {
			self
				.view
				.action_menu
				.items
				.iter()
				.enumerate()
				.map(|(idx, action)| {
					let is_active = selected == Some(idx);
					let row_bg = if is_active {
						Style::default().bg(Color::DarkGray)
					} else {
						Style::default()
					};
					let title_style = if action.destructive {
						row_bg.fg(Color::Red).add_modifier(Modifier::BOLD)
					} else if is_active {
						row_bg.fg(Color::White).add_modifier(Modifier::BOLD)
					} else {
						Style::default()
					};

					let shortcut = action
						.shortcut
						.as_deref()
						.map(format_terminal_shortcut)
						.unwrap_or_default();
					let shortcut_width = if shortcut.is_empty() {
						0
					} else {
						shortcut.width() + 2
					};
					let title_budget = usize::from(parts[2].width).saturating_sub(2 + shortcut_width);
					let (title_text, truncated) = truncate_to_width(&action.title, title_budget);
					let title_display = if truncated {
						format!("{title_text}…")
					} else {
						title_text.to_owned()
					};
					let pad =
						usize::from(parts[2].width).saturating_sub(2 + title_display.width() + shortcut_width);

					let mut spans = vec![
						Span::styled(
							if is_active { "▌ " } else { "  " },
							row_bg.fg(Color::Yellow).add_modifier(Modifier::BOLD),
						),
						Span::styled(title_display, title_style),
					];
					if !shortcut.is_empty() {
						spans.push(Span::styled(" ".repeat(pad + 1), row_bg));
						spans.push(Span::styled(shortcut, row_bg.fg(Color::DarkGray)));
						spans.push(Span::styled(" ", row_bg));
					}
					ListItem::new(Line::from(spans)).style(row_bg)
				})
				.collect()
		};

		frame.render_widget(List::new(items), parts[2]);
	}
}

fn visual_line_for_result(rows: &[ResultRow], target_idx: usize) -> Option<(usize, bool)> {
	if target_idx >= rows.len() {
		return None;
	}
	let mut line = 0usize;
	for (idx, row) in rows.iter().enumerate() {
		let has_header = row.section_header.as_deref().is_some_and(|s| !s.is_empty());
		if has_header {
			line += 1;
		}
		if idx == target_idx {
			return Some((line, has_header));
		}
		line += 1;
	}
	None
}

fn render_section_header(title: &str, row_width: usize) -> ListItem<'static> {
	let budget = row_width.saturating_sub(3);
	let (display, truncated) = truncate_to_width(title, budget);
	let label = if truncated {
		format!("  {display}…")
	} else {
		format!("  {display}")
	};
	ListItem::new(Line::from(Span::styled(
		label,
		Style::default()
			.fg(Color::DarkGray)
			.add_modifier(Modifier::BOLD),
	)))
}

fn render_result_row(row: &ResultRow, is_active: bool, row_width: usize) -> ListItem<'static> {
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
	let muted_style = if is_active {
		row_bg.fg(Color::Gray)
	} else {
		Style::default().fg(Color::DarkGray)
	};

	let badge_text = row
		.badge
		.as_deref()
		.unwrap_or_else(|| default_kind_badge(row.kind));
	let badge = format!(" [{badge_text}]");
	let badge_width = badge.width();

	let indicator = if is_active { "▌ " } else { "  " };
	let content_budget = row_width.saturating_sub(2 + badge_width + 1);

	let highlight_ranges: Vec<Range<usize>> = row
		.highlights
		.iter()
		.map(|h| h.start as usize..h.end as usize)
		.collect();

	let title_spans = highlighted_spans(
		&row.title,
		&highlight_ranges,
		content_budget,
		base_style,
		match_style,
	);
	let title_used: usize = title_spans.iter().map(|s| s.content.width()).sum();

	let mut spans = Vec::new();
	spans.push(Span::styled(
		indicator.to_owned(),
		row_bg.fg(Color::Cyan).add_modifier(Modifier::BOLD),
	));
	spans.extend(title_spans);

	let mut used_width = 2 + title_used;
	let remaining = content_budget.saturating_sub(title_used);

	let secondary = row.matched_alias.as_deref().or(row.subtitle.as_deref());
	if let Some(sec) = secondary
		&& remaining > 4
	{
		let sec_budget = remaining.saturating_sub(2);
		spans.push(Span::styled("  ", row_bg));
		if row.matched_alias.is_some() && !row.alias_highlights.is_empty() {
			let alias_ranges: Vec<Range<usize>> = row
				.alias_highlights
				.iter()
				.map(|h| h.start as usize..h.end as usize)
				.collect();
			let alias_spans = highlighted_spans(sec, &alias_ranges, sec_budget, muted_style, match_style);
			used_width += 2 + alias_spans.iter().map(|s| s.content.width()).sum::<usize>();
			spans.extend(alias_spans);
		} else {
			let (sec_text, truncated) = truncate_to_width(sec, sec_budget);
			let sec_display = if truncated {
				format!("{sec_text}…")
			} else {
				sec_text.to_owned()
			};
			used_width += 2 + sec_display.width();
			spans.push(Span::styled(sec_display, muted_style));
		}
	}

	let pad = row_width.saturating_sub(used_width + badge_width + 1);
	if pad > 0 {
		spans.push(Span::styled(" ".repeat(pad), row_bg));
	}
	spans.push(Span::styled(badge, muted_style));
	spans.push(Span::styled(" ", row_bg));

	ListItem::new(Line::from(spans)).style(row_bg)
}

fn render_detail_pane(frame: &mut Frame<'_>, area: Rect, detail: &DetailPane) {
	let block = Block::bordered()
		.border_type(BorderType::Rounded)
		.border_style(Style::default().fg(Color::DarkGray))
		.title(Span::styled(
			" Details ",
			Style::default().fg(Color::DarkGray),
		));
	let inner = block.inner(area);
	frame.render_widget(block, area);

	let lines = match detail {
		DetailPane::FilePreview {
			name,
			path,
			is_dir,
			size_bytes,
			..
		} => {
			let mut out = vec![
				Line::from(Span::styled(
					name.clone(),
					Style::default()
						.fg(Color::White)
						.add_modifier(Modifier::BOLD),
				)),
				Line::raw(""),
				Line::from(vec![
					Span::styled("Kind: ", Style::default().fg(Color::DarkGray)),
					Span::raw(if *is_dir { "Directory" } else { "File" }),
				]),
			];
			if let Some(size) = size_bytes {
				out.push(Line::from(vec![
					Span::styled("Size: ", Style::default().fg(Color::DarkGray)),
					Span::raw(format_bytes(*size)),
				]));
			}
			out.push(Line::raw(""));
			out.push(Line::from(Span::styled(
				"Path:",
				Style::default().fg(Color::DarkGray),
			)));
			out.push(Line::from(Span::raw(path.clone())));
			out
		}
		DetailPane::Dictionary { entry } => render_dict_entry(entry),
		DetailPane::Message { title, body } => vec![
			Line::from(Span::styled(
				title.clone(),
				Style::default()
					.fg(Color::Yellow)
					.add_modifier(Modifier::BOLD),
			)),
			Line::raw(""),
			Line::from(Span::raw(body.clone())),
		],
	};

	frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

fn render_dict_entry(entry: &DictEntry) -> Vec<Line<'static>> {
	let mut lines = vec![Line::from(Span::styled(
		entry.headword.clone(),
		Style::default()
			.fg(Color::White)
			.add_modifier(Modifier::BOLD),
	))];
	if !entry.phonetics.is_empty() {
		let phonetics: Vec<String> = entry.phonetics.iter().map(|p| p.text.clone()).collect();
		lines.push(Line::from(Span::styled(
			phonetics.join("  "),
			Style::default().fg(Color::Cyan),
		)));
	}
	for group in &entry.groups {
		lines.push(Line::raw(""));
		if !group.part_of_speech.trim().is_empty() {
			lines.push(Line::from(Span::styled(
				group.part_of_speech.clone(),
				Style::default()
					.fg(Color::Yellow)
					.add_modifier(Modifier::BOLD),
			)));
		}
		for (idx, sense) in group.senses.iter().enumerate() {
			lines.push(Line::from(format!("{}. {}", idx + 1, sense.definition)));
			for example in &sense.examples {
				lines.push(Line::from(Span::styled(
					format!("   “{}”", example.text),
					Style::default().fg(Color::DarkGray),
				)));
			}
		}
	}
	if entry.groups.is_empty()
		&& let Some(raw) = &entry.raw_text
	{
		lines.push(Line::raw(""));
		lines.push(Line::from(raw.clone()));
	}
	lines
}

fn default_kind_badge(kind: RowKind) -> &'static str {
	match kind {
		RowKind::App => "App",
		RowKind::Window => "Window",
		RowKind::File => "File",
		RowKind::Command => "Cmd",
		RowKind::SystemSetting => "Setting",
		RowKind::Disk => "Disk",
		RowKind::DictionaryEntry => "Dict",
		RowKind::Calculator => "Calc",
	}
}

fn format_terminal_shortcut(raw: &str) -> String {
	raw
		.replace("⌘⇧", "Ctrl+Shift+")
		.replace('⌘', "Ctrl+")
		.replace('↩', "Enter")
}

fn format_bytes(bytes: u64) -> String {
	const UNITS: &[&str] = &["B", "KiB", "MiB", "GiB", "TiB"];
	let mut value = bytes as f64;
	let mut unit_idx = 0usize;
	while value >= 1024.0 && unit_idx + 1 < UNITS.len() {
		value /= 1024.0;
		unit_idx += 1;
	}
	if unit_idx == 0 {
		format!("{bytes} B")
	} else {
		format!("{value:.1} {}", UNITS[unit_idx])
	}
}

fn ensure_config_file_exists(path: &Path, config: &Config) -> Result<(), String> {
	if path.exists() {
		return Ok(());
	}
	storage::save_config_to(path, config).map_err(|err| err.to_string())
}

/// Synchronizes pausing/resuming the background terminal event reader so interactive
/// child processes (such as `$VISUAL` / `$EDITOR`) get exclusive ownership of stdin/TTY.
struct InputReaderGate {
	state: Mutex<ReaderGateState>,
	cv: Condvar,
}

#[derive(Default)]
struct ReaderGateState {
	pause_requested: bool,
	paused: bool,
	stop: bool,
}

impl InputReaderGate {
	fn new() -> Arc<Self> {
		Arc::new(Self {
			state: Mutex::new(ReaderGateState::default()),
			cv: Condvar::new(),
		})
	}

	fn pause(&self) {
		let mut guard = self.state.lock().expect("input gate mutex poisoned");
		guard.pause_requested = true;
		while !guard.paused && !guard.stop {
			guard = self.cv.wait(guard).expect("input gate condvar poisoned");
		}
	}

	fn resume(&self) {
		let mut guard = self.state.lock().expect("input gate mutex poisoned");
		guard.pause_requested = false;
		self.cv.notify_all();
	}

	fn stop(&self) {
		let mut guard = self.state.lock().expect("input gate mutex poisoned");
		guard.stop = true;
		guard.pause_requested = false;
		self.cv.notify_all();
	}

	/// Blocks while paused; returns `false` when the reader thread should exit.
	fn wait_if_paused(&self) -> bool {
		let mut guard = self.state.lock().expect("input gate mutex poisoned");
		while guard.pause_requested && !guard.stop {
			guard.paused = true;
			self.cv.notify_all();
			guard = self.cv.wait(guard).expect("input gate condvar poisoned");
		}
		guard.paused = false;
		!guard.stop
	}

	fn mark_stopped(&self) {
		let mut guard = self.state.lock().expect("input gate mutex poisoned");
		guard.stop = true;
		guard.paused = true;
		self.cv.notify_all();
	}
}

pub(crate) fn run() -> Result<ExitCode, String> {
	if !io::stdin().is_terminal() {
		return Err(
			"interactive launcher requires a terminal (use `ashley pick` or `ashley match` for piped stdin)"
				.to_owned(),
		);
	}

	let (tx, rx) = mpsc::channel::<LauncherMsg>();
	let data_dir = config::default_data_dir();
	let now_secs = exchange_rates::now_unix_secs();

	let mut launcher = TuiLauncher::open(data_dir.as_deref(), tx.clone(), now_secs);
	launcher.spawn_platform_discovery();

	#[cfg(target_os = "macos")]
	let _app_watcher = {
		let tx_watch = tx.clone();
		ashley_platform::macos::app_watcher::AppWatcher::start_default(move |_| {
			let _ = tx_watch.send(LauncherMsg::AppsDirectoryChanged);
		})
		.ok()
	};

	let mut terminal = TuiTerminal::enter()?;
	let input_gate = InputReaderGate::new();

	let reader_gate = Arc::clone(&input_gate);
	let reader_handle = thread::spawn(move || {
		const POLL_INTERVAL: Duration = Duration::from_millis(25);
		while reader_gate.wait_if_paused() {
			match event::poll(POLL_INTERVAL) {
				Ok(true) => match event::read() {
					Ok(ev) => {
						if tx.send(LauncherMsg::Terminal(ev)).is_err() {
							break;
						}
					}
					Err(err) => {
						let _ = tx.send(LauncherMsg::TerminalError(err.to_string()));
						break;
					}
				},
				Ok(false) => {}
				Err(err) => {
					let _ = tx.send(LauncherMsg::TerminalError(err.to_string()));
					break;
				}
			}
		}
		reader_gate.mark_stopped();
	});

	terminal.draw(|frame| launcher.render(frame))?;

	let loop_result: Result<(), String> = (|| {
		while !launcher.should_exit {
			let Ok(first) = rx.recv() else {
				break;
			};
			let now = exchange_rates::now_unix_secs();
			process_message(&mut launcher, first, now)?;
			while !launcher.should_exit && launcher.pending_editor.is_none() {
				let Ok(next) = rx.try_recv() else {
					break;
				};
				process_message(&mut launcher, next, now)?;
			}

			if let Some(pending) = launcher.pending_editor.take() {
				let target_path = match &pending {
					PendingEditor::Config(p) | PendingEditor::File(p) => p.clone(),
				};
				input_gate.pause();
				terminal.restore();
				let editor_result = effects::run_editor_on_file(&target_path);
				terminal = TuiTerminal::enter()?;
				input_gate.resume();

				match (pending, editor_result) {
					(PendingEditor::Config(path), Ok(_)) => launcher.reload_config_from_disk(&path),
					(PendingEditor::File(path), Ok(_)) => {
						launcher.toast_message = Some(format!("Edited {}", path.display()));
					}
					(_, Err(err)) => launcher.toast_message = Some(err),
				}
			}

			if !launcher.should_exit {
				terminal.draw(|frame| launcher.render(frame))?;
			}
		}
		Ok(())
	})();

	if let Some(svc) = launcher.file_index.as_ref() {
		svc.stop();
	}
	input_gate.stop();
	let _ = reader_handle.join();
	terminal.restore();
	loop_result?;
	Ok(ExitCode::SUCCESS)
}

fn process_message(
	launcher: &mut TuiLauncher,
	msg: LauncherMsg,
	now_secs: u64,
) -> Result<(), String> {
	match msg {
		LauncherMsg::Terminal(Event::Key(key)) => launcher.handle_key(key, now_secs),
		LauncherMsg::Terminal(Event::Paste(text)) => launcher.handle_paste(&text, now_secs),
		LauncherMsg::Terminal(Event::Resize(_, _)) | LauncherMsg::Terminal(_) => {}
		LauncherMsg::TerminalError(err) => return Err(format!("terminal input error: {err}")),
		#[cfg(target_os = "macos")]
		LauncherMsg::AppsUpdated { generation, items } => {
			if generation == launcher.apps_refresh_generation {
				launcher.dispatch(InputEvent::AppsUpdated { items, now_secs }, now_secs);
			}
		}
		#[cfg(target_os = "macos")]
		LauncherMsg::AppsDirectoryChanged => {
			launcher.spawn_apps_refresh();
		}
		#[cfg(target_os = "macos")]
		LauncherMsg::SystemSettingsUpdated(items) => {
			launcher.dispatch(
				InputEvent::SystemSettingsUpdated { items, now_secs },
				now_secs,
			);
		}
		#[cfg(target_os = "macos")]
		LauncherMsg::WindowsUpdated(items) => {
			launcher.dispatch(InputEvent::WindowsUpdated { items, now_secs }, now_secs);
		}
		#[cfg(target_os = "macos")]
		LauncherMsg::DisksUpdated(items) => {
			launcher.dispatch(InputEvent::DisksUpdated { items, now_secs }, now_secs);
		}
		#[cfg(target_os = "macos")]
		LauncherMsg::DictionaryResults {
			request_id,
			entries,
			error,
		} => {
			launcher.dispatch(
				InputEvent::DictionaryResults {
					request_id,
					entries,
					error,
				},
				now_secs,
			);
		}
		#[cfg(target_os = "macos")]
		LauncherMsg::ActionFeedback(msg) => {
			launcher.toast_message = Some(msg);
		}
		LauncherMsg::FileSearchResults { request_id, items } => {
			launcher.dispatch(
				InputEvent::FileSearchResults {
					request_id,
					items,
					now_secs,
				},
				now_secs,
			);
		}
		LauncherMsg::FilePathResults {
			request_id,
			kind,
			home_dir,
			items,
		} => {
			launcher.dispatch(
				InputEvent::FilePathResults {
					request_id,
					kind,
					home_dir,
					items,
					now_secs,
				},
				now_secs,
			);
		}
		LauncherMsg::ExchangeRatesUpdated { rates, error } => {
			launcher.dispatch(
				InputEvent::ExchangeRatesUpdated {
					rates,
					error,
					now_secs,
				},
				now_secs,
			);
		}
	}
	Ok(())
}

#[cfg(test)]
mod tests {
	use std::fs;
	use std::sync::atomic::{AtomicU64, Ordering};

	use ashley_core::ModeId;

	use super::*;

	static DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

	fn unique_data_dir(name: &str) -> PathBuf {
		let seq = DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
		let dir = std::env::temp_dir().join(format!(
			"ashley-tui-launcher-{name}-{}-{seq}",
			std::process::id()
		));
		fs::create_dir_all(&dir).unwrap();
		dir
	}

	fn key(code: KeyCode) -> KeyEvent {
		KeyEvent::new(code, KeyModifiers::NONE)
	}

	#[test]
	fn evaluates_inline_calculator_and_persists_query_history_to_journal() {
		let dir = unique_data_dir("calc-history");
		let (tx, _rx) = mpsc::channel();
		let now = 1_700_000_000;

		let mut launcher = TuiLauncher::open(Some(&dir), tx, now);
		for ch in "1 + 2 * 3".chars() {
			launcher.handle_key(key(KeyCode::Char(ch)), now);
		}

		assert_eq!(launcher.view.results[0].kind, RowKind::Calculator);
		assert_eq!(launcher.view.results[0].title, "7");

		// Confirming an action keeps the TUI running, clears the query, and records history.
		launcher.handle_key(key(KeyCode::Enter), now);
		assert!(!launcher.should_exit);
		assert_eq!(launcher.query_input.text(), "");
		assert!(launcher.toast_message.is_some());

		// Escape explicitly exits the TUI.
		launcher.handle_key(key(KeyCode::Esc), now);
		assert!(launcher.should_exit);

		let reopened = storage::open_history_journal_in(&dir).unwrap();
		assert_eq!(reopened.state().queries(), &["1 + 2 * 3"]);

		let _ = fs::remove_dir_all(&dir);
	}

	#[test]
	fn settings_command_creates_config_queues_editor_and_hot_reloads() {
		let dir = unique_data_dir("settings-editor");
		let (tx, _rx) = mpsc::channel();
		let now = 1_700_000_000;

		let mut launcher = TuiLauncher::open(Some(&dir), tx, now);
		for ch in "ashley settings".chars() {
			launcher.handle_key(key(KeyCode::Char(ch)), now);
		}
		launcher.handle_key(key(KeyCode::Enter), now);

		// TUI stays alive, writes default config.toml, and schedules editor suspension.
		assert!(!launcher.should_exit);
		let config_path = match launcher.pending_editor.take() {
			Some(PendingEditor::Config(path)) => path,
			_ => panic!("expected PendingEditor::Config"),
		};
		assert_eq!(config_path, dir.join("config.toml"));
		assert!(config_path.exists());

		// Simulate user editing config.toml in $EDITOR and saving.
		fs::write(
			&config_path,
			"file_mode_prefix = \"ff\"\n[fuzzy_pinyin]\nzh_z = true\n",
		)
		.unwrap();
		launcher.reload_config_from_disk(&config_path);
		assert_eq!(launcher.state.config().file_mode_prefix, "ff");
		assert!(launcher.state.config().fuzzy_pinyin.zh_z);
		assert!(
			launcher
				.toast_message
				.as_deref()
				.is_some_and(|msg| msg.starts_with("Reloaded "))
		);

		let _ = fs::remove_dir_all(&dir);
	}

	#[test]
	fn switches_prefix_mode_toggles_action_menu_and_exits_mode_on_empty_backspace() {
		let dir = unique_data_dir("modes");
		let (tx, _rx) = mpsc::channel();
		let now = 1_700_000_000;

		let mut launcher = TuiLauncher::open(Some(&dir), tx, now);
		launcher.handle_key(key(KeyCode::Char('f')), now);
		launcher.handle_key(key(KeyCode::Char(' ')), now);

		assert_eq!(launcher.view.mode, ModeId::FileSearch);
		assert_eq!(launcher.view.mode_pill.as_deref(), Some("Files"));
		assert_eq!(launcher.query_input.text(), "");

		// Backspace on empty input returns cleanly to default mode.
		launcher.handle_key(key(KeyCode::Backspace), now);
		assert_eq!(launcher.view.mode, ModeId::Default);
		assert_eq!(launcher.view.mode_pill, None);

		// Ctrl+K toggles action menu; Esc closes action menu without exiting the TUI.
		for ch in "2^8".chars() {
			launcher.handle_key(key(KeyCode::Char(ch)), now);
		}
		launcher.handle_key(
			KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL),
			now,
		);
		assert!(launcher.view.action_menu.open);
		launcher.handle_key(key(KeyCode::Esc), now);
		assert!(!launcher.view.action_menu.open);
		assert!(!launcher.should_exit);

		let _ = fs::remove_dir_all(&dir);
	}
}
