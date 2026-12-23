//! macOS window enumeration and Accessibility-based window switching.
//!
//! Combines `CGWindowListCopyWindowInfo` (to discover running GUI processes
//! across all Spaces) with Accessibility (`AXUIElement`) to read real window
//! titles without Screen Recording permission, unminimise minimised windows,
//! raise the target window (`AXMain` + `AXRaise`), and bring its owning
//! application frontmost (`AXFrontmost`).

use std::collections::{BTreeMap, HashSet};
use std::{fmt, ptr};

use ashley_core::{IndexRecord, ItemKind, ItemPayload};

use crate::macos::cf::{
	CFRef, CFTypeRef, cf_array_get, cf_array_len, cf_bool_to_rust, cf_dict_get, cf_dict_single,
	cf_number_to_i64, cf_string_from_str, cf_string_to_rust, kCFBooleanFalse, kCFBooleanTrue,
};

type CGWindowID = u32;
type CGWindowListOption = u32;
type AXError = i32;

const K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS: CGWindowListOption = 1 << 4;
const K_CG_NULL_WINDOW_ID: CGWindowID = 0;
const K_AX_ERROR_SUCCESS: AXError = 0;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
	fn CGWindowListCopyWindowInfo(
		option: CGWindowListOption,
		relative_to_window: CGWindowID,
	) -> CFTypeRef;
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
	static kAXTrustedCheckOptionPrompt: CFTypeRef;

	fn AXIsProcessTrusted() -> u8;
	fn AXIsProcessTrustedWithOptions(options: CFTypeRef) -> u8;
	fn AXUIElementCreateApplication(pid: i32) -> CFTypeRef;
	fn AXUIElementCopyAttributeValue(
		element: CFTypeRef,
		attribute: CFTypeRef,
		value: *mut CFTypeRef,
	) -> AXError;
	fn AXUIElementSetAttributeValue(
		element: CFTypeRef,
		attribute: CFTypeRef,
		value: CFTypeRef,
	) -> AXError;
	fn AXUIElementPerformAction(element: CFTypeRef, action: CFTypeRef) -> AXError;

	// Standard macOS Accessibility SPI used by window managers to map an
	// `AXUIElement` window back to its `CGWindowID`.
	fn _AXUIElementGetWindow(element: CFTypeRef, window_id: *mut CGWindowID) -> AXError;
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
	unsafe { AXIsProcessTrusted() != 0 }
}

/// Checks Accessibility trust and asks macOS to display the system prompt if untrusted.
pub fn request_accessibility_permission() -> bool {
	// SAFETY: `kAXTrustedCheckOptionPrompt` and `kCFBooleanTrue` are immutable Apple globals.
	let options = unsafe { cf_dict_single(kAXTrustedCheckOptionPrompt, kCFBooleanTrue) };
	let Some(options) = options else {
		return is_accessibility_trusted();
	};
	unsafe { AXIsProcessTrustedWithOptions(options.as_ptr()) != 0 }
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

	// SAFETY: `AXUIElementCreateApplication` returns an owned `AXUIElementRef` (CFType).
	let app_ax = unsafe { CFRef::from_owned(AXUIElementCreateApplication(pid as i32)) }
		.ok_or(WindowSwitchError::WindowNotFound { window_id, pid })?;

	let windows_attr =
		cf_string_from_str("AXWindows").ok_or(WindowSwitchError::WindowNotFound { window_id, pid })?;
	let mut raw_windows: CFTypeRef = ptr::null();
	let status = unsafe {
		AXUIElementCopyAttributeValue(app_ax.as_ptr(), windows_attr.as_ptr(), &mut raw_windows)
	};
	if status != K_AX_ERROR_SUCCESS {
		return Err(WindowSwitchError::AccessibilityError(status));
	}
	let windows_ref = unsafe { CFRef::from_owned(raw_windows) }
		.ok_or(WindowSwitchError::WindowNotFound { window_id, pid })?;

	let count = unsafe { cf_array_len(windows_ref.as_ptr()) }.unwrap_or(0);
	let mut target_win: Option<CFTypeRef> = None;

	for idx in 0..count {
		let win_ref = unsafe { cf_array_get(windows_ref.as_ptr(), idx) };
		if win_ref.is_null() {
			continue;
		}
		let resolved_id = ax_window_id(win_ref, pid, idx as u32);
		if resolved_id == window_id {
			target_win = Some(win_ref);
			break;
		}
	}

	let win_ref = target_win.ok_or(WindowSwitchError::WindowNotFound { window_id, pid })?;

	// Unminimise if currently in the Dock.
	if let Some(min_attr) = cf_string_from_str("AXMinimized") {
		let mut min_val: CFTypeRef = ptr::null();
		if unsafe { AXUIElementCopyAttributeValue(win_ref, min_attr.as_ptr(), &mut min_val) }
			== K_AX_ERROR_SUCCESS
			&& let Some(owned) = unsafe { CFRef::from_owned(min_val) }
			&& unsafe { cf_bool_to_rust(owned.as_ptr()) } == Some(true)
		{
			unsafe {
				AXUIElementSetAttributeValue(win_ref, min_attr.as_ptr(), kCFBooleanFalse);
			}
		}
	}

	if let Some(main_attr) = cf_string_from_str("AXMain") {
		unsafe {
			AXUIElementSetAttributeValue(win_ref, main_attr.as_ptr(), kCFBooleanTrue);
		}
	}

	if let Some(raise_action) = cf_string_from_str("AXRaise") {
		let err = unsafe { AXUIElementPerformAction(win_ref, raise_action.as_ptr()) };
		if err != K_AX_ERROR_SUCCESS {
			return Err(WindowSwitchError::AccessibilityError(err));
		}
	}

	if let Some(frontmost_attr) = cf_string_from_str("AXFrontmost") {
		unsafe {
			AXUIElementSetAttributeValue(app_ax.as_ptr(), frontmost_attr.as_ptr(), kCFBooleanTrue);
		}
	}

	Ok(())
}

struct CgWindowInfo {
	window_id: CGWindowID,
	pid: u32,
	owner_name: String,
	window_name: Option<String>,
}

fn collect_cg_windows(exclude_pid: u32) -> Vec<CgWindowInfo> {
	let raw = unsafe {
		CGWindowListCopyWindowInfo(
			K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS,
			K_CG_NULL_WINDOW_ID,
		)
	};
	let Some(list) = (unsafe { CFRef::from_owned(raw) }) else {
		return Vec::new();
	};
	let Some(count) = (unsafe { cf_array_len(list.as_ptr()) }) else {
		return Vec::new();
	};

	let key_layer = cf_string_from_str("kCGWindowLayer");
	let key_pid = cf_string_from_str("kCGWindowOwnerPID");
	let key_owner = cf_string_from_str("kCGWindowOwnerName");
	let key_name = cf_string_from_str("kCGWindowName");
	let key_number = cf_string_from_str("kCGWindowNumber");

	let (Some(key_layer), Some(key_pid), Some(key_owner), Some(key_name), Some(key_number)) =
		(key_layer, key_pid, key_owner, key_name, key_number)
	else {
		return Vec::new();
	};

	let mut out = Vec::new();
	for idx in 0..count {
		let dict = unsafe { cf_array_get(list.as_ptr(), idx) };
		if dict.is_null() {
			continue;
		}
		// Keep only standard desktop windows (`layer == 0`).
		let layer = unsafe { cf_number_to_i64(cf_dict_get(dict, key_layer.as_ptr())) };
		if layer != Some(0) {
			continue;
		}
		let Some(pid) = (unsafe { cf_number_to_i64(cf_dict_get(dict, key_pid.as_ptr())) })
			.and_then(|v| u32::try_from(v).ok())
		else {
			continue;
		};
		if pid == exclude_pid {
			continue;
		}
		let Some(window_id) = (unsafe { cf_number_to_i64(cf_dict_get(dict, key_number.as_ptr())) })
			.and_then(|v| u32::try_from(v).ok())
		else {
			continue;
		};
		let Some(owner_name) = (unsafe { cf_string_to_rust(cf_dict_get(dict, key_owner.as_ptr())) })
		else {
			continue;
		};
		if owner_name.trim().is_empty() {
			continue;
		}
		let window_name = unsafe { cf_string_to_rust(cf_dict_get(dict, key_name.as_ptr())) }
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
	let Some(app_ax) = (unsafe { CFRef::from_owned(AXUIElementCreateApplication(pid as i32)) })
	else {
		return;
	};
	let Some(windows_attr) = cf_string_from_str("AXWindows") else {
		return;
	};
	let mut raw_windows: CFTypeRef = ptr::null();
	let err = unsafe {
		AXUIElementCopyAttributeValue(app_ax.as_ptr(), windows_attr.as_ptr(), &mut raw_windows)
	};
	if err != K_AX_ERROR_SUCCESS {
		return;
	}
	let Some(windows_ref) = (unsafe { CFRef::from_owned(raw_windows) }) else {
		return;
	};
	let Some(count) = (unsafe { cf_array_len(windows_ref.as_ptr()) }) else {
		return;
	};

	let title_attr = cf_string_from_str("AXTitle");
	let subrole_attr = cf_string_from_str("AXSubrole");

	for idx in 0..count {
		let win_ref = unsafe { cf_array_get(windows_ref.as_ptr(), idx) };
		if win_ref.is_null() {
			continue;
		}

		// Filter out invisible helper windows when subrole metadata is available.
		if let Some(ref attr) = subrole_attr {
			let mut raw_subrole: CFTypeRef = ptr::null();
			if unsafe { AXUIElementCopyAttributeValue(win_ref, attr.as_ptr(), &mut raw_subrole) }
				== K_AX_ERROR_SUCCESS
				&& let Some(owned) = unsafe { CFRef::from_owned(raw_subrole) }
				&& let Some(subrole) = (unsafe { cf_string_to_rust(owned.as_ptr()) })
				&& !matches!(subrole.as_str(), "AXStandardWindow" | "AXDialog" | "")
			{
				continue;
			}
		}

		let title = title_attr
			.as_ref()
			.and_then(|attr| {
				let mut raw_title: CFTypeRef = ptr::null();
				if unsafe { AXUIElementCopyAttributeValue(win_ref, attr.as_ptr(), &mut raw_title) }
					== K_AX_ERROR_SUCCESS
				{
					let owned = unsafe { CFRef::from_owned(raw_title) }?;
					unsafe { cf_string_to_rust(owned.as_ptr()) }
				} else {
					None
				}
			})
			.map(|s| s.trim().to_owned())
			.filter(|s| !s.is_empty());

		let Some(title) = title else {
			continue;
		};

		let window_id = ax_window_id(win_ref, pid, idx as u32);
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

fn ax_window_id(win_ref: CFTypeRef, pid: u32, fallback_index: u32) -> u64 {
	let mut cg_id: CGWindowID = 0;
	if unsafe { _AXUIElementGetWindow(win_ref, &mut cg_id) } == K_AX_ERROR_SUCCESS && cg_id != 0 {
		u64::from(cg_id)
	} else {
		// Deterministic synthetic ID in the upper 32 bits so it never collides with real CGWindowIDs.
		((u64::from(pid) << 32) | u64::from(fallback_index)).max(1)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn enumerates_windows_without_panicking() {
		let _trusted = is_accessibility_trusted();
		let windows = enumerate_windows();
		// Every returned entry must carry a valid Window payload and non-empty title.
		for win in windows {
			assert_eq!(win.kind, ItemKind::Window);
			assert!(!win.title.is_empty());
			assert!(matches!(win.payload, ItemPayload::Window { .. }));
		}
	}
}
