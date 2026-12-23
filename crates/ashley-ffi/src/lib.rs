//! UniFFI bindings surface consumed by native platform shells.
//!
//! Exposes the unified `ashley-core` state machine through [`LauncherSession`]
//! and plain value records/enums so native shells (Swift on macOS, C# on
//! Windows) render declarative [`abi::ViewState`] snapshots and execute emitted
//! [`abi::Effect`] commands with full compile-time type safety.

pub mod abi;

use std::sync::{Arc, Mutex};

use ashley_core::LauncherState;

use crate::abi::{Config, InputEvent, StepOutput, ViewState};

uniffi::setup_scaffolding!();

/// Returns the core crate version string.
#[uniffi::export]
pub fn ashley_core_version() -> String {
	env!("CARGO_PKG_VERSION").to_owned()
}

/// Thread-safe handle around [`LauncherState`] exported over UniFFI.
#[derive(uniffi::Object)]
pub struct LauncherSession {
	state: Mutex<LauncherState>,
}

#[uniffi::export]
impl LauncherSession {
	/// Creates a session initialized with the default configuration.
	#[uniffi::constructor]
	pub fn new() -> Arc<Self> {
		Arc::new(Self {
			state: Mutex::new(LauncherState::default()),
		})
	}

	/// Creates a session initialized with an explicit configuration snapshot.
	#[uniffi::constructor]
	pub fn with_config(config: Config) -> Arc<Self> {
		Arc::new(Self {
			state: Mutex::new(LauncherState::new(config.into())),
		})
	}

	/// Returns the current declarative [`ViewState`] snapshot.
	pub fn view_state(&self) -> ViewState {
		let state = self.state.lock().expect("launcher state mutex poisoned");
		state.view_state().into()
	}

	/// Returns the current validated [`Config`] snapshot.
	pub fn config(&self) -> Config {
		let state = self.state.lock().expect("launcher state mutex poisoned");
		state.config().clone().into()
	}

	/// Feeds one [`InputEvent`] into the state machine and returns the updated
	/// [`ViewState`] plus any [`abi::Effect`] commands to execute.
	pub fn step(&self, event: InputEvent) -> StepOutput {
		let mut state = self.state.lock().expect("launcher state mutex poisoned");
		let (view, effects) = state.step(event.into());
		StepOutput {
			view: view.into(),
			effects: effects.into_iter().map(Into::into).collect(),
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::abi::{Effect, ModeId, WindowTier};

	#[test]
	fn session_exposes_version_and_steps_cleanly() {
		assert_eq!(ashley_core_version(), "0.0.0");

		let session = LauncherSession::new();
		let shown = session.step(InputEvent::PanelShown { now_secs: 100 });
		assert!(shown.view.visible);
		assert_eq!(shown.view.window_tier, WindowTier::Compact);

		let dict = session.step(InputEvent::QueryChanged {
			text: "d rust".into(),
			now_secs: 101,
		});
		assert_eq!(dict.view.mode, ModeId::Dictionary);
		assert_eq!(
			dict.effects,
			vec![Effect::QueryDictionary {
				request_id: 1,
				query: "rust".into(),
				limit: 20,
			}]
		);
	}
}
