//! macOS window enumeration and Accessibility-based window switching.
//!
//! Combines `CGWindowListCopyWindowInfo` (to discover running GUI processes
//! across all Spaces) with Accessibility (`AXUIElement`) to read real window
//! titles without Screen Recording permission, unminimise minimised windows,
//! raise the target window (`AXMain` + `AXRaise`), and bring its owning
//! application frontmost (`AXFrontmost`).

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::ptr::{self, NonNull};

use ashley_core::{IndexRecord, ItemKind, ItemPayload};
use objc2_application_services::{
	AXError, AXIsProcessTrusted, AXIsProcessTrustedWithOptions, AXUIElement,
	kAXTrustedCheckOptionPrompt,
};
use objc2_core_foundation::{
	CFArray, CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType,
};
use objc2_core_graphics::{
	CGWindowID, CGWindowListCopyWindowInfo, CGWindowListOption, kCGNullWindowID, kCGWindowLayer,
	kCGWindowName, kCGWindowNumber, kCGWindowOwnerName, kCGWindowOwnerPID,
};

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
	// Standard macOS Accessibility SPI used by window managers to map an
	// `AXUIElement` window back to its `CGWindowID`. Not exposed in Apple's
	// public headers, so `objc2-application-services` does not generate it.
	fn _AXUIElementGetWindow(element: &AXUIElement, window_id: *mut CGWindowID) -> AXError;
}

/// Errors returned when raising or switching to a macOS window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowSwitchError {
	/// Accessibility permission has not been granted to Ashley.
	AccessibilityNotGranted,
	/// No matching window was found on the target process.
	WindowNotFound {
		/// Requested window identifier.
		window_id: u64,
		/// Target process identifier.
		pid: u32,
	},
	/// An Accessibility API call returned a non-zero `AXError` code.
	AccessibilityError(i32),
}

impl fmt::Display for WindowSwitchError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::AccessibilityNotGranted => {
				f.write_str("macOS Accessibility permission is required to switch windows")
			}
			Self::WindowNotFound { window_id, pid } => {
				write!(f, "window {window_id} not found on process {pid}")
			}
			Self::AccessibilityError(code) => write!(f, "Accessibility API error ({code})"),
		}
	}
}

impl std::error::Error for WindowSwitchError {}

/// Returns `true` if the current process holds macOS Accessibility permission.
pub fn is_accessibility_trusted() -> bool {
	// SAFETY: `AXIsProcessTrusted` takes no arguments and has no preconditions.
	unsafe { AXIsProcessTrusted() }
}

/// Checks Accessibility trust and asks macOS to display the system prompt if untrusted.
pub fn request_accessibility_permission() -> bool {
	// SAFETY: `kAXTrustedCheckOptionPrompt` is an immutable Apple global constant.
	let prompt_key: &CFString = unsafe { kAXTrustedCheckOptionPrompt };
	let options = CFDictionary::from_slices(&[prompt_key], &[CFBoolean::new(true)]);
	// SAFETY: `options` maps `kAXTrustedCheckOptionPrompt` to a `CFBoolean`.
	unsafe { AXIsProcessTrustedWithOptions(Some(options.as_opaque())) }
}

/// Enumerates open user windows across Spaces as [`IndexRecord`] items.
///
/// Uses Accessibility (`AXWindows`) when trusted so window titles and minimised
/// or off-Space windows are visible without requiring Screen Recording
/// permission, and degrades to `CGWindowListCopyWindowInfo` when untrusted.
pub fn enumerate_windows() -> Vec<IndexRecord> {
	let current_pid = std::process::id();
	let cg_entries = collect_cg_windows(current_pid);

	if is_accessibility_trusted() {
		let mut pid_to_owner: BTreeMap<u32, String> = BTreeMap::new();
		for entry in &cg_entries {
			pid_to_owner
				.entry(entry.pid)
				.or_insert_with(|| entry.owner_name.clone());
		}

		let mut out = Vec::new();
		for (pid, owner_name) in pid_to_owner {
			collect_ax_windows_for_pid(pid, &owner_name, &mut out);
		}
		if !out.is_empty() {
			return out;
		}
	}

	// Fallback when Accessibility is not yet granted: surface CGWindow entries.
	let mut seen = HashSet::new();
	let mut out = Vec::new();
	for entry in cg_entries {
		let title = entry
			.window_name
			.unwrap_or_else(|| entry.owner_name.clone());
		if title.trim().is_empty() {
			continue;
		}
		let id = format!("win:{}", entry.window_id);
		if !seen.insert(id.clone()) {
			continue;
		}
		out.push(IndexRecord {
			id,
			kind: ItemKind::Window,
			title,
			subtitle: Some(entry.owner_name.clone()),
			aliases: vec![entry.owner_name.clone()],
			icon_key: format!("pid:{}", entry.pid),
			payload: ItemPayload::Window {
				window_id: u64::from(entry.window_id),
				app_name: entry.owner_name,
				pid: entry.pid,
			},
		});
	}
	out
}

/// Raises, unminimises, and focuses a specific window owned by `pid`.
pub fn focus_window(window_id: u64, pid: u32) -> Result<(), WindowSwitchError> {
	if !is_accessibility_trusted() {
		return Err(WindowSwitchError::AccessibilityNotGranted);
	}

	let app_ax = unsafe { AXUIElement::new_application(pid as i32) };
	let windows_attr = CFString::from_str("AXWindows");
	let windows_val = ax_copy_attribute(&app_ax, &windows_attr)
		.map_err(|err| WindowSwitchError::AccessibilityError(err.0))?;
	let windows_array = windows_val
		.downcast::<CFArray>()
		.map_err(|_| WindowSwitchError::WindowNotFound { window_id, pid })?;

	let mut target_win: Option<CFRetained<AXUIElement>> = None;
	for idx in 0..windows_array.count() {
		let Some(win_el) = cf_array_element::<AXUIElement>(&windows_array, idx) else {
			continue;
		};
		if ax_window_id(&win_el, pid, idx as u32) == window_id {
			target_win = Some(win_el);
			break;
		}
	}

	let win_el = target_win.ok_or(WindowSwitchError::WindowNotFound { window_id, pid })?;

	// Unminimise if currently in the Dock.
	let min_attr = CFString::from_str("AXMinimized");
	if let Ok(val) = ax_copy_attribute(&win_el, &min_attr)
		&& let Ok(flag) = val.downcast::<CFBoolean>()
		&& flag.as_bool()
	{
		let _ = unsafe { win_el.set_attribute_value(&min_attr, CFBoolean::new(false)) };
	}

	let main_attr = CFString::from_str("AXMain");
	let _ = unsafe { win_el.set_attribute_value(&main_attr, CFBoolean::new(true)) };

	let raise_action = CFString::from_str("AXRaise");
	let err = unsafe { win_el.perform_action(&raise_action) };
	if err != AXError::Success {
		return Err(WindowSwitchError::AccessibilityError(err.0));
	}

	let frontmost_attr = CFString::from_str("AXFrontmost");
	let _ = unsafe { app_ax.set_attribute_value(&frontmost_attr, CFBoolean::new(true)) };

	Ok(())
}

struct CgWindowInfo {
	window_id: CGWindowID,
	pid: u32,
	owner_name: String,
	window_name: Option<String>,
}

fn collect_cg_windows(exclude_pid: u32) -> Vec<CgWindowInfo> {
	let Some(list) =
		CGWindowListCopyWindowInfo(CGWindowListOption::ExcludeDesktopElements, kCGNullWindowID)
	else {
		return Vec::new();
	};

	let key_layer: &CFString = unsafe { kCGWindowLayer };
	let key_pid: &CFString = unsafe { kCGWindowOwnerPID };
	let key_owner: &CFString = unsafe { kCGWindowOwnerName };
	let key_name: &CFString = unsafe { kCGWindowName };
	let key_number: &CFString = unsafe { kCGWindowNumber };

	let mut out = Vec::new();
	for idx in 0..list.count() {
		let Some(dict) = cf_array_element::<CFDictionary>(&list, idx) else {
			continue;
		};

		// Keep only standard desktop windows (`layer == 0`).
		if cf_dict_i64(&dict, key_layer) != Some(0) {
			continue;
		}
		let Some(pid) = cf_dict_i64(&dict, key_pid).and_then(|v| u32::try_from(v).ok()) else {
			continue;
		};
		if pid == exclude_pid {
			continue;
		}
		let Some(window_id) = cf_dict_i64(&dict, key_number).and_then(|v| u32::try_from(v).ok()) else {
			continue;
		};
		let Some(owner_name) = cf_dict_string(&dict, key_owner) else {
			continue;
		};
		if owner_name.trim().is_empty() {
			continue;
		}
		let window_name = cf_dict_string(&dict, key_name)
			.map(|s| s.trim().to_owned())
			.filter(|s| !s.is_empty());

		out.push(CgWindowInfo {
			window_id,
			pid,
			owner_name,
			window_name,
		});
	}
	out
}

fn collect_ax_windows_for_pid(pid: u32, owner_name: &str, out: &mut Vec<IndexRecord>) {
	let app_ax = unsafe { AXUIElement::new_application(pid as i32) };
	let windows_attr = CFString::from_str("AXWindows");
	let Ok(windows_val) = ax_copy_attribute(&app_ax, &windows_attr) else {
		return;
	};
	let Ok(windows_array) = windows_val.downcast::<CFArray>() else {
		return;
	};

	let title_attr = CFString::from_str("AXTitle");
	let subrole_attr = CFString::from_str("AXSubrole");

	for idx in 0..windows_array.count() {
		let Some(win_el) = cf_array_element::<AXUIElement>(&windows_array, idx) else {
			continue;
		};

		// Filter out invisible helper windows when subrole metadata is available.
		if let Ok(subrole_val) = ax_copy_attribute(&win_el, &subrole_attr)
			&& let Ok(subrole_cf) = subrole_val.downcast::<CFString>()
		{
			let subrole = subrole_cf.to_string();
			if !matches!(subrole.as_str(), "AXStandardWindow" | "AXDialog" | "") {
				continue;
			}
		}

		let title = ax_copy_attribute(&win_el, &title_attr)
			.ok()
			.and_then(|v| v.downcast::<CFString>().ok())
			.map(|s| s.to_string().trim().to_owned())
			.filter(|s| !s.is_empty());

		let Some(title) = title else {
			continue;
		};

		let window_id = ax_window_id(&win_el, pid, idx as u32);
		let mut aliases = Vec::new();
		if !owner_name.eq_ignore_ascii_case(&title) {
			aliases.push(owner_name.to_owned());
		}

		out.push(IndexRecord {
			id: format!("win:{window_id}"),
			kind: ItemKind::Window,
			title,
			subtitle: Some(owner_name.to_owned()),
			aliases,
			icon_key: format!("pid:{pid}"),
			payload: ItemPayload::Window {
				window_id,
				app_name: owner_name.to_owned(),
				pid,
			},
		});
	}
}

fn ax_copy_attribute(
	element: &AXUIElement,
	attribute: &CFString,
) -> Result<CFRetained<CFType>, AXError> {
	let mut raw: *const CFType = ptr::null();
	let err = unsafe { element.copy_attribute_value(attribute, NonNull::from(&mut raw)) };
	if err != AXError::Success {
		return Err(err);
	}
	let non_null = NonNull::new(raw.cast_mut()).ok_or(AXError::NoValue)?;
	// SAFETY: `AXUIElementCopyAttributeValue` follows the CoreFoundation Copy rule.
	Ok(unsafe { CFRetained::from_raw(non_null) })
}

fn ax_window_id(win_el: &AXUIElement, pid: u32, fallback_index: u32) -> u64 {
	let mut cg_id: CGWindowID = 0;
	if unsafe { _AXUIElementGetWindow(win_el, &mut cg_id) } == AXError::Success && cg_id != 0 {
		u64::from(cg_id)
	} else {
		// Deterministic synthetic ID in the upper 32 bits so it never collides with real CGWindowIDs.
		((u64::from(pid) << 32) | u64::from(fallback_index)).max(1)
	}
}

fn cf_array_element<T: objc2_core_foundation::ConcreteType>(
	array: &CFArray,
	idx: isize,
) -> Option<CFRetained<T>> {
	// SAFETY: `idx` is bounded by `0..array.count()` at every call site; the array holds CFType objects.
	let raw = unsafe { array.value_at_index(idx) };
	let ptr = NonNull::new(raw.cast::<CFType>().cast_mut())?;
	let retained = unsafe { CFRetained::retain(ptr) };
	retained.downcast::<T>().ok()
}

fn cf_dict_get_cf_type(dict: &CFDictionary, key: &CFString) -> Option<CFRetained<CFType>> {
	let key_ptr: *const CFString = key;
	// SAFETY: `dict` is a CoreFoundation dictionary keyed by `CFString`.
	let raw = unsafe { dict.value(key_ptr.cast()) };
	let ptr = NonNull::new(raw.cast::<CFType>().cast_mut())?;
	Some(unsafe { CFRetained::retain(ptr) })
}

fn cf_dict_i64(dict: &CFDictionary, key: &CFString) -> Option<i64> {
	let val = cf_dict_get_cf_type(dict, key)?;
	let num = val.downcast::<CFNumber>().ok()?;
	num.as_i64()
}

fn cf_dict_string(dict: &CFDictionary, key: &CFString) -> Option<String> {
	let val = cf_dict_get_cf_type(dict, key)?;
	let cf_str = val.downcast::<CFString>().ok()?;
	Some(cf_str.to_string())
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn enumerates_windows_without_panicking() {
		let _trusted = is_accessibility_trusted();
		let windows = enumerate_windows();
		for win in windows {
			assert_eq!(win.kind, ItemKind::Window);
			assert!(!win.title.is_empty());
			assert!(matches!(win.payload, ItemPayload::Window { .. }));
		}
	}
}
