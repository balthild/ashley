//! Platform-independent launcher state machine.
//!
//! This crate owns everything observable before a native shell renders a view:
//! prefix-triggered modes, the search index, transparent frecency ranking,
//! selection and action-menu state, split detail models, and schema-driven
//! settings. Callers feed input events in and receive a `ViewState` snapshot
//! alongside platform `Effect` commands.

#![forbid(unsafe_code)]

pub mod config;
pub mod effect;
pub mod event;
pub mod history;
pub mod index;
pub mod locale;
pub mod mode;
pub mod state;
pub mod view;

pub use ashley_calc as calc;
pub use ashley_dict as dict;
pub use config::{
	Config, ConfigError, DEFAULT_PANEL_WIDTH, FuzzyPinyinConfig, InputSource, MAX_PANEL_WIDTH,
	MIN_PANEL_WIDTH, SettingField, SettingGroup, SettingKind, SettingOption, SettingSection,
	SettingValue, SettingsSchema, UiDensity,
};
pub use effect::Effect;
pub use event::{FilePathMatchKind, InputEvent, WindowFocusUpdate};
pub use history::{
	DEFAULT_QUERY_HISTORY_LIMIT, DEFAULT_RECENT_DICT_LIMIT, DEFAULT_RECENT_FILES_LIMIT, HistoryEvent,
	HistoryStore, RecentFile,
};
pub use index::{
	EmptyQueryOptions, FrecencyEntry, FrecencyEvent, FrecencyStore, IndexRecord, ItemKind,
	ItemPayload, SearchHit, SearchIndex, WindowSpace,
};
pub use locale::{AliasLanguages, LocalizedAliases, LocalizedTitle};
pub use mode::{ModeId, ModeSpec};
pub use state::LauncherState;
pub use view::{
	ActionItem, ActionMenuView, DetailPane, FooterAction, FooterHint, HighlightSpan, ResultRow,
	RowKind, ViewState, WindowTier,
};
