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
pub mod index;
pub mod mode;
pub mod state;
pub mod view;
