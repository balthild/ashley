//! macOS keyboard input source discovery and switching via Carbon TIS.
//!
//! Uses `TISCreateInputSourceList`, `TISCopyCurrentKeyboardInputSource`, and
//! `TISSelectInputSource` so Ashley can switch input methods reliably from its
//! non-activating `NSPanel` and restore the previous input source on close.
//!
//! All TIS functions must be called on the main thread when running under AppKit.

use std::collections::HashSet;
use std::fmt;
use std::ptr::NonNull;

use ashley_core::InputSource;
use objc2_core_foundation::{CFArray, CFBoolean, CFDictionary, CFRetained, CFString, CFType};

type OSStatus = i32;

const NO_ERR: OSStatus = 0;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
	static kTISPropertyInputSourceCategory: &'static CFString;
	static kTISCategoryKeyboardInputSource: &'static CFString;
	static kTISPropertyInputSourceIsSelectCapable: &'static CFString;
	static kTISPropertyInputSourceIsEnabled: &'static CFString;
	static kTISPropertyInputSourceID: &'static CFString;
	static kTISPropertyLocalizedName: &'static CFString;

	fn TISCreateInputSourceList(
		properties: Option<&CFDictionary>,
		include_all_installed: u8,
	) -> Option<NonNull<CFArray>>;
	fn TISCopyCurrentKeyboardInputSource() -> Option<NonNull<CFType>>;
	fn TISGetInputSourceProperty(
		input_source: &CFType,
		property_key: &CFString,
	) -> Option<NonNull<CFType>>;
	fn TISSelectInputSource(input_source: &CFType) -> OSStatus;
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
	// SAFETY: TIS property keys and `CFBoolean::new(true)` are valid CFType globals.
	let (cat_key, cat_val, select_key, enabled_key, id_key, name_key) = unsafe {
		(
			kTISPropertyInputSourceCategory,
			kTISCategoryKeyboardInputSource,
			kTISPropertyInputSourceIsSelectCapable,
			kTISPropertyInputSourceIsEnabled,
			kTISPropertyInputSourceID,
			kTISPropertyLocalizedName,
		)
	};
	let cf_true: &CFType = CFBoolean::new(true);
	let filter = CFDictionary::from_slices(
		&[cat_key, select_key, enabled_key],
		&[cat_val as &CFType, cf_true, cf_true],
	);

	// SAFETY: `TISCreateInputSourceList` follows the CoreFoundation Create rule.
	let Some(list) = (unsafe {
		TISCreateInputSourceList(Some(filter.as_opaque()), 0).map(|raw| CFRetained::from_raw(raw))
	}) else {
		return Vec::new();
	};

	let count = list.count();
	let mut seen = HashSet::new();
	let mut sources = Vec::with_capacity(count.max(0) as usize);
	for idx in 0..count {
		let Some(item) = cf_array_cf_type(&list, idx) else {
			continue;
		};
		let Some(id) = input_source_string_property(&item, id_key) else {
			continue;
		};
		if id.is_empty() || !seen.insert(id.clone()) {
			continue;
		}
		let name = input_source_string_property(&item, name_key)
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
	// SAFETY: `TISCopyCurrentKeyboardInputSource` follows the CoreFoundation Copy rule.
	let current =
		unsafe { TISCopyCurrentKeyboardInputSource().map(|raw| CFRetained::from_raw(raw)) }?;
	let id_key: &CFString = unsafe { kTISPropertyInputSourceID };
	input_source_string_property(&current, id_key).filter(|s| !s.is_empty())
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

	let cf_id = CFString::from_str(source_id);
	let (id_key, select_key, enabled_key) = unsafe {
		(
			kTISPropertyInputSourceID,
			kTISPropertyInputSourceIsSelectCapable,
			kTISPropertyInputSourceIsEnabled,
		)
	};
	let cf_true: &CFType = CFBoolean::new(true);
	let filter = CFDictionary::from_slices(
		&[id_key, select_key, enabled_key],
		&[&*cf_id as &CFType, cf_true, cf_true],
	);

	// SAFETY: `TISCreateInputSourceList` follows the CoreFoundation Create rule.
	let list = unsafe {
		TISCreateInputSourceList(Some(filter.as_opaque()), 0).map(|raw| CFRetained::from_raw(raw))
	}
	.ok_or_else(|| InputSourceError::NotFound(source_id.to_owned()))?;

	for idx in 0..list.count() {
		let Some(item) = cf_array_cf_type(&list, idx) else {
			continue;
		};
		let select_capable = input_source_bool_property(&item, select_key).unwrap_or(false);
		if !select_capable {
			continue;
		}
		let status = unsafe { TISSelectInputSource(&item) };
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

fn cf_array_cf_type(array: &CFArray, idx: isize) -> Option<CFRetained<CFType>> {
	if idx < 0 || idx >= array.count() {
		return None;
	}
	// SAFETY: `idx` is checked against `0..array.count()` above and TIS arrays hold CFType objects.
	let raw = unsafe { array.value_at_index(idx) };
	let ptr = NonNull::new(raw.cast::<CFType>().cast_mut())?;
	Some(unsafe { CFRetained::retain(ptr) })
}

fn input_source_property(input_source: &CFType, key: &CFString) -> Option<CFRetained<CFType>> {
	// SAFETY: `TISGetInputSourceProperty` returns a borrowed pointer (Get rule).
	let raw = unsafe { TISGetInputSourceProperty(input_source, key) }?;
	Some(unsafe { CFRetained::retain(raw) })
}

fn input_source_string_property(input_source: &CFType, key: &CFString) -> Option<String> {
	let val = input_source_property(input_source, key)?;
	let cf_str = val.downcast::<CFString>().ok()?;
	Some(cf_str.to_string())
}

fn input_source_bool_property(input_source: &CFType, key: &CFString) -> Option<bool> {
	let val = input_source_property(input_source, key)?;
	let flag = val.downcast::<CFBoolean>().ok()?;
	Some(flag.as_bool())
}
