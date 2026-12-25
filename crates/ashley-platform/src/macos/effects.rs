//! Side-effect execution for macOS (`LaunchApp`, `FocusWindow`, `OpenFile`,
//! `RevealFile`, and `CopyText`).

use std::fmt;
use std::io::Write;
use std::process::{Command, Stdio};

use ashley_core::Effect;

use crate::macos::disks::{eject_all_disks, eject_disk};
use crate::macos::input_source::{restore_input_source, select_input_source};
use crate::macos::windows::{WindowSwitchError, focus_window};

/// Errors produced when executing a platform side-effect on macOS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EffectError {
	/// Window switching requires macOS Accessibility permission.
	AccessibilityRequired,
	/// An OS command or API call failed.
	Failed(String),
}

impl fmt::Display for EffectError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::AccessibilityRequired => {
				f.write_str("macOS Accessibility permission is required to switch windows")
			}
			Self::Failed(msg) => f.write_str(msg),
		}
	}
}

impl std::error::Error for EffectError {}

/// Executes OS-level side effects emitted by `ashley-core`.
///
/// UI lifecycle and async query effects (`HidePanel`, `OpenSettingsWindow`,
/// `CloseSettingsWindow`, `QueryDictionary`, `SearchFiles`, `RefreshIndex`,
/// `PersistConfig`) are owned by the native shell and return `Ok(())`.
pub fn execute_effect(effect: &Effect) -> Result<(), EffectError> {
	match effect {
		Effect::LaunchApp { path, bundle_id } => launch_app(path, bundle_id.as_deref()),
		Effect::FocusWindow { window_id, pid } => {
			focus_window(*window_id, *pid).map_err(|err| match err {
				WindowSwitchError::AccessibilityNotGranted => EffectError::AccessibilityRequired,
				other => EffectError::Failed(other.to_string()),
			})
		}
		Effect::OpenFile { path } => run_open(&[path]),
		Effect::OpenUrl { url } => run_open(&[url]),
		Effect::RevealFile { path } => run_open(&["-R", path]),
		Effect::CopyText { text } => copy_text(text),
		Effect::SelectInputSource { source_id } => {
			select_input_source(source_id).map_err(|err| EffectError::Failed(err.to_string()))
		}
		Effect::RestoreInputSource {
			previous_source_id,
			expected_current_source_id,
		} => restore_input_source(previous_source_id, expected_current_source_id)
			.map_err(|err| EffectError::Failed(err.to_string())),
		Effect::EjectDisk {
			mount_point,
			bsd_name,
		} => eject_disk(mount_point, bsd_name.as_deref())
			.map_err(|err| EffectError::Failed(err.to_string())),
		Effect::EjectAllDisks => eject_all_disks().map_err(|err| EffectError::Failed(err.to_string())),
		Effect::QueryDictionary { .. }
		| Effect::SearchFiles { .. }
		| Effect::MatchFilePath { .. }
		| Effect::RefreshDisks
		| Effect::RefreshIndex
		| Effect::FetchExchangeRates
		| Effect::HidePanel
		| Effect::OpenSettingsWindow { .. }
		| Effect::CloseSettingsWindow
		| Effect::PersistConfig { .. }
		| Effect::PersistFrecency
		| Effect::PersistHistory => Ok(()),
	}
}

/// Launches or activates an application via macOS LaunchServices (`open`).
pub fn launch_app(path: &str, bundle_id: Option<&str>) -> Result<(), EffectError> {
	if !path.is_empty() && run_open(&[path]).is_ok() {
		return Ok(());
	}
	if let Some(bid) = bundle_id {
		return run_open(&["-b", bid]);
	}
	Err(EffectError::Failed(format!(
		"failed to launch application at {path}"
	)))
}

/// Copies UTF-8 text to the macOS general pasteboard via `pbcopy`.
pub fn copy_text(text: &str) -> Result<(), EffectError> {
	let mut child = Command::new("/usr/bin/pbcopy")
		.stdin(Stdio::piped())
		.stdout(Stdio::null())
		.stderr(Stdio::null())
		.spawn()
		.map_err(|err| EffectError::Failed(format!("failed to spawn pbcopy: {err}")))?;

	if let Some(mut stdin) = child.stdin.take() {
		stdin
			.write_all(text.as_bytes())
			.map_err(|err| EffectError::Failed(format!("failed to write to pbcopy: {err}")))?;
	}

	let status = child
		.wait()
		.map_err(|err| EffectError::Failed(format!("failed to wait on pbcopy: {err}")))?;
	if status.success() {
		Ok(())
	} else {
		Err(EffectError::Failed(format!(
			"pbcopy exited with status {status}"
		)))
	}
}

fn run_open(args: &[&str]) -> Result<(), EffectError> {
	let status = Command::new("/usr/bin/open")
		.args(args)
		.stdin(Stdio::null())
		.stdout(Stdio::null())
		.stderr(Stdio::null())
		.status()
		.map_err(|err| EffectError::Failed(format!("failed to run open: {err}")))?;
	if status.success() {
		Ok(())
	} else {
		Err(EffectError::Failed(format!(
			"open {args:?} exited with status {status}"
		)))
	}
}
