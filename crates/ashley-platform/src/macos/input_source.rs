//! macOS keyboard input source discovery and switching via Carbon TIS.
//!
//! Uses `TISCreateInputSourceList`, `TISCopyCurrentKeyboardInputSource`, and
//! `TISSelectInputSource` so Ashley can switch input methods reliably from its
//! non-activating `NSPanel` and restore the previous input source on close.
//!
//! All TIS functions must be called on the main thread when running under AppKit.

use std::collections::HashSet;
use std::fmt;

use ashley_core::InputSource;

use crate::macos::cf::{
	CFRef, CFTypeRef, cf_array_get, cf_array_len, cf_bool_to_rust, cf_dict_from_pairs,
	cf_string_from_str, cf_string_to_rust, kCFBooleanTrue,
};

type OSStatus = i32;

const NO_ERR: OSStatus = 0;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
	static kTISPropertyInputSourceCategory: CFTypeRef;
	static kTISCategoryKeyboardInputSource: CFTypeRef;
	static kTISPropertyInputSourceIsSelectCapable: CFTypeRef;
	static kTISPropertyInputSourceIsEnabled: CFTypeRef;
	static kTISPropertyInputSourceID: CFTypeRef;
	static kTISPropertyLocalizedName: CFTypeRef;

	fn TISCreateInputSourceList(properties: CFTypeRef, include_all_installed: u8) -> CFTypeRef;
	fn TISCopyCurrentKeyboardInputSource() -> CFTypeRef;
	fn TISGetInputSourceProperty(input_source: CFTypeRef, property_key: CFTypeRef) -> CFTypeRef;
	fn TISSelectInputSource(input_source: CFTypeRef) -> OSStatus;
}

/// Errors returned when querying or switching macOS keyboard input sources.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputSourceError {
	/// No enabled, selectable input source matched the requested ID.
	NotFound(String),
	/// `TISSelectInputSource` returned a non-zero `OSStatus`.
	SelectFailed {
		/// Requested input source identifier.
		source_id: String,
		/// macOS `OSStatus` error code.
		status: i32,
	},
}

impl fmt::Display for InputSourceError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::NotFound(id) => write!(f, "enabled input source not found: {id}"),
			Self::SelectFailed { source_id, status } => {
				write!(
					f,
					"failed to select input source {source_id} (OSStatus {status})"
				)
			}
		}
	}
}

impl std::error::Error for InputSourceError {}

/// Lists all currently enabled, selectable keyboard input sources (layouts and IMEs)
/// in macOS menu-bar order.
///
/// Must be called on the main thread when running under AppKit.
pub fn list_input_sources() -> Vec<InputSource> {
	// SAFETY: TIS property keys and `kCFBooleanTrue` are immutable Carbon/CF globals.
	let filter = unsafe {
		cf_dict_from_pairs(&[
			(
				kTISPropertyInputSourceCategory,
				kTISCategoryKeyboardInputSource,
			),
			(kTISPropertyInputSourceIsSelectCapable, kCFBooleanTrue),
			(kTISPropertyInputSourceIsEnabled, kCFBooleanTrue),
		])
	};
	let Some(filter) = filter else {
		return Vec::new();
	};

	// SAFETY: `filter` is a valid `CFDictionaryRef`; result follows the Create rule.
	let list = unsafe { CFRef::from_owned(TISCreateInputSourceList(filter.as_ptr(), 0)) };
	let Some(list) = list else {
		return Vec::new();
	};
	let Some(count) = (unsafe { cf_array_len(list.as_ptr()) }) else {
		return Vec::new();
	};

	let mut seen = HashSet::new();
	let mut sources = Vec::with_capacity(count.max(0) as usize);
	for idx in 0..count {
		// SAFETY: `0 <= idx < count` and `list` is a `CFArray` of `TISInputSourceRef`.
		let item = unsafe { cf_array_get(list.as_ptr(), idx) };
		let Some(id) = input_source_string_property(item, unsafe { kTISPropertyInputSourceID }) else {
			continue;
		};
		if id.is_empty() || !seen.insert(id.clone()) {
			continue;
		}
		let name = input_source_string_property(item, unsafe { kTISPropertyLocalizedName })
			.filter(|s| !s.is_empty())
			.unwrap_or_else(|| id.clone());
		sources.push(InputSource { id, name });
	}
	sources
}

/// Returns the identifier (`kTISPropertyInputSourceID`) of the currently active
/// keyboard input source, if available.
///
/// Must be called on the main thread when running under AppKit.
pub fn current_input_source() -> Option<String> {
	// SAFETY: `TISCopyCurrentKeyboardInputSource` follows the Copy rule.
	let current = unsafe { CFRef::from_owned(TISCopyCurrentKeyboardInputSource()) }?;
	input_source_string_property(current.as_ptr(), unsafe { kTISPropertyInputSourceID })
		.filter(|s| !s.is_empty())
}

/// Switches the active keyboard input source to the enabled source matching `source_id`.
///
/// Returns `Ok(())` without issuing a TIS call when `source_id` is already active.
/// Must be called on the main thread when running under AppKit.
pub fn select_input_source(source_id: &str) -> Result<(), InputSourceError> {
	if source_id.is_empty() {
		return Err(InputSourceError::NotFound(String::new()));
	}
	if current_input_source().as_deref() == Some(source_id) {
		return Ok(());
	}

	let cf_id = cf_string_from_str(source_id)
		.ok_or_else(|| InputSourceError::NotFound(source_id.to_owned()))?;
	// SAFETY: `kTISPropertyInputSourceID` and `cf_id` are valid `CFTypeRef` pointers.
	let filter = unsafe {
		cf_dict_from_pairs(&[
			(kTISPropertyInputSourceID, cf_id.as_ptr()),
			(kTISPropertyInputSourceIsSelectCapable, kCFBooleanTrue),
			(kTISPropertyInputSourceIsEnabled, kCFBooleanTrue),
		])
	}
	.ok_or_else(|| InputSourceError::NotFound(source_id.to_owned()))?;

	// SAFETY: `filter` is a valid `CFDictionaryRef`; result follows the Create rule.
	let list = unsafe { CFRef::from_owned(TISCreateInputSourceList(filter.as_ptr(), 0)) }
		.ok_or_else(|| InputSourceError::NotFound(source_id.to_owned()))?;
	let count = unsafe { cf_array_len(list.as_ptr()) }.unwrap_or(0);

	for idx in 0..count {
		let item = unsafe { cf_array_get(list.as_ptr(), idx) };
		let select_capable = unsafe {
			cf_bool_to_rust(TISGetInputSourceProperty(
				item,
				kTISPropertyInputSourceIsSelectCapable,
			))
		}
		.unwrap_or(false);
		if !select_capable {
			continue;
		}
		let status = unsafe { TISSelectInputSource(item) };
		if status == NO_ERR {
			return Ok(());
		}
		return Err(InputSourceError::SelectFailed {
			source_id: source_id.to_owned(),
			status,
		});
	}

	Err(InputSourceError::NotFound(source_id.to_owned()))
}

/// Restores `previous_source_id` only if the currently active input source still
/// matches `expected_current_source_id`.
///
/// If the user manually switched input methods while the panel was open, this
/// leaves their chosen input method intact and returns `Ok(())`.
/// Must be called on the main thread when running under AppKit.
pub fn restore_input_source(
	previous_source_id: &str,
	expected_current_source_id: &str,
) -> Result<(), InputSourceError> {
	if current_input_source().as_deref() != Some(expected_current_source_id) {
		return Ok(());
	}
	select_input_source(previous_source_id)
}

fn input_source_string_property(input_source: CFTypeRef, key: CFTypeRef) -> Option<String> {
	// SAFETY: `TISGetInputSourceProperty` returns a borrowed pointer (Get rule).
	let value = unsafe { TISGetInputSourceProperty(input_source, key) };
	unsafe { cf_string_to_rust(value) }
}
