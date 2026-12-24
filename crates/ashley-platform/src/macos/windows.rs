//! macOS window enumeration and Accessibility-based window switching.
//!
//! Combines `CGWindowListCopyWindowInfo` (to discover running GUI processes
//! across all Spaces and read native WindowServer titles when Screen Recording
//! permission is granted) with Accessibility (`AXUIElement`) to filter visible
//! windows, fall back to `AXTitle`, unminimise minimised windows, raise the
//! target window (`AXMain` + `AXRaise`), and bring its owning application
//! frontmost (`AXFrontmost`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::{fmt, thread};

use ashley_core::{IndexRecord, ItemKind, ItemPayload};
use objc2_application_services::{
	AXCopyMultipleAttributeOptions, AXError, AXIsProcessTrusted, AXIsProcessTrustedWithOptions,
	AXUIElement, kAXTrustedCheckOptionPrompt,
};
use objc2_core_foundation::{
	CFArray, CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType,
};
use objc2_core_graphics::{
	CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess, CGWindowID,
	CGWindowListCopyWindowInfo, CGWindowListOption, kCGNullWindowID, kCGWindowLayer, kCGWindowName,
	kCGWindowNumber, kCGWindowOwnerName, kCGWindowOwnerPID,
};

/// Upper bound on concurrent Accessibility worker threads during window enumeration.
const MAX_AX_ENUMERATION_WORKERS: usize = 12;

/// Per-element Accessibility IPC timeout in seconds so a hung application cannot
/// stall enumeration for Apple's 6-second default.
const AX_MESSAGING_TIMEOUT_SECS: f32 = 0.2;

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

/// Returns `true` if the current process holds macOS Screen Recording permission.
pub fn is_screen_recording_granted() -> bool {
	CGPreflightScreenCaptureAccess()
}

/// Checks Screen Recording access and triggers macOS's permission prompt if not yet granted.
pub fn request_screen_recording_permission() -> bool {
	CGRequestScreenCaptureAccess()
}

/// Returns live `CGWindowID`s reported by WindowServer across all layers
/// (excluding Ashley's own process).
///
/// Makes a single WindowServer call (~1–2 ms) with no cross-process
/// Accessibility IPC, suitable for synchronously pruning closed windows if a
/// full AX refresh exceeds its display budget. All window layers are kept so
/// valid `AXDialog` or floating windows are never falsely pruned.
pub fn live_window_ids() -> Option<Vec<u64>> {
	let current_pid = std::process::id();
	let list =
		CGWindowListCopyWindowInfo(CGWindowListOption::ExcludeDesktopElements, kCGNullWindowID)?;

	let key_pid: &CFString = unsafe { kCGWindowOwnerPID };
	let key_number: &CFString = unsafe { kCGWindowNumber };

	let mut ids = Vec::with_capacity(list.count().max(0) as usize);
	for idx in 0..list.count() {
		let Some(dict) = cf_array_element::<CFDictionary>(&list, idx) else {
			continue;
		};
		if cf_dict_i64(&dict, key_pid).and_then(|v| u32::try_from(v).ok()) == Some(current_pid) {
			continue;
		}
		if let Some(window_id) = cf_dict_i64(&dict, key_number).and_then(|v| u32::try_from(v).ok()) {
			ids.push(u64::from(window_id));
		}
	}
	Some(ids)
}

/// Enumerates open user windows across Spaces as [`IndexRecord`] items.
///
/// Uses Accessibility (`AXWindows`) queried concurrently per process when
/// trusted so minimised and off-Space windows are visible and helper windows
/// are filtered by `AXSubrole`. Prefers WindowServer's native `kCGWindowName`
/// (available when Screen Recording permission is granted, matching Mission
/// Control without Chromium accessibility suffixes) and falls back to `AXTitle`,
/// degrading to `CGWindowListCopyWindowInfo` alone when Accessibility is untrusted.
pub fn enumerate_windows() -> Vec<IndexRecord> {
	let current_pid = std::process::id();
	let cg_snapshot = collect_cg_windows(current_pid);

	if is_accessibility_trusted() {
		let mut pid_to_owner: BTreeMap<u32, String> = BTreeMap::new();
		for entry in &cg_snapshot.entries {
			pid_to_owner
				.entry(entry.pid)
				.or_insert_with(|| entry.owner_name.clone());
		}

		let pids: Vec<(u32, String)> = pid_to_owner.into_iter().collect();
		let (out, any_ax_ok) = collect_ax_windows_parallel(&pids, &cg_snapshot.titles);
		if any_ax_ok || pids.is_empty() {
			return out;
		}
	}

	// Fallback when Accessibility is not yet granted: surface CGWindow entries.
	let mut seen = HashSet::new();
	let mut out = Vec::new();
	for entry in cg_snapshot.entries {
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
	let _ = unsafe { app_ax.set_messaging_timeout(AX_MESSAGING_TIMEOUT_SECS) };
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
		let _ = unsafe { win_el.set_messaging_timeout(AX_MESSAGING_TIMEOUT_SECS) };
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

struct CgWindowSnapshot {
	/// Standard desktop windows (`layer == 0`) used to seed process discovery and
	/// the non-AX fallback list.
	entries: Vec<CgWindowInfo>,
	/// Native WindowServer titles across all layers keyed by `CGWindowID`, so
	/// `AXDialog` windows on non-zero layers can still resolve `kCGWindowName`.
	titles: HashMap<u64, String>,
}

fn collect_cg_windows(exclude_pid: u32) -> CgWindowSnapshot {
	let Some(list) =
		CGWindowListCopyWindowInfo(CGWindowListOption::ExcludeDesktopElements, kCGNullWindowID)
	else {
		return CgWindowSnapshot {
			entries: Vec::new(),
			titles: HashMap::new(),
		};
	};

	let key_layer: &CFString = unsafe { kCGWindowLayer };
	let key_pid: &CFString = unsafe { kCGWindowOwnerPID };
	let key_owner: &CFString = unsafe { kCGWindowOwnerName };
	let key_name: &CFString = unsafe { kCGWindowName };
	let key_number: &CFString = unsafe { kCGWindowNumber };

	let mut entries = Vec::new();
	let mut titles = HashMap::new();
	for idx in 0..list.count() {
		let Some(dict) = cf_array_element::<CFDictionary>(&list, idx) else {
			continue;
		};

		let Some(pid) = cf_dict_i64(&dict, key_pid).and_then(|v| u32::try_from(v).ok()) else {
			continue;
		};
		if pid == exclude_pid {
			continue;
		}
		let Some(window_id) = cf_dict_i64(&dict, key_number).and_then(|v| u32::try_from(v).ok()) else {
			continue;
		};
		let window_name = cf_dict_string(&dict, key_name)
			.map(|s| s.trim().to_owned())
			.filter(|s| !s.is_empty());

		if let Some(ref name) = window_name {
			titles
				.entry(u64::from(window_id))
				.or_insert_with(|| name.clone());
		}

		// Keep only standard desktop windows (`layer == 0`) for process seeding and fallback.
		if cf_dict_i64(&dict, key_layer) != Some(0) {
			continue;
		}
		let Some(owner_name) = cf_dict_string(&dict, key_owner) else {
			continue;
		};
		if owner_name.trim().is_empty() {
			continue;
		}

		entries.push(CgWindowInfo {
			window_id,
			pid,
			owner_name,
			window_name,
		});
	}
	CgWindowSnapshot { entries, titles }
}

fn collect_ax_windows_parallel(
	pids: &[(u32, String)],
	cg_titles: &HashMap<u64, String>,
) -> (Vec<IndexRecord>, bool) {
	if pids.is_empty() {
		return (Vec::new(), false);
	}

	let worker_count = pids.len().min(MAX_AX_ENUMERATION_WORKERS);
	if worker_count <= 1 {
		let attrs = AxWindowAttrs::new();
		let mut out = Vec::new();
		let mut any_ok = false;
		for (pid, owner_name) in pids {
			any_ok |= collect_ax_windows_for_pid(*pid, owner_name, &attrs, cg_titles, &mut out);
		}
		return (out, any_ok);
	}

	let next_index = AtomicUsize::new(0);
	let mut chunks: Vec<(usize, Vec<IndexRecord>)> = Vec::with_capacity(pids.len());
	let mut any_ok = false;

	thread::scope(|scope| {
		let mut handles = Vec::with_capacity(worker_count);
		for _ in 0..worker_count {
			let next_index = &next_index;
			handles.push(scope.spawn(move || {
				let attrs = AxWindowAttrs::new();
				let mut local = Vec::new();
				let mut worker_ok = false;
				loop {
					let idx = next_index.fetch_add(1, Ordering::Relaxed);
					let Some((pid, owner_name)) = pids.get(idx) else {
						break;
					};
					let mut records = Vec::new();
					if collect_ax_windows_for_pid(*pid, owner_name, &attrs, cg_titles, &mut records) {
						worker_ok = true;
					}
					if !records.is_empty() {
						local.push((idx, records));
					}
				}
				(local, worker_ok)
			}));
		}

		for handle in handles {
			if let Ok((local, worker_ok)) = handle.join() {
				any_ok |= worker_ok;
				chunks.extend(local);
			}
		}
	});

	// Restore deterministic PID ordering regardless of worker completion order.
	chunks.sort_by_key(|(idx, _)| *idx);
	let out = chunks.into_iter().flat_map(|(_, recs)| recs).collect();
	(out, any_ok)
}

/// Thread-local CoreFoundation attribute keys reused across AX queries on one worker.
struct AxWindowAttrs {
	windows: CFRetained<CFString>,
	subrole: CFRetained<CFString>,
	title: CFRetained<CFString>,
	window_meta: CFRetained<CFArray<CFString>>,
}

impl AxWindowAttrs {
	fn new() -> Self {
		let windows = CFString::from_str("AXWindows");
		let subrole = CFString::from_str("AXSubrole");
		let title = CFString::from_str("AXTitle");
		let window_meta = CFArray::from_objects(&[&*subrole, &*title]);
		Self {
			windows,
			subrole,
			title,
			window_meta,
		}
	}
}

fn collect_ax_windows_for_pid(
	pid: u32,
	owner_name: &str,
	attrs: &AxWindowAttrs,
	cg_titles: &HashMap<u64, String>,
	out: &mut Vec<IndexRecord>,
) -> bool {
	let app_ax = unsafe { AXUIElement::new_application(pid as i32) };
	let _ = unsafe { app_ax.set_messaging_timeout(AX_MESSAGING_TIMEOUT_SECS) };

	let Ok(windows_val) = ax_copy_attribute(&app_ax, &attrs.windows) else {
		return false;
	};
	let Ok(windows_array) = windows_val.downcast::<CFArray>() else {
		return true;
	};

	for idx in 0..windows_array.count() {
		let Some(win_el) = cf_array_element::<AXUIElement>(&windows_array, idx) else {
			continue;
		};
		let _ = unsafe { win_el.set_messaging_timeout(AX_MESSAGING_TIMEOUT_SECS) };

		let (subrole, ax_title) = read_ax_window_meta(&win_el, attrs);

		// Filter out invisible helper windows when subrole metadata is available.
		if let Some(subrole) = subrole
			&& !matches!(subrole.as_str(), "AXStandardWindow" | "AXDialog" | "")
		{
			continue;
		}

		let window_id = ax_window_id(&win_el, pid, idx as u32);
		let Some(title) = resolve_window_title(cg_titles.get(&window_id).map(String::as_str), ax_title)
		else {
			continue;
		};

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

	true
}

/// Prefers WindowServer's `kCGWindowName` over `AXTitle` when non-empty.
///
/// Chromium browsers override `NSWindow.accessibilityTitle` (`AXTitle`) to append
/// status suffixes (such as memory usage alerts and the browser name) for screen
/// readers, whereas `kCGWindowName` preserves the clean `NSWindow.title` shown in
/// Mission Control.
fn resolve_window_title(cg_title: Option<&str>, ax_title: Option<String>) -> Option<String> {
	if let Some(title) = cg_title.map(str::trim).filter(|s| !s.is_empty()) {
		return Some(title.to_owned());
	}
	ax_title
		.map(|s| s.trim().to_owned())
		.filter(|s| !s.is_empty())
}

/// Fetches `(AXSubrole, AXTitle)` in a single batched Accessibility IPC call,
/// falling back to individual attribute reads if a process rejects batching.
fn read_ax_window_meta(
	win_el: &AXUIElement,
	attrs: &AxWindowAttrs,
) -> (Option<String>, Option<String>) {
	let mut raw: *const CFArray = ptr::null();
	let err = unsafe {
		win_el.copy_multiple_attribute_values(
			attrs.window_meta.as_opaque(),
			AXCopyMultipleAttributeOptions::empty(),
			NonNull::from(&mut raw),
		)
	};
	if err == AXError::Success
		&& let Some(non_null) = NonNull::new(raw.cast_mut())
	{
		// SAFETY: `AXUIElementCopyMultipleAttributeValues` follows the CoreFoundation Copy rule.
		let values = unsafe { CFRetained::from_raw(non_null) };
		if values.count() == 2 {
			let subrole = cf_array_element::<CFString>(&values, 0).map(|s| s.to_string());
			let title = cf_array_element::<CFString>(&values, 1).map(|s| s.to_string());
			return (subrole, title);
		}
	}

	let subrole = ax_copy_attribute(win_el, &attrs.subrole)
		.ok()
		.and_then(|v| v.downcast::<CFString>().ok())
		.map(|s| s.to_string());
	let title = ax_copy_attribute(win_el, &attrs.title)
		.ok()
		.and_then(|v| v.downcast::<CFString>().ok())
		.map(|s| s.to_string());
	(subrole, title)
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

	#[test]
	fn live_window_ids_returns_valid_ids() {
		if let Some(ids) = live_window_ids() {
			for id in ids {
				assert!(id <= u64::from(u32::MAX));
			}
		}
	}

	#[test]
	fn prefers_cg_window_name_and_falls_back_to_ax_title() {
		assert_eq!(
			resolve_window_title(
				Some("  (1) 主页 / X  "),
				Some("(1) 主页 / X - 内存用量高 - 802 MB - Brave".to_owned()),
			),
			Some("(1) 主页 / X".to_owned())
		);
		assert_eq!(
			resolve_window_title(Some("   "), Some("  Terminal — zsh  ".to_owned())),
			Some("Terminal — zsh".to_owned())
		);
		assert_eq!(
			resolve_window_title(None, Some("Finder".to_owned())),
			Some("Finder".to_owned())
		);
		assert_eq!(resolve_window_title(None, Some("  ".to_owned())), None);
	}
}
