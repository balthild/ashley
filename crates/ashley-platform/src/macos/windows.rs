//! macOS window enumeration and Accessibility-based window switching.
//!
//! Combines `CGWindowListCopyWindowInfo` (to discover running GUI processes
//! across all Spaces and read native WindowServer titles when Screen Recording
//! permission is granted) with Accessibility (`AXUIElement`) to filter visible
//! windows, fall back to `AXTitle`, unminimise minimised windows, front the
//! target window via SkyLight (`_SLPSSetFrontProcessWithOptions` +
//! `SLPSPostEventRecordTo`, falling back to `AXFrontmost`), and raise it
//! (`AXMain` + `AXRaise`).

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, c_int, c_void};
use std::fmt;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use ashley_core::{IndexRecord, ItemKind, ItemPayload, WindowFocusUpdate, WindowSpace};
use objc2_application_services::{
	AXCopyMultipleAttributeOptions, AXError, AXIsProcessTrusted, AXIsProcessTrustedWithOptions,
	AXUIElement, kAXTrustedCheckOptionPrompt,
};
use objc2_core_foundation::{
	CFArray, CFBoolean, CFData, CFDictionary, CFIndex, CFNumber, CFRange, CFRetained, CFString,
	CFStringBuiltInEncodings, CFType,
};
use objc2_core_graphics::{
	CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess, CGWindowID,
	CGWindowListCopyWindowInfo, CGWindowListCreate, CGWindowListCreateDescriptionFromArray,
	CGWindowListOption, kCGNullWindowID, kCGWindowAlpha, kCGWindowBounds, kCGWindowIsOnscreen,
	kCGWindowLayer, kCGWindowName, kCGWindowNumber, kCGWindowOwnerName, kCGWindowOwnerPID,
};

use crate::macos::apps::inspect_app_bundle;
use crate::{QuickWindowSnapshot, SelfWindow};

/// Upper bound on concurrent Accessibility worker iterations during window enumeration.
const MAX_AX_ENUMERATION_WORKERS: usize = 12;

/// Per-element Accessibility IPC timeout in seconds so a hung application cannot
/// stall enumeration for Apple's 6-second default.
const AX_MESSAGING_TIMEOUT_SECS: f32 = 0.2;

/// Tight per-element Accessibility IPC timeout in seconds used only on the
/// synchronous `Cmd+Tab` mismatch calibration path so a frozen foreground app
/// never stalls blind switching.
const QUICK_SWITCHER_AX_TIMEOUT_SECS: f32 = 0.015;

/// Minimum window width and height (in points) for a layer-0 `CGWindow` entry
/// to be backfilled as a candidate user window before full AX enumeration runs.
const MIN_QUICK_WINDOW_EXTENT: f64 = 50.0;

/// Darwin `QOS_CLASS_USER_INITIATED` identifier for `dispatch_get_global_queue`.
const QOS_CLASS_USER_INITIATED: isize = 0x19;

/// Darwin `PROC_PIDPATHINFO_MAXSIZE` (`4 * MAXPATHLEN`).
const PROC_PIDPATHINFO_MAXSIZE: usize = 4096;

/// FourCharCode `'XPC!'` reported by `GetProcessInformation` for XPC service processes.
const PROCESS_TYPE_XPC: u32 = u32::from_be_bytes(*b"XPC!");

/// SkyLight `_SLPSSetFrontProcessWithOptions` mode marking the switch as user-initiated
/// while fronting only the specified window ID (leaving sibling windows in place).
const SLPS_MODE_USER_GENERATED: u32 = 0x200;

/// Allocation size for SkyLight `SLPSPostEventRecordTo` raw event packets.
/// The declared payload length is `0xf8` bytes; the trailing 8 zeroed bytes keep
/// WindowServer read padding safe.
const SLPS_EVENT_ALLOC_LEN: usize = 0x100;
const SLPS_EVENT_DECLARED_LEN: u32 = 0xf8;
const SLPS_EVENT_TYPE_LEFT_MOUSE_DOWN: u32 = 0x01;
const SLPS_EVENT_TYPE_LEFT_MOUSE_UP: u32 = 0x02;
const SLPS_EVENT_REQUIRED_FLAG: u8 = 0x10;
const SLPS_OFF_CONTENT_COORD: f64 = -1_000_000.0;

const K_CG_EVENT_SOURCE_STATE_COMBINED_SESSION_STATE: i32 = 0;
const K_CG_MOUSE_BUTTON_LEFT: u32 = 0;

/// Carbon Process Serial Number used by `GetProcessForPID`, `GetProcessInformation`,
/// and SkyLight's `_SLPSSetFrontProcessWithOptions` / `SLPSPostEventRecordTo`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct ProcessSerialNumber {
	high_long_of_psn: u32,
	low_long_of_psn: u32,
}

/// 64-bit `ProcessInfoRec` from `<HIServices/Processes.h>` (`#pragma pack(push, 2)`).
#[repr(C, packed(2))]
struct ProcessInfoRec {
	process_info_length: u32,
	process_name: *mut u8,
	process_number: ProcessSerialNumber,
	process_type: u32,
	process_signature: u32,
	process_mode: u32,
	process_location: *mut c_void,
	process_size: u32,
	process_free_mem: u32,
	process_launcher: ProcessSerialNumber,
	process_launch_date: u32,
	process_active_time: u32,
	process_app_ref: *mut c_void,
}

/// SkyLight `SLSCopyWindowsWithOptionsAndTags` option selecting active
/// (non-minimized, non-hidden) windows on the queried Spaces.
const SLS_SPACE_WINDOWS_ACTIVE: u32 = 0x2;
/// SkyLight `SLSCopyWindowsWithOptionsAndTags` option selecting all windows
/// (including minimized and hidden-app windows) associated with the queried Spaces.
const SLS_SPACE_WINDOWS_ALL: u32 = 0x7;
/// SkyLight window tag bit identifying a standard document/user window.
const SLS_WINDOW_TAG_DOCUMENT: i64 = 0x1;
/// SkyLight window attribute bit identifying a window ordered in on its Space.
const SLS_WINDOW_ATTR_ORDERED_IN: i64 = 0x2;
/// SkyLight `SLSCopyManagedDisplaySpaces` type value for a regular Desktop Space.
const SLS_SPACE_TYPE_DESKTOP: i64 = 0;
/// SkyLight `SLSCopyManagedDisplaySpaces` type value for a Fullscreen Space.
const SLS_SPACE_TYPE_FULLSCREEN: i64 = 4;

/// FourCharCode `'coco'` embedded in AppKit's 20-byte AX remote token.
const AX_REMOTE_TOKEN_MAGIC: u32 = u32::from_be_bytes(*b"coco");
/// Upper bound on element IDs scanned per process when resolving an off-Space
/// `AXUIElement` via `_AXUIElementCreateWithRemoteToken`.
const MAX_AX_REMOTE_TOKEN_SCAN: u64 = 1000;
/// Per-process time budget when probing off-Space titles via remote tokens during enumeration.
const AX_REMOTE_TOKEN_ENUM_BUDGET: Duration = Duration::from_millis(50);
/// Per-element IPC timeout during off-Space remote-token title discovery.
const AX_REMOTE_TOKEN_ENUM_TIMEOUT_SECS: f32 = 0.05;
/// Time budget when locating an off-Space window via remote tokens during `focus_window`.
const AX_REMOTE_TOKEN_FOCUS_BUDGET: Duration = Duration::from_millis(150);

type SlpsSetFrontProcessWithOptionsFn =
	unsafe extern "C" fn(*mut ProcessSerialNumber, CGWindowID, u32) -> i32;
type SlpsPostEventRecordToFn = unsafe extern "C" fn(*mut ProcessSerialNumber, *mut u8) -> i32;

type SlsMainConnectionIdFn = unsafe extern "C" fn() -> c_int;
type SlsCopyManagedDisplaySpacesFn = unsafe extern "C" fn(c_int) -> *const CFArray;
type SlsCopyWindowsWithOptionsAndTagsFn =
	unsafe extern "C" fn(c_int, u32, *const CFArray, u32, *mut i64, *mut i64) -> *const CFArray;
type SlsWindowQueryWindowsFn = unsafe extern "C" fn(c_int, *const CFArray, c_int) -> *const CFType;
type SlsWindowQueryResultCopyWindowsFn = unsafe extern "C" fn(*const CFType) -> *const CFType;
type SlsWindowIteratorAdvanceFn = unsafe extern "C" fn(*const CFType) -> bool;
type SlsWindowIteratorGetWindowIdFn = unsafe extern "C" fn(*const CFType) -> CGWindowID;
type SlsWindowIteratorGetPidFn = unsafe extern "C" fn(*const CFType) -> c_int;
type SlsWindowIteratorGetLevelFn = unsafe extern "C" fn(*const CFType) -> c_int;
type SlsWindowIteratorGetAttributesFn = unsafe extern "C" fn(*const CFType) -> i64;
type SlsWindowIteratorGetTagsFn = unsafe extern "C" fn(*const CFType) -> i64;
type SlsWindowIteratorGetParentIdFn = unsafe extern "C" fn(*const CFType) -> CGWindowID;

#[derive(Clone, Copy)]
struct SkyLightFrontingApi {
	set_front_process_with_options: SlpsSetFrontProcessWithOptionsFn,
	post_event_record_to: SlpsPostEventRecordToFn,
}

#[derive(Clone, Copy)]
struct SkyLightSpaceApi {
	main_connection_id: SlsMainConnectionIdFn,
	copy_managed_display_spaces: SlsCopyManagedDisplaySpacesFn,
	copy_windows_with_options_and_tags: SlsCopyWindowsWithOptionsAndTagsFn,
	window_query_windows: SlsWindowQueryWindowsFn,
	window_query_result_copy_windows: SlsWindowQueryResultCopyWindowsFn,
	window_iterator_advance: SlsWindowIteratorAdvanceFn,
	window_iterator_get_window_id: SlsWindowIteratorGetWindowIdFn,
	window_iterator_get_pid: SlsWindowIteratorGetPidFn,
	window_iterator_get_level: SlsWindowIteratorGetLevelFn,
	window_iterator_get_attributes: SlsWindowIteratorGetAttributesFn,
	window_iterator_get_tags: SlsWindowIteratorGetTagsFn,
	window_iterator_get_parent_id: SlsWindowIteratorGetParentIdFn,
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
	// Standard macOS Accessibility SPI used by window managers to map an
	// `AXUIElement` window back to its `CGWindowID`. Not exposed in Apple's
	// public headers, so `objc2-application-services` does not generate it.
	fn _AXUIElementGetWindow(element: &AXUIElement, window_id: *mut CGWindowID) -> AXError;
	// Accessibility SPI used to reconstruct an `AXUIElement` for an off-Space
	// Cocoa window from its 20-byte `(pid, 0, 'coco', element_id)` remote token.
	fn _AXUIElementCreateWithRemoteToken(data: &CFData) -> *const AXUIElement;
	fn GetProcessForPID(pid: c_int, psn: *mut ProcessSerialNumber) -> i32;
	fn GetProcessInformation(psn: *const ProcessSerialNumber, info: *mut ProcessInfoRec) -> i32;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
	fn CGEventSourceButtonState(state_id: i32, button: u32) -> bool;
}

unsafe extern "C" {
	fn proc_pidpath(pid: c_int, buffer: *mut c_void, buffersize: u32) -> c_int;
	fn dispatch_get_global_queue(identifier: isize, flags: usize) -> *const c_void;
	fn dispatch_apply_f(
		iterations: usize,
		queue: *const c_void,
		context: *mut c_void,
		work: extern "C" fn(*mut c_void, usize),
	);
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

/// Returns live `CGWindowID`s reported by WindowServer across all layers.
///
/// Uses `CGWindowListCreate` (raw window IDs with no plist dictionary
/// serialization, ~0.25 ms) and no cross-process Accessibility IPC, suitable for
/// synchronously pruning closed windows while preserving minimized and
/// hidden-app windows across all layers.
pub fn live_window_ids() -> Option<Vec<u64>> {
	cg_window_list_ids()
}

fn cg_window_list_cg_ids() -> Option<Vec<CGWindowID>> {
	let list = CGWindowListCreate(CGWindowListOption::ExcludeDesktopElements, kCGNullWindowID)?;
	let count = list.count().max(0) as usize;
	let mut ids = Vec::with_capacity(count);
	for idx in 0..list.count() {
		// SAFETY: `idx` is within `0..list.count()`. `CGWindowListCreate` packs raw
		// `CGWindowID` integers directly as pointer-sized elements (not CF objects).
		let raw = unsafe { list.value_at_index(idx) };
		if let Ok(wid) = CGWindowID::try_from(raw as usize)
			&& wid != 0
		{
			ids.push(wid);
		}
	}
	Some(ids)
}

fn cg_window_list_ids() -> Option<Vec<u64>> {
	cg_window_list_cg_ids().map(|ids| ids.into_iter().map(u64::from).collect())
}

fn cg_window_descriptions_for_ids(window_ids: &[CGWindowID]) -> Option<CFRetained<CFArray>> {
	if window_ids.is_empty() {
		return None;
	}
	let mut raw_ids: Vec<*const c_void> = window_ids
		.iter()
		.map(|&wid| wid as usize as *const c_void)
		.collect();
	// SAFETY: `raw_ids` holds raw integer `CGWindowID` values cast as pointers,
	// so `call_backs` must be NULL (no CFRetain/CFRelease on elements).
	let id_array = unsafe {
		CFArray::new(
			None,
			raw_ids.as_mut_ptr(),
			raw_ids.len() as CFIndex,
			ptr::null(),
		)
	}?;
	// SAFETY: `id_array` holds raw `CGWindowID` values as required by CoreGraphics.
	unsafe { CGWindowListCreateDescriptionFromArray(Some(id_array.as_opaque())) }
}

/// Returns a fast WindowServer snapshot (< 1 ms on the common path) for
/// synchronous quick-switcher reconciliation (`Cmd+Tab`) before background AX
/// enumeration finishes.
///
/// Fetches all live `CGWindowID`s via `CGWindowListCreate` (no plist
/// serialization) and inspects only on-screen windows via
/// `CGWindowListCopyWindowInfo(ExcludeDesktopElements | OptionOnScreenOnly)` to
/// locate the topmost `layer == 0` window and backfill on-screen
/// `uncached_mru_window_ids`. Restricting `uncached_mru_window_ids` backfill to
/// on-screen windows ensures ordered-out background windows (for example, IM
/// apps closed to the menu bar) and off-Space windows never flash into the list
/// before full AX enumeration completes; `CGWindowListCreateDescriptionFromArray`
/// is queried only if a freshly probed `focus_update` window is absent from the
/// on-screen list.
///
/// Runs zero Accessibility IPC on the common case where the topmost on-screen
/// window already matches `tracked_focused_window_id`; on a mismatch (for example,
/// a brand-new window opened milliseconds before `Cmd+Tab`, a modal sheet, or
/// Finder Desktop), performs a single 15 ms-capped `AXFocusedWindow` probe on
/// `frontmost_pid` to calibrate focus accurately.
///
/// `candidate_windows` is restricted strictly to verified user windows (the
/// confirmed focused window, any `uncached_mru_window_ids` already verified by
/// `WindowFocusTracker`, and allowlisted `self_windows`) so unverified layer-0
/// XPC/view-service helper windows (such as `CursorUIViewService`,
/// `LocalAuthenticationRemoteService`, or System Settings extension surfaces)
/// never flash into the launcher list before full AX enumeration completes.
pub fn quick_window_snapshot(
	frontmost_pid: Option<u32>,
	frontmost_is_finder: bool,
	tracked_focused_window_id: Option<u64>,
	uncached_mru_window_ids: &[u64],
	self_windows: &[SelfWindow],
	focused_self_window_id: Option<u64>,
) -> Option<QuickWindowSnapshot> {
	let current_pid = std::process::id();
	let mut live_window_ids = cg_window_list_ids()?;
	let onscreen_list = CGWindowListCopyWindowInfo(
		CGWindowListOption::ExcludeDesktopElements | CGWindowListOption::OptionOnScreenOnly,
		kCGNullWindowID,
	)?;

	let key_layer: &CFString = unsafe { kCGWindowLayer };
	let key_pid: &CFString = unsafe { kCGWindowOwnerPID };
	let key_owner: &CFString = unsafe { kCGWindowOwnerName };
	let key_name: &CFString = unsafe { kCGWindowName };
	let key_number: &CFString = unsafe { kCGWindowNumber };
	let key_alpha: &CFString = unsafe { kCGWindowAlpha };
	let key_onscreen: &CFString = unsafe { kCGWindowIsOnscreen };
	let key_bounds: &CFString = unsafe { kCGWindowBounds };

	let mut first_onscreen_layer0: Option<(u64, u32)> = None;
	let mut self_owner_name: Option<String> = None;
	let need_self_owner = !self_windows.is_empty();

	for idx in 0..onscreen_list.count() {
		if first_onscreen_layer0.is_some() && (!need_self_owner || self_owner_name.is_some()) {
			break;
		}
		let Some(dict) = cf_array_element::<CFDictionary>(&onscreen_list, idx) else {
			continue;
		};
		let Some(pid) = cf_dict_i64(&dict, key_pid).and_then(|v| u32::try_from(v).ok()) else {
			continue;
		};

		if pid == current_pid {
			if need_self_owner
				&& self_owner_name.is_none()
				&& let Some(owner) = cf_dict_string(&dict, key_owner)
				&& !owner.trim().is_empty()
			{
				self_owner_name = Some(owner);
			}
			continue;
		}

		if first_onscreen_layer0.is_none()
			&& cf_dict_i64(&dict, key_layer) == Some(0)
			&& cf_dict_bool(&dict, key_onscreen) == Some(true)
			&& !cf_dict_f64(&dict, key_alpha).is_some_and(|alpha| alpha <= 0.0)
			&& !cf_dict_bounds_size(&dict, key_bounds)
				.is_some_and(|(w, h)| w < MIN_QUICK_WINDOW_EXTENT || h < MIN_QUICK_WINDOW_EXTENT)
			&& cf_dict_string(&dict, key_owner)
				.map(|s| s.trim().to_owned())
				.filter(|s| !s.is_empty())
				.is_some_and(|owner| !is_system_ui_owner(&owner))
			&& let Some(wid) = cf_dict_i64(&dict, key_number)
				.and_then(|v| u32::try_from(v).ok())
				.map(u64::from)
		{
			first_onscreen_layer0 = Some((wid, pid));
		}
	}

	let frontmost_cg_top = match (frontmost_pid, first_onscreen_layer0) {
		(Some(fpid), Some((wid, pid))) if fpid != 0 && fpid != current_pid && pid == fpid => Some(wid),
		_ => None,
	};

	let mut probed_title: Option<(u64, String)> = None;
	let focus_update = match frontmost_pid {
		Some(pid) if pid == current_pid => match focused_self_window_id.filter(|&id| id != 0) {
			Some(wid) => WindowFocusUpdate::Window(wid),
			None => WindowFocusUpdate::None,
		},
		None | Some(0) => WindowFocusUpdate::Unchanged,
		Some(fpid) => {
			if frontmost_cg_top.is_some() && frontmost_cg_top == tracked_focused_window_id {
				// Fast path: WindowServer agrees with tracked focus (zero AX IPC).
				WindowFocusUpdate::Unchanged
			} else if frontmost_cg_top.is_none()
				&& tracked_focused_window_id.is_none()
				&& frontmost_is_finder
			{
				WindowFocusUpdate::Unchanged
			} else if is_accessibility_trusted() {
				match probe_focused_ax_window_id(fpid, QUICK_SWITCHER_AX_TIMEOUT_SECS, Some(&onscreen_list))
				{
					AxFocusProbe::Resolved(Some((wid, title))) => {
						if let Some(title) = title {
							probed_title = Some((wid, title));
						}
						WindowFocusUpdate::Window(wid)
					}
					AxFocusProbe::Resolved(None) => WindowFocusUpdate::None,
					AxFocusProbe::TimedOut => match frontmost_cg_top {
						Some(tid) if !frontmost_is_finder => WindowFocusUpdate::Window(tid),
						_ => WindowFocusUpdate::Unchanged,
					},
				}
			} else {
				match frontmost_cg_top {
					Some(tid) if !frontmost_is_finder || tracked_focused_window_id.is_some() => {
						WindowFocusUpdate::Window(tid)
					}
					None => WindowFocusUpdate::None,
					_ => WindowFocusUpdate::Unchanged,
				}
			}
		}
	};

	// Build candidate records exclusively for verified user windows so unverified
	// layer-0 XPC/view-service helpers never enter the list before AX finishes.
	let self_window_ids: HashSet<u64> = self_windows
		.iter()
		.map(|win| win.window_id)
		.filter(|&id| id != 0)
		.collect();
	let mut needed_external_ids: Vec<u64> = Vec::new();
	let mut seen_candidate_ids: HashSet<u64> = HashSet::new();

	let focused_external_id = match focus_update {
		WindowFocusUpdate::Window(wid) if wid != 0 && !self_window_ids.contains(&wid) => Some(wid),
		_ => None,
	};
	let mut enqueue_external = |wid: u64| {
		if wid != 0 && !self_window_ids.contains(&wid) && seen_candidate_ids.insert(wid) {
			needed_external_ids.push(wid);
		}
	};
	if let Some(wid) = focused_external_id {
		enqueue_external(wid);
	}
	for &wid in uncached_mru_window_ids {
		enqueue_external(wid);
	}

	let mut external_meta: HashMap<u64, (u32, String, Option<String>)> = HashMap::new();
	if !needed_external_ids.is_empty() {
		let mut remaining: HashSet<u64> = needed_external_ids.iter().copied().collect();
		extract_window_meta_from_array(
			&onscreen_list,
			current_pid,
			&mut remaining,
			&mut external_meta,
			key_pid,
			key_number,
			key_layer,
			key_alpha,
			key_owner,
			key_name,
		);
		// Only fall back to off-screen `CGWindowListCreateDescriptionFromArray` for
		// the live probed focused window. Leaving off-screen `uncached_mru_window_ids`
		// un-backfilled prevents ordered-out (closed-to-tray) and off-Space windows
		// from briefly flashing before `enumerate_windows` completes.
		if let Some(focused_wid) = focused_external_id
			&& remaining.contains(&focused_wid)
			&& let Ok(cg_wid) = CGWindowID::try_from(focused_wid)
			&& let Some(desc_list) = cg_window_descriptions_for_ids(&[cg_wid])
		{
			let mut focused_only = HashSet::from([focused_wid]);
			extract_window_meta_from_array(
				&desc_list,
				current_pid,
				&mut focused_only,
				&mut external_meta,
				key_pid,
				key_number,
				key_layer,
				key_alpha,
				key_owner,
				key_name,
			);
		}
	}

	let mut candidate_windows = Vec::with_capacity(needed_external_ids.len() + self_windows.len());
	for wid in needed_external_ids {
		let Some((pid, owner_name, cg_name)) = external_meta.get(&wid) else {
			continue;
		};
		let ax_title = probed_title
			.as_ref()
			.filter(|(probed_id, _)| *probed_id == wid)
			.map(|(_, title)| title.clone());
		let title =
			resolve_window_title(cg_name.as_deref(), ax_title).unwrap_or_else(|| owner_name.clone());
		let aliases = build_window_aliases(&title, owner_name, &[]);
		candidate_windows.push(IndexRecord {
			id: format!("win:{wid}"),
			kind: ItemKind::Window,
			title,
			subtitle: Some(owner_name.clone()),
			aliases,
			icon_key: format!("pid:{pid}"),
			payload: ItemPayload::Window {
				window_id: wid,
				app_name: owner_name.clone(),
				pid: *pid,
				space: None,
			},
		});
	}

	let owner_for_self = self_owner_name.unwrap_or_else(|| "Ashley".to_owned());
	for win in self_windows {
		if win.window_id == 0 {
			continue;
		}
		live_window_ids.push(win.window_id);
		if seen_candidate_ids.insert(win.window_id) {
			let title = resolve_window_title(Some(win.title.as_str()), None)
				.unwrap_or_else(|| owner_for_self.clone());
			let aliases = build_window_aliases(&title, &owner_for_self, &[]);
			candidate_windows.push(IndexRecord {
				id: format!("win:{}", win.window_id),
				kind: ItemKind::Window,
				title,
				subtitle: Some(owner_for_self.clone()),
				aliases,
				icon_key: format!("pid:{current_pid}"),
				payload: ItemPayload::Window {
					window_id: win.window_id,
					app_name: owner_for_self.clone(),
					pid: current_pid,
					space: None,
				},
			});
		}
	}

	Some(QuickWindowSnapshot {
		live_window_ids,
		candidate_windows,
		focus_update,
		active_space_ids: collect_active_space_ids(),
	})
}

#[allow(clippy::too_many_arguments)]
fn extract_window_meta_from_array(
	list: &CFArray,
	current_pid: u32,
	remaining: &mut HashSet<u64>,
	out: &mut HashMap<u64, (u32, String, Option<String>)>,
	key_pid: &CFString,
	key_number: &CFString,
	key_layer: &CFString,
	key_alpha: &CFString,
	key_owner: &CFString,
	key_name: &CFString,
) {
	for idx in 0..list.count() {
		if remaining.is_empty() {
			break;
		}
		let Some(dict) = cf_array_element::<CFDictionary>(list, idx) else {
			continue;
		};
		let Some(wid) = cf_dict_i64(&dict, key_number)
			.and_then(|v| u32::try_from(v).ok())
			.map(u64::from)
		else {
			continue;
		};
		if !remaining.remove(&wid) {
			continue;
		}
		// Match `enumerate_windows`: never backfill non-layer-0 modal/floating
		// panels or transparent phantom windows into quick-switcher candidates.
		let props = CgWindowProps {
			layer: cf_dict_i64(&dict, key_layer),
			alpha: cf_dict_f64(&dict, key_alpha),
		};
		if is_phantom_or_floating_cg_window(Some(props)) {
			continue;
		}
		let Some(pid) = cf_dict_i64(&dict, key_pid).and_then(|v| u32::try_from(v).ok()) else {
			continue;
		};
		if pid == current_pid {
			continue;
		}
		let Some(owner_name) = cf_dict_string(&dict, key_owner)
			.map(|s| s.trim().to_owned())
			.filter(|s| !s.is_empty())
		else {
			continue;
		};
		let cg_name = cf_dict_string(&dict, key_name)
			.map(|s| s.trim().to_owned())
			.filter(|s| !s.is_empty());
		out.insert(wid, (pid, owner_name, cg_name));
	}
}

fn is_system_ui_owner(owner_name: &str) -> bool {
	matches!(
		owner_name,
		"Window Server"
			| "WindowManager"
			| "Dock"
			| "Control Center"
			| "Notification Center"
			| "Spotlight"
	)
}

fn is_excluded_helper_process(pid: u32, owner_name: &str) -> bool {
	if is_system_ui_owner(owner_name) {
		return true;
	}

	// Process type is immutable for a PID's lifetime; key cache entries by
	// `(owner_name, excluded)` so macOS PID reuse never inherits a stale verdict.
	static XPC_PROCESS_CACHE: OnceLock<Mutex<HashMap<u32, (String, bool)>>> = OnceLock::new();
	let cache = XPC_PROCESS_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
	if let Ok(guard) = cache.lock()
		&& let Some((cached_owner, excluded)) = guard.get(&pid)
		&& cached_owner == owner_name
	{
		return *excluded;
	}

	let excluded = classify_process_as_excluded_helper(pid);
	if let Ok(mut guard) = cache.lock() {
		if guard.len() >= 1024 {
			guard.clear();
		}
		guard.insert(pid, (owner_name.to_owned(), excluded));
	}
	excluded
}

fn classify_process_as_excluded_helper(pid: u32) -> bool {
	let Ok(pid_i32) = c_int::try_from(pid) else {
		return false;
	};
	let mut psn = ProcessSerialNumber::default();
	if unsafe { GetProcessForPID(pid_i32, &mut psn) } == 0 {
		let mut info = ProcessInfoRec {
			process_info_length: std::mem::size_of::<ProcessInfoRec>() as u32,
			process_name: ptr::null_mut(),
			process_number: ProcessSerialNumber::default(),
			process_type: 0,
			process_signature: 0,
			process_mode: 0,
			process_location: ptr::null_mut(),
			process_size: 0,
			process_free_mem: 0,
			process_launcher: ProcessSerialNumber::default(),
			process_launch_date: 0,
			process_active_time: 0,
			process_app_ref: ptr::null_mut(),
		};
		if unsafe { GetProcessInformation(&psn, &mut info) } == 0 {
			let process_type = info.process_type;
			if process_type == PROCESS_TYPE_XPC {
				return !is_user_facing_xpc_exception(pid);
			}
			return false;
		}
	}

	if let Some(exec_path) = process_executable_path(pid) {
		let path_str = exec_path.to_string_lossy();
		if (path_str.contains(".xpc/") || path_str.contains(".appex/"))
			&& !is_user_facing_xpc_path(&exec_path)
		{
			return true;
		}
	}
	false
}

fn is_user_facing_xpc_exception(pid: u32) -> bool {
	process_executable_path(pid).is_some_and(|path| is_user_facing_xpc_path(&path))
}

fn is_user_facing_xpc_path(path: &Path) -> bool {
	let path_str = path.to_string_lossy();
	if path_str.contains("/Passwords.app/") {
		return true;
	}
	path
		.file_name()
		.and_then(|name| name.to_str())
		.is_some_and(|name| name.starts_with("qemu-system"))
}

fn skylight_fronting_api() -> Option<SkyLightFrontingApi> {
	static API: OnceLock<Option<SkyLightFrontingApi>> = OnceLock::new();
	*API.get_or_init(|| unsafe {
		let handle = libc::dlopen(
			c"/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight".as_ptr(),
			libc::RTLD_LAZY,
		);
		if handle.is_null() {
			return None;
		}
		let set_front_sym = libc::dlsym(handle, c"_SLPSSetFrontProcessWithOptions".as_ptr());
		let post_event_sym = libc::dlsym(handle, c"SLPSPostEventRecordTo".as_ptr());
		if set_front_sym.is_null() || post_event_sym.is_null() {
			return None;
		}
		Some(SkyLightFrontingApi {
			set_front_process_with_options: std::mem::transmute::<
				*mut c_void,
				SlpsSetFrontProcessWithOptionsFn,
			>(set_front_sym),
			post_event_record_to: std::mem::transmute::<*mut c_void, SlpsPostEventRecordToFn>(
				post_event_sym,
			),
		})
	})
}

/// Builds the paired synthetic mouse-down and mouse-up SkyLight event records
/// required after `_SLPSSetFrontProcessWithOptions(..., 0x200)` so AppKit
/// promotes `window_id` to `keyWindow` without raising sibling windows.
fn build_make_key_window_event_pair(
	window_id: CGWindowID,
	left_mouse_down: bool,
) -> ([u8; SLPS_EVENT_ALLOC_LEN], [u8; SLPS_EVENT_ALLOC_LEN]) {
	let mut down = [0u8; SLPS_EVENT_ALLOC_LEN];
	down[0x04..0x08].copy_from_slice(&SLPS_EVENT_DECLARED_LEN.to_ne_bytes());
	down[0x08..0x0c].copy_from_slice(&SLPS_EVENT_TYPE_LEFT_MOUSE_DOWN.to_ne_bytes());

	// Keep both global (0x10) and window-relative (0x20) coordinates at a finite
	// off-content point so clients neither treat (0, 0) as a screen-origin click
	// nor sanitize NaN into window content or hit frame resize borders.
	let coord = SLPS_OFF_CONTENT_COORD.to_ne_bytes();
	down[0x10..0x18].copy_from_slice(&coord);
	down[0x18..0x20].copy_from_slice(&coord);
	down[0x20..0x28].copy_from_slice(&coord);
	down[0x28..0x30].copy_from_slice(&coord);

	down[0x3a] = SLPS_EVENT_REQUIRED_FLAG;
	down[0x3c..0x40].copy_from_slice(&window_id.to_ne_bytes());

	// Preserve the live left-button bit in CGEvent field 108 (offset 0xc4) so
	// switching windows during a file drag does not cancel the drag gesture.
	if left_mouse_down {
		down[0xc4..0xc8].copy_from_slice(&1u32.to_ne_bytes());
	}

	let mut up = down;
	up[0x08..0x0c].copy_from_slice(&SLPS_EVENT_TYPE_LEFT_MOUSE_UP.to_ne_bytes());
	(down, up)
}

/// Attempts to front `pid` targeting only `window_id` via SkyLight's
/// `_SLPSSetFrontProcessWithOptions` paired with `SLPSPostEventRecordTo`
/// (`makeKeyWindow`), avoiding raising sibling windows of the same application
/// while still promoting the target window to AppKit's key-window state.
fn front_single_window(pid: u32, window_id: u64) -> bool {
	let Ok(pid_i32) = c_int::try_from(pid) else {
		return false;
	};
	let Ok(cg_wid) = CGWindowID::try_from(window_id) else {
		return false;
	};
	if cg_wid == 0 {
		return false;
	}
	let Some(api) = skylight_fronting_api() else {
		return false;
	};
	let mut psn = ProcessSerialNumber::default();
	if unsafe { GetProcessForPID(pid_i32, &mut psn) } != 0 {
		return false;
	}
	if unsafe { (api.set_front_process_with_options)(&mut psn, cg_wid, SLPS_MODE_USER_GENERATED) }
		!= 0
	{
		return false;
	}

	let left_mouse_down = unsafe {
		CGEventSourceButtonState(
			K_CG_EVENT_SOURCE_STATE_COMBINED_SESSION_STATE,
			K_CG_MOUSE_BUTTON_LEFT,
		)
	};
	let (mut down, mut up) = build_make_key_window_event_pair(cg_wid, left_mouse_down);

	// Always post the matching up event after a down event so apps such as SDL
	// never get stuck waiting for a pending focus-click release.
	let down_err = unsafe { (api.post_event_record_to)(&mut psn, down.as_mut_ptr()) };
	let up_err = unsafe { (api.post_event_record_to)(&mut psn, up.as_mut_ptr()) };
	down_err == 0 && up_err == 0
}

fn skylight_space_api() -> Option<SkyLightSpaceApi> {
	static API: OnceLock<Option<SkyLightSpaceApi>> = OnceLock::new();
	*API.get_or_init(|| unsafe {
		let handle = libc::dlopen(
			c"/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight".as_ptr(),
			libc::RTLD_LAZY,
		);
		if handle.is_null() {
			return None;
		}
		macro_rules! load_sym {
			($name:literal, $ty:ty) => {{
				let sym = libc::dlsym(handle, $name.as_ptr());
				if sym.is_null() {
					return None;
				}
				std::mem::transmute::<*mut c_void, $ty>(sym)
			}};
		}
		Some(SkyLightSpaceApi {
			main_connection_id: load_sym!(c"SLSMainConnectionID", SlsMainConnectionIdFn),
			copy_managed_display_spaces: load_sym!(
				c"SLSCopyManagedDisplaySpaces",
				SlsCopyManagedDisplaySpacesFn
			),
			copy_windows_with_options_and_tags: load_sym!(
				c"SLSCopyWindowsWithOptionsAndTags",
				SlsCopyWindowsWithOptionsAndTagsFn
			),
			window_query_windows: load_sym!(c"SLSWindowQueryWindows", SlsWindowQueryWindowsFn),
			window_query_result_copy_windows: load_sym!(
				c"SLSWindowQueryResultCopyWindows",
				SlsWindowQueryResultCopyWindowsFn
			),
			window_iterator_advance: load_sym!(c"SLSWindowIteratorAdvance", SlsWindowIteratorAdvanceFn),
			window_iterator_get_window_id: load_sym!(
				c"SLSWindowIteratorGetWindowID",
				SlsWindowIteratorGetWindowIdFn
			),
			window_iterator_get_pid: load_sym!(c"SLSWindowIteratorGetPID", SlsWindowIteratorGetPidFn),
			window_iterator_get_level: load_sym!(
				c"SLSWindowIteratorGetLevel",
				SlsWindowIteratorGetLevelFn
			),
			window_iterator_get_attributes: load_sym!(
				c"SLSWindowIteratorGetAttributes",
				SlsWindowIteratorGetAttributesFn
			),
			window_iterator_get_tags: load_sym!(c"SLSWindowIteratorGetTags", SlsWindowIteratorGetTagsFn),
			window_iterator_get_parent_id: load_sym!(
				c"SLSWindowIteratorGetParentID",
				SlsWindowIteratorGetParentIdFn
			),
		})
	})
}

#[derive(Debug, Clone)]
struct SpaceDescriptor {
	id: u64,
	order: u32,
	is_current: bool,
	is_fullscreen: bool,
	label: String,
}

#[derive(Debug, Clone)]
struct SpaceTopology {
	spaces: Vec<SpaceDescriptor>,
	by_id: HashMap<u64, usize>,
	/// Maps each `CGWindowID` to all managed Space IDs containing it in Mission Control order.
	window_spaces: HashMap<u64, Vec<u64>>,
}

impl SpaceTopology {
	fn space_for_window(&self, window_id: u64) -> Option<WindowSpace> {
		let space_ids = self.window_spaces.get(&window_id)?;
		if space_ids.is_empty() {
			return None;
		}
		// Sticky ("All Desktops") windows reside on multiple Spaces including an
		// active Space; leave `space: None` so they stay pinned to the current
		// desktop even across immediate fast-snapshot Space transitions.
		let active_space = space_ids.iter().find_map(|id| {
			self
				.by_id
				.get(id)
				.map(|&idx| &self.spaces[idx])
				.filter(|desc| desc.is_current)
		});
		if let Some(active) = active_space {
			if space_ids.len() > 1 {
				return None;
			}
			return Some(WindowSpace {
				id: active.id,
				label: active.label.clone(),
				order: active.order,
				is_current: true,
			});
		}

		let first = space_ids
			.iter()
			.find_map(|id| self.by_id.get(id).map(|&idx| &self.spaces[idx]))?;
		Some(WindowSpace {
			id: first.id,
			label: first.label.clone(),
			order: first.order,
			is_current: false,
		})
	}

	fn other_space_ids(&self) -> Vec<u64> {
		self
			.spaces
			.iter()
			.filter(|desc| !desc.is_current)
			.map(|desc| desc.id)
			.collect()
	}

	fn is_fullscreen_space(&self, space_id: u64) -> bool {
		self
			.by_id
			.get(&space_id)
			.is_some_and(|&idx| self.spaces[idx].is_fullscreen)
	}
}

fn cf_number_u64_array(values: &[u64]) -> CFRetained<CFArray<CFNumber>> {
	let nums: Vec<CFRetained<CFNumber>> = values
		.iter()
		.map(|&v| CFNumber::new_i64(v as i64))
		.collect();
	let refs: Vec<&CFNumber> = nums.iter().map(|n| &**n).collect();
	CFArray::from_objects(&refs)
}

fn extract_space_id(
	dict: &CFDictionary,
	key_id64: &CFString,
	key_managed_id: &CFString,
) -> Option<u64> {
	cf_dict_i64(dict, key_id64)
		.or_else(|| cf_dict_i64(dict, key_managed_id))
		.and_then(|v| u64::try_from(v).ok())
		.filter(|&id| id != 0)
}

fn collect_active_space_ids() -> Vec<u64> {
	let Some(api) = skylight_space_api() else {
		return Vec::new();
	};
	let cid = unsafe { (api.main_connection_id)() };
	let raw = unsafe { (api.copy_managed_display_spaces)(cid) };
	let Some(non_null) = NonNull::new(raw.cast_mut()) else {
		return Vec::new();
	};
	let displays = unsafe { CFRetained::from_raw(non_null) };

	let key_current = CFString::from_str("Current Space");
	let key_id64 = CFString::from_str("id64");
	let key_managed_id = CFString::from_str("ManagedSpaceID");
	let mut active_ids = Vec::new();

	for idx in 0..displays.count() {
		let Some(display_dict) = cf_array_element::<CFDictionary>(&displays, idx) else {
			continue;
		};
		let Some(current_val) = cf_dict_get_cf_type(&display_dict, &key_current) else {
			continue;
		};
		let Ok(current_dict) = current_val.downcast::<CFDictionary>() else {
			continue;
		};
		if let Some(id) = extract_space_id(&current_dict, &key_id64, &key_managed_id)
			&& !active_ids.contains(&id)
		{
			active_ids.push(id);
		}
	}
	active_ids
}

fn collect_space_topology() -> Option<SpaceTopology> {
	let api = skylight_space_api()?;
	let cid = unsafe { (api.main_connection_id)() };
	let raw = unsafe { (api.copy_managed_display_spaces)(cid) };
	let non_null = NonNull::new(raw.cast_mut())?;
	let displays = unsafe { CFRetained::from_raw(non_null) };

	let key_current = CFString::from_str("Current Space");
	let key_spaces = CFString::from_str("Spaces");
	let key_id64 = CFString::from_str("id64");
	let key_managed_id = CFString::from_str("ManagedSpaceID");
	let key_type = CFString::from_str("type");

	let mut active_space_ids: HashSet<u64> = HashSet::new();
	let mut spaces: Vec<SpaceDescriptor> = Vec::new();
	let mut by_id: HashMap<u64, usize> = HashMap::new();
	let mut desktop_number: u32 = 0;

	for d_idx in 0..displays.count() {
		let Some(display_dict) = cf_array_element::<CFDictionary>(&displays, d_idx) else {
			continue;
		};
		if let Some(current_val) = cf_dict_get_cf_type(&display_dict, &key_current)
			&& let Ok(current_dict) = current_val.downcast::<CFDictionary>()
			&& let Some(active_id) = extract_space_id(&current_dict, &key_id64, &key_managed_id)
		{
			active_space_ids.insert(active_id);
		}
		let Some(spaces_val) = cf_dict_get_cf_type(&display_dict, &key_spaces) else {
			continue;
		};
		let Ok(spaces_array) = spaces_val.downcast::<CFArray>() else {
			continue;
		};
		for s_idx in 0..spaces_array.count() {
			let Some(space_dict) = cf_array_element::<CFDictionary>(&spaces_array, s_idx) else {
				continue;
			};
			let Some(id) = extract_space_id(&space_dict, &key_id64, &key_managed_id) else {
				continue;
			};
			if by_id.contains_key(&id) {
				continue;
			}
			let space_type = cf_dict_i64(&space_dict, &key_type).unwrap_or(SLS_SPACE_TYPE_DESKTOP);
			let (is_fullscreen, label) = match space_type {
				SLS_SPACE_TYPE_DESKTOP => {
					desktop_number += 1;
					(false, format!("Desktop {desktop_number}"))
				}
				SLS_SPACE_TYPE_FULLSCREEN => (true, "Fullscreen".to_owned()),
				_ => continue,
			};
			let order = spaces.len() as u32;
			by_id.insert(id, spaces.len());
			spaces.push(SpaceDescriptor {
				id,
				order,
				is_current: false,
				is_fullscreen,
				label,
			});
		}
	}

	if spaces.is_empty() {
		return None;
	}

	for desc in &mut spaces {
		desc.is_current = active_space_ids.contains(&desc.id);
	}

	let mut window_spaces: HashMap<u64, Vec<u64>> = HashMap::new();
	for desc in &spaces {
		let space_arr = cf_number_u64_array(&[desc.id]);
		let mut set_tags: i64 = 0;
		let mut clear_tags: i64 = 0;
		let raw_wids = unsafe {
			(api.copy_windows_with_options_and_tags)(
				cid,
				0,
				space_arr.as_opaque(),
				SLS_SPACE_WINDOWS_ALL,
				&mut set_tags,
				&mut clear_tags,
			)
		};
		let Some(wids_ptr) = NonNull::new(raw_wids.cast_mut()) else {
			continue;
		};
		let wids = unsafe { CFRetained::from_raw(wids_ptr) };
		for idx in 0..wids.count() {
			let Some(num) = cf_array_element::<CFNumber>(&wids, idx) else {
				continue;
			};
			if let Some(wid) = num
				.as_i64()
				.and_then(|v| u32::try_from(v).ok())
				.map(u64::from)
				&& wid != 0
			{
				let list = window_spaces.entry(wid).or_default();
				if !list.contains(&desc.id) {
					list.push(desc.id);
				}
			}
		}
	}

	Some(SpaceTopology {
		spaces,
		by_id,
		window_spaces,
	})
}

/// Applies Space placement metadata to enumerated window records and refines
/// Fullscreen Space labels from their owning application names (matching macOS
/// Mission Control, including `"App A & App B"` for Split View).
fn apply_space_metadata(records: &mut [IndexRecord], topology: Option<&SpaceTopology>) {
	let Some(topology) = topology else {
		return;
	};

	let mut fullscreen_apps: HashMap<u64, Vec<String>> = HashMap::new();
	for record in records.iter_mut() {
		let ItemPayload::Window {
			window_id,
			app_name,
			space,
			..
		} = &mut record.payload
		else {
			continue;
		};
		let resolved = topology.space_for_window(*window_id);
		if let Some(ws) = &resolved
			&& topology.is_fullscreen_space(ws.id)
		{
			let apps = fullscreen_apps.entry(ws.id).or_default();
			if !app_name.is_empty()
				&& !apps
					.iter()
					.any(|existing| existing.eq_ignore_ascii_case(app_name))
			{
				apps.push(app_name.clone());
			}
		}
		*space = resolved;
	}

	if fullscreen_apps.is_empty() {
		return;
	}

	for record in records.iter_mut() {
		let ItemPayload::Window {
			space: Some(ws), ..
		} = &mut record.payload
		else {
			continue;
		};
		if let Some(apps) = fullscreen_apps.get(&ws.id)
			&& !apps.is_empty()
		{
			ws.label = apps.join(" & ");
		}
	}
}

/// Builds the 20-byte AppKit Accessibility remote token `(pid, 0, 'coco', element_id)`.
fn build_ax_remote_token(pid: u32, element_id: u64) -> [u8; 20] {
	let mut buf = [0u8; 20];
	buf[0..4].copy_from_slice(&(pid as i32).to_ne_bytes());
	buf[4..8].copy_from_slice(&0i32.to_ne_bytes());
	buf[8..12].copy_from_slice(&AX_REMOTE_TOKEN_MAGIC.to_ne_bytes());
	buf[12..20].copy_from_slice(&element_id.to_ne_bytes());
	buf
}

fn ax_element_from_remote_token(pid: u32, element_id: u64) -> Option<CFRetained<AXUIElement>> {
	let bytes = build_ax_remote_token(pid, element_id);
	let data = CFData::from_bytes(&bytes);
	let raw = unsafe { _AXUIElementCreateWithRemoteToken(&data) };
	let non_null = NonNull::new(raw.cast_mut())?;
	Some(unsafe { CFRetained::from_raw(non_null) })
}

/// Cached `(pid, window_id) -> remote element_id` entries so repeated lookups
/// and `focus_window` calls for off-Space windows skip linear remote-token scans.
static AX_REMOTE_ELEMENT_CACHE: OnceLock<Mutex<HashMap<(u32, u64), u64>>> = OnceLock::new();

fn cached_remote_element_id(pid: u32, window_id: u64) -> Option<u64> {
	AX_REMOTE_ELEMENT_CACHE
		.get()?
		.lock()
		.ok()?
		.get(&(pid, window_id))
		.copied()
}

fn cache_remote_element_id(pid: u32, window_id: u64, element_id: u64) {
	let cache = AX_REMOTE_ELEMENT_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
	if let Ok(mut guard) = cache.lock() {
		if guard.len() >= 1024 {
			guard.clear();
		}
		guard.insert((pid, window_id), element_id);
	}
}

fn verify_remote_ax_window(
	pid: u32,
	element_id: u64,
	timeout_secs: f32,
) -> Option<(CFRetained<AXUIElement>, u64, Option<String>)> {
	let el = ax_element_from_remote_token(pid, element_id)?;
	let _ = unsafe { el.set_messaging_timeout(timeout_secs) };
	let mut cg_id: CGWindowID = 0;
	if unsafe { _AXUIElementGetWindow(&el, &mut cg_id) } != AXError::Success || cg_id == 0 {
		return None;
	}
	let (role, subrole, ax_title) = read_ax_focus_window_meta(&el);
	// Gate on `AXRole == "AXWindow"` so child controls sharing the same `CGWindowID` are skipped.
	if role.as_deref() != Some("AXWindow") {
		return None;
	}
	if let Some(subrole) = subrole.as_deref()
		&& !matches!(subrole, "AXStandardWindow" | "AXDialog" | "")
	{
		return None;
	}
	Some((el, u64::from(cg_id), ax_title))
}

/// Resolves AX titles for off-Space windows belonging to `pid` when native
/// `kCGWindowName` titles are unavailable (for example, when Screen Recording
/// permission has not been granted).
fn resolve_off_space_ax_titles_for_pid(
	pid: u32,
	target_ids: &HashSet<u64>,
	out_titles: &mut HashMap<u64, String>,
) {
	if target_ids.is_empty() {
		return;
	}
	let mut remaining: HashSet<u64> = target_ids.clone();

	// Fast path 1: `AXFocusedWindow` / `AXMainWindow` recover one off-Space
	// window per process without scanning remote tokens.
	let app_ax = unsafe { AXUIElement::new_application(pid as i32) };
	let _ = unsafe { app_ax.set_messaging_timeout(AX_REMOTE_TOKEN_ENUM_TIMEOUT_SECS) };
	for attr_name in ["AXFocusedWindow", "AXMainWindow"] {
		if remaining.is_empty() {
			return;
		}
		let key = CFString::from_str(attr_name);
		let Ok(val) = ax_copy_attribute(&app_ax, &key) else {
			continue;
		};
		let Ok(win_el) = val.downcast::<AXUIElement>() else {
			continue;
		};
		let _ = unsafe { win_el.set_messaging_timeout(AX_REMOTE_TOKEN_ENUM_TIMEOUT_SECS) };
		let mut cg_id: CGWindowID = 0;
		if unsafe { _AXUIElementGetWindow(&win_el, &mut cg_id) } == AXError::Success && cg_id != 0 {
			let wid = u64::from(cg_id);
			if remaining.remove(&wid) {
				let (_, _, title) = read_ax_focus_window_meta(&win_el);
				if let Some(title) = title.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()) {
					out_titles.insert(wid, title);
				}
			}
		}
	}

	// Fast path 2: check previously cached remote element IDs.
	let cached_checks: Vec<(u64, u64)> = remaining
		.iter()
		.filter_map(|&wid| cached_remote_element_id(pid, wid).map(|eid| (wid, eid)))
		.collect();
	for (wid, elem_id) in cached_checks {
		if let Some((_, found_wid, title)) =
			verify_remote_ax_window(pid, elem_id, AX_REMOTE_TOKEN_ENUM_TIMEOUT_SECS)
			&& found_wid == wid
		{
			remaining.remove(&wid);
			if let Some(title) = title.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()) {
				out_titles.insert(wid, title);
			}
		}
	}

	if remaining.is_empty() {
		return;
	}

	// Fallback: bounded scan of Cocoa remote element tokens.
	let deadline = Instant::now() + AX_REMOTE_TOKEN_ENUM_BUDGET;
	for elem_id in 0..MAX_AX_REMOTE_TOKEN_SCAN {
		if remaining.is_empty() || Instant::now() >= deadline {
			break;
		}
		if let Some((_, wid, title)) =
			verify_remote_ax_window(pid, elem_id, AX_REMOTE_TOKEN_ENUM_TIMEOUT_SECS)
		{
			cache_remote_element_id(pid, wid, elem_id);
			if remaining.remove(&wid)
				&& let Some(title) = title.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
			{
				out_titles.insert(wid, title);
			}
		}
	}
}

/// Discovers active standard windows living on non-active Spaces that AppKit's
/// current-Space-filtered `AXWindows` omits.
fn collect_off_space_windows(
	topology: &SpaceTopology,
	existing_ids: &HashSet<u64>,
	current_pid: u32,
	cg_snapshot: &CgWindowSnapshot,
) -> Vec<IndexRecord> {
	let other_space_ids = topology.other_space_ids();
	if other_space_ids.is_empty() {
		return Vec::new();
	}
	let Some(api) = skylight_space_api() else {
		return Vec::new();
	};

	let cid = unsafe { (api.main_connection_id)() };
	let spaces_arr = cf_number_u64_array(&other_space_ids);
	let mut set_tags: i64 = 0;
	let mut clear_tags: i64 = 0;
	let raw_wids = unsafe {
		(api.copy_windows_with_options_and_tags)(
			cid,
			0,
			spaces_arr.as_opaque(),
			SLS_SPACE_WINDOWS_ACTIVE,
			&mut set_tags,
			&mut clear_tags,
		)
	};
	let Some(wids_ptr) = NonNull::new(raw_wids.cast_mut()) else {
		return Vec::new();
	};
	let wids = unsafe { CFRetained::from_raw(wids_ptr) };
	if wids.count() <= 0 {
		return Vec::new();
	}

	let raw_query = unsafe { (api.window_query_windows)(cid, wids.as_opaque(), 0) };
	let Some(query_ptr) = NonNull::new(raw_query.cast_mut()) else {
		return Vec::new();
	};
	let query = unsafe { CFRetained::from_raw(query_ptr) };
	let raw_iter = unsafe { (api.window_query_result_copy_windows)(query.as_ref()) };
	let Some(iter_ptr) = NonNull::new(raw_iter.cast_mut()) else {
		return Vec::new();
	};
	let iter = unsafe { CFRetained::from_raw(iter_ptr) };

	let mut candidates: Vec<(CGWindowID, u32)> = Vec::new();
	let mut seen: HashSet<u64> = HashSet::new();
	while unsafe { (api.window_iterator_advance)(iter.as_ref()) } {
		let wid = unsafe { (api.window_iterator_get_window_id)(iter.as_ref()) };
		if wid == 0 {
			continue;
		}
		let wid_u64 = u64::from(wid);
		if existing_ids.contains(&wid_u64) || !seen.insert(wid_u64) {
			continue;
		}
		let level = unsafe { (api.window_iterator_get_level)(iter.as_ref()) };
		if level != 0 {
			continue;
		}
		let parent = unsafe { (api.window_iterator_get_parent_id)(iter.as_ref()) };
		if parent != 0 {
			continue;
		}
		let tags = unsafe { (api.window_iterator_get_tags)(iter.as_ref()) };
		let attrs = unsafe { (api.window_iterator_get_attributes)(iter.as_ref()) };
		if (tags & SLS_WINDOW_TAG_DOCUMENT) == 0 || (attrs & SLS_WINDOW_ATTR_ORDERED_IN) == 0 {
			continue;
		}
		let Ok(pid) = u32::try_from(unsafe { (api.window_iterator_get_pid)(iter.as_ref()) }) else {
			continue;
		};
		if pid == 0 || pid == current_pid {
			continue;
		}
		// Only include windows that strictly live on non-active Spaces.
		if topology
			.space_for_window(wid_u64)
			.is_none_or(|space| space.is_current)
		{
			continue;
		}
		candidates.push((wid, pid));
	}

	if candidates.is_empty() {
		return Vec::new();
	}

	// Batch-verify alpha, layer, owner name, bounds, and native `kCGWindowName`
	// for the candidate off-Space windows.
	let cg_ids: Vec<CGWindowID> = candidates.iter().map(|&(wid, _)| wid).collect();
	let mut meta_by_wid: HashMap<u64, (u32, String, Option<String>)> = HashMap::new();
	if let Some(desc_list) = cg_window_descriptions_for_ids(&cg_ids) {
		let key_number: &CFString = unsafe { kCGWindowNumber };
		let key_pid: &CFString = unsafe { kCGWindowOwnerPID };
		let key_layer: &CFString = unsafe { kCGWindowLayer };
		let key_alpha: &CFString = unsafe { kCGWindowAlpha };
		let key_owner: &CFString = unsafe { kCGWindowOwnerName };
		let key_name: &CFString = unsafe { kCGWindowName };
		let key_bounds: &CFString = unsafe { kCGWindowBounds };

		for idx in 0..desc_list.count() {
			let Some(dict) = cf_array_element::<CFDictionary>(&desc_list, idx) else {
				continue;
			};
			let Some(wid) = cf_dict_i64(&dict, key_number)
				.and_then(|v| u32::try_from(v).ok())
				.map(u64::from)
			else {
				continue;
			};
			let props = CgWindowProps {
				layer: cf_dict_i64(&dict, key_layer),
				alpha: cf_dict_f64(&dict, key_alpha),
			};
			if is_phantom_or_floating_cg_window(Some(props)) {
				continue;
			}
			if cf_dict_bounds_size(&dict, key_bounds)
				.is_some_and(|(w, h)| w < MIN_QUICK_WINDOW_EXTENT || h < MIN_QUICK_WINDOW_EXTENT)
			{
				continue;
			}
			let Some(pid) = cf_dict_i64(&dict, key_pid).and_then(|v| u32::try_from(v).ok()) else {
				continue;
			};
			if pid == current_pid {
				continue;
			}
			let Some(owner_name) = cf_dict_string(&dict, key_owner)
				.map(|s| s.trim().to_owned())
				.filter(|s| !s.is_empty())
			else {
				continue;
			};
			if is_excluded_helper_process(pid, &owner_name) {
				continue;
			}
			let cg_name = cg_snapshot.titles.get(&wid).cloned().or_else(|| {
				cf_dict_string(&dict, key_name)
					.map(|s| s.trim().to_owned())
					.filter(|s| !s.is_empty())
			});
			meta_by_wid.insert(wid, (pid, owner_name, cg_name));
		}
	}

	// Resolve AX titles for off-Space windows lacking `kCGWindowName` (for example,
	// when Screen Recording permission is not granted).
	let mut ax_titles: HashMap<u64, String> = HashMap::new();
	if is_accessibility_trusted() {
		let mut missing_by_pid: HashMap<u32, HashSet<u64>> = HashMap::new();
		for (&wid, (pid, _, cg_name)) in &meta_by_wid {
			if cg_name.is_none() {
				missing_by_pid.entry(*pid).or_default().insert(wid);
			}
		}
		for (pid, missing_wids) in missing_by_pid {
			resolve_off_space_ax_titles_for_pid(pid, &missing_wids, &mut ax_titles);
		}
	}

	let mut pid_aliases: HashMap<u32, Vec<String>> = HashMap::new();
	let mut out = Vec::with_capacity(candidates.len());
	for (cg_wid, _) in candidates {
		let wid = u64::from(cg_wid);
		let Some((pid, owner_name, cg_name)) = meta_by_wid.remove(&wid) else {
			continue;
		};
		let ax_title = ax_titles.remove(&wid);
		let title =
			resolve_window_title(cg_name.as_deref(), ax_title).unwrap_or_else(|| owner_name.clone());
		let extra_aliases = pid_aliases
			.entry(pid)
			.or_insert_with(|| bilingual_aliases_for_pid(pid));
		let aliases = build_window_aliases(&title, &owner_name, extra_aliases);
		out.push(IndexRecord {
			id: format!("win:{wid}"),
			kind: ItemKind::Window,
			title,
			subtitle: Some(owner_name.clone()),
			aliases,
			icon_key: format!("pid:{pid}"),
			payload: ItemPayload::Window {
				window_id: wid,
				app_name: owner_name,
				pid,
				space: None,
			},
		});
	}
	out
}

/// Enumerates open user windows across all Spaces (current Space, minimized and
/// hidden-app windows, and other desktop/fullscreen Spaces) as [`IndexRecord`]
/// items carrying [`WindowSpace`] placement metadata in WindowServer front-to-back
/// z-order.
///
/// Uses Accessibility (`AXWindows`) queried concurrently per process when
/// trusted for current-Space, minimized, and hidden-app windows, supplemented by
/// SkyLight Space queries for active off-Space windows filtered by document tags
/// and opaque layer-0 metadata. Prefers WindowServer's native `kCGWindowName`
/// (available when Screen Recording permission is granted, matching Mission
/// Control without Chromium accessibility suffixes) and falls back to `AXTitle`
/// (via `AXFocusedWindow`/`AXMainWindow` and `_AXUIElementCreateWithRemoteToken`
/// for off-Space windows), degrading to `CGWindowListCopyWindowInfo` alone when
/// Accessibility is untrusted.
///
/// Ashley's own process is never queried via self-AX IPC (avoiding deadlocks and
/// internal helper windows). Any standard self-owned windows explicitly listed in
/// `self_windows` (such as the Settings window) are merged in their WindowServer
/// z-order while floating launcher panels remain excluded.
pub fn enumerate_windows(self_windows: &[SelfWindow]) -> Vec<IndexRecord> {
	let current_pid = std::process::id();
	let included_self_ids: HashSet<u64> = self_windows
		.iter()
		.map(|win| win.window_id)
		.filter(|&id| id != 0)
		.collect();
	let cg_snapshot = collect_cg_windows(current_pid, &included_self_ids);
	let space_topology = collect_space_topology();

	if is_accessibility_trusted() {
		let (mut out, any_ax_ok) =
			collect_ax_windows_parallel(&cg_snapshot.pids, &cg_snapshot.titles, &cg_snapshot.z_order);
		if any_ax_ok || cg_snapshot.pids.is_empty() {
			out.extend(build_self_window_records(
				current_pid,
				self_windows,
				&cg_snapshot,
			));
			if let Some(topology) = &space_topology {
				let existing_ids: HashSet<u64> = out
					.iter()
					.filter_map(|rec| match &rec.payload {
						ItemPayload::Window { window_id, .. } => Some(*window_id),
						_ => None,
					})
					.collect();
				out.extend(collect_off_space_windows(
					topology,
					&existing_ids,
					current_pid,
					&cg_snapshot,
				));
			}
			apply_space_metadata(&mut out, space_topology.as_ref());
			sort_windows_by_cg_z_order(&mut out, &cg_snapshot.z_order);
			return out;
		}
	}

	// Fallback when Accessibility is not yet granted: surface CGWindow entries.
	let mut seen = HashSet::new();
	let mut pid_aliases: HashMap<u32, Vec<String>> = HashMap::new();
	let mut out = Vec::new();
	for entry in &cg_snapshot.entries {
		let Some(owner_name) = cg_snapshot.pid_to_owner.get(&entry.pid) else {
			continue;
		};
		let title = cg_snapshot
			.titles
			.get(&u64::from(entry.window_id))
			.cloned()
			.unwrap_or_else(|| owner_name.clone());
		if title.trim().is_empty() {
			continue;
		}
		let id = format!("win:{}", entry.window_id);
		if !seen.insert(id.clone()) {
			continue;
		}
		let extra_aliases = pid_aliases
			.entry(entry.pid)
			.or_insert_with(|| bilingual_aliases_for_pid(entry.pid));
		let aliases = build_window_aliases(&title, owner_name, extra_aliases);
		out.push(IndexRecord {
			id,
			kind: ItemKind::Window,
			title,
			subtitle: Some(owner_name.clone()),
			aliases,
			icon_key: format!("pid:{}", entry.pid),
			payload: ItemPayload::Window {
				window_id: u64::from(entry.window_id),
				app_name: owner_name.clone(),
				pid: entry.pid,
				space: None,
			},
		});
	}
	out.extend(build_self_window_records(
		current_pid,
		self_windows,
		&cg_snapshot,
	));
	apply_space_metadata(&mut out, space_topology.as_ref());
	sort_windows_by_cg_z_order(&mut out, &cg_snapshot.z_order);
	out
}

fn build_self_window_records(
	current_pid: u32,
	self_windows: &[SelfWindow],
	cg_snapshot: &CgWindowSnapshot,
) -> Vec<IndexRecord> {
	if self_windows.is_empty() {
		return Vec::new();
	}

	let owner_name = cg_snapshot
		.pid_to_owner
		.get(&current_pid)
		.cloned()
		.unwrap_or_else(|| "Ashley".to_owned());
	let extra_aliases = bilingual_aliases_for_pid(current_pid);
	let mut seen = HashSet::with_capacity(self_windows.len());
	let mut out = Vec::with_capacity(self_windows.len());

	for win in self_windows {
		if win.window_id == 0 || !seen.insert(win.window_id) {
			continue;
		}
		let title = resolve_window_title(
			Some(win.title.as_str()),
			cg_snapshot.titles.get(&win.window_id).cloned(),
		)
		.unwrap_or_else(|| owner_name.clone());
		let aliases = build_window_aliases(&title, &owner_name, &extra_aliases);
		out.push(IndexRecord {
			id: format!("win:{}", win.window_id),
			kind: ItemKind::Window,
			title,
			subtitle: Some(owner_name.clone()),
			aliases,
			icon_key: format!("pid:{current_pid}"),
			payload: ItemPayload::Window {
				window_id: win.window_id,
				app_name: owner_name.clone(),
				pid: current_pid,
				space: None,
			},
		});
	}
	out
}

/// Returns the `CGWindowID` of the currently focused standard window owned by
/// `pid`, or `None` when `pid` is Ashley itself or has no focused standard
/// user window (for example, when focus is on the macOS Finder Desktop).
pub fn focused_window_id_for_pid(pid: u32) -> Option<u64> {
	let current_pid = std::process::id();
	if pid == 0 || pid == current_pid {
		return None;
	}

	if is_accessibility_trusted() {
		return focused_ax_window_id(pid);
	}

	// Without Accessibility permission, infer focus only when the topmost
	// on-screen standard window belongs to `pid` (avoiding misclassifying
	// Finder Desktop clicks as focusing another app's visible window).
	top_onscreen_layer0_window_for_pid(pid, current_pid)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FocusedElementClassification {
	/// Not a switchable user window and must not fall back to a host window
	/// (for example, Finder's Desktop at negative `kCGWindowLayer`).
	Reject,
	/// Directly represents a standard top-level window.
	DirectWindow,
	/// Titled dialog or untyped window that is standalone only when not attached
	/// to a parent `AXWindow` and present in `AXWindows`.
	MaybeStandaloneDialog,
	/// Modal sheet, popover, untitled dialog, or helper window at `layer >= 0`
	/// that should resolve to its parent `AXWindow` or `AXMainWindow`.
	ResolveHostWindow,
}

fn classify_focused_ax_element(
	role: Option<&str>,
	subrole: Option<&str>,
	has_title: bool,
	layer: Option<i64>,
	alpha: Option<f64>,
) -> FocusedElementClassification {
	if layer.is_some_and(|l| l < 0) {
		return FocusedElementClassification::Reject;
	}
	// `enumerate_windows` excludes every non-zero-layer or transparent window
	// (such as `NSModalPanelWindowLevel = 8` dialogs and `NSFloatingWindowLevel = 3`
	// palettes), so focused focus probes must resolve them back to a layer-0 host
	// window rather than tracking a window ID that full enumeration will drop.
	let is_non_standard_surface = layer.is_some_and(|l| l != 0) || alpha.is_some_and(|a| a <= 0.0);
	match role {
		None | Some("AXWindow") => {
			if is_non_standard_surface {
				return FocusedElementClassification::ResolveHostWindow;
			}
			match subrole {
				Some("AXStandardWindow") => FocusedElementClassification::DirectWindow,
				None | Some("AXDialog" | "") => {
					if has_title {
						FocusedElementClassification::MaybeStandaloneDialog
					} else {
						FocusedElementClassification::ResolveHostWindow
					}
				}
				Some(_) => FocusedElementClassification::ResolveHostWindow,
			}
		}
		Some("AXSheet" | "AXDialog" | "AXPopover") => FocusedElementClassification::ResolveHostWindow,
		Some(_) => FocusedElementClassification::Reject,
	}
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum AxFocusProbe {
	Resolved(Option<(u64, Option<String>)>),
	TimedOut,
}

fn focused_ax_window_id(pid: u32) -> Option<u64> {
	match probe_focused_ax_window_id(pid, AX_MESSAGING_TIMEOUT_SECS, None) {
		AxFocusProbe::Resolved(Some((id, _))) => Some(id),
		AxFocusProbe::Resolved(None) | AxFocusProbe::TimedOut => None,
	}
}

fn probe_focused_ax_window_id(
	pid: u32,
	timeout_secs: f32,
	onscreen_list: Option<&CFArray>,
) -> AxFocusProbe {
	let app_ax = unsafe { AXUIElement::new_application(pid as i32) };
	let _ = unsafe { app_ax.set_messaging_timeout(timeout_secs) };

	let focused_attr = CFString::from_str("AXFocusedWindow");
	let focused_val = match ax_copy_attribute(&app_ax, &focused_attr) {
		Ok(val) => val,
		Err(err) if err == AXError::CannotComplete => return AxFocusProbe::TimedOut,
		Err(_) => return AxFocusProbe::Resolved(None),
	};
	let Ok(win_el) = focused_val.downcast::<AXUIElement>() else {
		return AxFocusProbe::Resolved(None);
	};
	let _ = unsafe { win_el.set_messaging_timeout(timeout_secs) };

	let (role, subrole, ax_title) = read_ax_focus_window_meta(&win_el);
	let mut cg_id: CGWindowID = 0;
	let has_cg_id =
		unsafe { _AXUIElementGetWindow(&win_el, &mut cg_id) } == AXError::Success && cg_id != 0;
	let focused_wid = has_cg_id.then(|| u64::from(cg_id));
	let cg_meta = if has_cg_id {
		cg_window_meta(cg_id)
	} else {
		None
	};
	let layer = cg_meta.as_ref().and_then(|meta| meta.layer);
	let alpha = cg_meta.as_ref().and_then(|meta| meta.alpha);
	let resolved_title = resolve_window_title(
		cg_meta.as_ref().and_then(|meta| meta.name.as_deref()),
		ax_title,
	);
	let has_title = resolved_title.is_some();

	let resolved =
		match classify_focused_ax_element(role.as_deref(), subrole.as_deref(), has_title, layer, alpha)
		{
			FocusedElementClassification::Reject => None,
			FocusedElementClassification::DirectWindow => focused_wid.map(|wid| (wid, resolved_title)),
			FocusedElementClassification::MaybeStandaloneDialog => {
				if let Some(parent_id) = resolve_parent_standard_window_id(&win_el, timeout_secs) {
					Some((parent_id, None))
				} else if let Some(wid) = focused_wid
					&& ax_windows_contains_id(&app_ax, wid, timeout_secs)
				{
					Some((wid, resolved_title))
				} else {
					resolve_main_window_id(&app_ax, timeout_secs)
						.filter(|&id| Some(id) != focused_wid)
						.or_else(|| resolve_fallback_host_window_id(pid, focused_wid, onscreen_list))
						.map(|id| (id, None))
				}
			}
			FocusedElementClassification::ResolveHostWindow => {
				resolve_parent_standard_window_id(&win_el, timeout_secs)
					.filter(|&id| Some(id) != focused_wid)
					.or_else(|| {
						resolve_main_window_id(&app_ax, timeout_secs).filter(|&id| Some(id) != focused_wid)
					})
					.or_else(|| resolve_fallback_host_window_id(pid, focused_wid, onscreen_list))
					.map(|id| (id, None))
			}
		};
	AxFocusProbe::Resolved(resolved)
}

fn resolve_parent_standard_window_id(el: &AXUIElement, timeout_secs: f32) -> Option<u64> {
	let parent_key = CFString::from_str("AXParent");
	let mut current = ax_copy_attribute(el, &parent_key)
		.ok()?
		.downcast::<AXUIElement>()
		.ok()?;

	for _ in 0..4 {
		let _ = unsafe { current.set_messaging_timeout(timeout_secs) };
		let (role, subrole, _) = read_ax_focus_window_meta(&current);
		if role.as_deref() == Some("AXApplication") {
			return None;
		}
		if let Some(id) = standard_ax_window_id(&current, role.as_deref(), subrole.as_deref()) {
			return Some(id);
		}
		let Ok(next_val) = ax_copy_attribute(&current, &parent_key) else {
			return None;
		};
		let Ok(next_el) = next_val.downcast::<AXUIElement>() else {
			return None;
		};
		current = next_el;
	}
	None
}

fn resolve_main_window_id(app_ax: &AXUIElement, timeout_secs: f32) -> Option<u64> {
	let main_key = CFString::from_str("AXMainWindow");
	let main_el = ax_copy_attribute(app_ax, &main_key)
		.ok()?
		.downcast::<AXUIElement>()
		.ok()?;
	let _ = unsafe { main_el.set_messaging_timeout(timeout_secs) };
	let (role, subrole, _) = read_ax_focus_window_meta(&main_el);
	standard_ax_window_id(&main_el, role.as_deref(), subrole.as_deref())
}

fn standard_ax_window_id(
	win_el: &AXUIElement,
	role: Option<&str>,
	subrole: Option<&str>,
) -> Option<u64> {
	if let Some(role) = role
		&& role != "AXWindow"
	{
		return None;
	}
	if let Some(subrole) = subrole
		&& !matches!(subrole, "AXStandardWindow" | "AXDialog" | "")
	{
		return None;
	}
	let mut cg_id: CGWindowID = 0;
	if unsafe { _AXUIElementGetWindow(win_el, &mut cg_id) } != AXError::Success || cg_id == 0 {
		return None;
	}
	if is_phantom_or_floating_cg_window(cg_window_meta(cg_id).map(|meta| meta.props())) {
		return None;
	}
	Some(u64::from(cg_id))
}

/// Resolves the topmost opaque on-screen `layer == 0` window owned by `pid` as a
/// fallback host window when an app-modal dialog or floating panel has neither a
/// standard `AXParent` nor a valid `AXMainWindow`.
fn resolve_fallback_host_window_id(
	pid: u32,
	exclude_window_id: Option<u64>,
	precomputed_onscreen_list: Option<&CFArray>,
) -> Option<u64> {
	if let Some(list) = precomputed_onscreen_list {
		return top_onscreen_layer0_window_owned_by_pid_in_list(list, pid, exclude_window_id);
	}
	let list = CGWindowListCopyWindowInfo(
		CGWindowListOption::ExcludeDesktopElements | CGWindowListOption::OptionOnScreenOnly,
		kCGNullWindowID,
	)?;
	top_onscreen_layer0_window_owned_by_pid_in_list(&list, pid, exclude_window_id)
}

fn top_onscreen_layer0_window_owned_by_pid_in_list(
	list: &CFArray,
	pid: u32,
	exclude_window_id: Option<u64>,
) -> Option<u64> {
	let key_layer: &CFString = unsafe { kCGWindowLayer };
	let key_pid: &CFString = unsafe { kCGWindowOwnerPID };
	let key_number: &CFString = unsafe { kCGWindowNumber };
	let key_alpha: &CFString = unsafe { kCGWindowAlpha };
	let key_onscreen: &CFString = unsafe { kCGWindowIsOnscreen };
	let key_bounds: &CFString = unsafe { kCGWindowBounds };

	for idx in 0..list.count() {
		let Some(dict) = cf_array_element::<CFDictionary>(list, idx) else {
			continue;
		};
		if cf_dict_i64(&dict, key_pid).and_then(|v| u32::try_from(v).ok()) != Some(pid) {
			continue;
		}
		if cf_dict_i64(&dict, key_layer) != Some(0)
			|| cf_dict_bool(&dict, key_onscreen) != Some(true)
			|| cf_dict_f64(&dict, key_alpha).is_some_and(|alpha| alpha <= 0.0)
			|| cf_dict_bounds_size(&dict, key_bounds)
				.is_some_and(|(w, h)| w < MIN_QUICK_WINDOW_EXTENT || h < MIN_QUICK_WINDOW_EXTENT)
		{
			continue;
		}
		let Some(wid) = cf_dict_i64(&dict, key_number)
			.and_then(|v| u32::try_from(v).ok())
			.map(u64::from)
		else {
			continue;
		};
		if Some(wid) == exclude_window_id {
			continue;
		}
		return Some(wid);
	}
	None
}

fn ax_windows_contains_id(app_ax: &AXUIElement, target_window_id: u64, timeout_secs: f32) -> bool {
	let windows_key = CFString::from_str("AXWindows");
	let Ok(windows_val) = ax_copy_attribute(app_ax, &windows_key) else {
		return false;
	};
	let Ok(windows_array) = windows_val.downcast::<CFArray>() else {
		return false;
	};
	for idx in 0..windows_array.count() {
		let Some(win_el) = cf_array_element::<AXUIElement>(&windows_array, idx) else {
			continue;
		};
		let _ = unsafe { win_el.set_messaging_timeout(timeout_secs) };
		let mut cg_id: CGWindowID = 0;
		if unsafe { _AXUIElementGetWindow(&win_el, &mut cg_id) } == AXError::Success
			&& u64::from(cg_id) == target_window_id
		{
			return true;
		}
	}
	false
}

fn read_ax_focus_window_meta(
	win_el: &AXUIElement,
) -> (Option<String>, Option<String>, Option<String>) {
	let role_key = CFString::from_str("AXRole");
	let subrole_key = CFString::from_str("AXSubrole");
	let title_key = CFString::from_str("AXTitle");
	let keys = CFArray::from_objects(&[&*role_key, &*subrole_key, &*title_key]);

	let mut raw: *const CFArray = ptr::null();
	let err = unsafe {
		win_el.copy_multiple_attribute_values(
			keys.as_opaque(),
			AXCopyMultipleAttributeOptions::empty(),
			NonNull::from(&mut raw),
		)
	};
	if err == AXError::Success
		&& let Some(non_null) = NonNull::new(raw.cast_mut())
	{
		// SAFETY: `AXUIElementCopyMultipleAttributeValues` follows the CoreFoundation Copy rule.
		let values = unsafe { CFRetained::from_raw(non_null) };
		if values.count() == 3 {
			let role = cf_array_element::<CFString>(&values, 0).map(|s| cf_string_to_string(&s));
			let subrole = cf_array_element::<CFString>(&values, 1).map(|s| cf_string_to_string(&s));
			let title = cf_array_element::<CFString>(&values, 2).map(|s| cf_string_to_string(&s));
			return (role, subrole, title);
		}
	}

	let role = ax_copy_attribute(win_el, &role_key)
		.ok()
		.and_then(|v| v.downcast::<CFString>().ok())
		.map(|s| cf_string_to_string(&s));
	let subrole = ax_copy_attribute(win_el, &subrole_key)
		.ok()
		.and_then(|v| v.downcast::<CFString>().ok())
		.map(|s| cf_string_to_string(&s));
	let title = ax_copy_attribute(win_el, &title_key)
		.ok()
		.and_then(|v| v.downcast::<CFString>().ok())
		.map(|s| cf_string_to_string(&s));
	(role, subrole, title)
}

struct CgWindowMeta {
	layer: Option<i64>,
	alpha: Option<f64>,
	name: Option<String>,
}

impl CgWindowMeta {
	fn props(&self) -> CgWindowProps {
		CgWindowProps {
			layer: self.layer,
			alpha: self.alpha,
		}
	}
}

fn cg_window_meta(window_id: CGWindowID) -> Option<CgWindowMeta> {
	let list = CGWindowListCopyWindowInfo(CGWindowListOption::OptionIncludingWindow, window_id)?;
	let dict = cf_array_element::<CFDictionary>(&list, 0)?;
	let key_layer: &CFString = unsafe { kCGWindowLayer };
	let key_alpha: &CFString = unsafe { kCGWindowAlpha };
	let key_name: &CFString = unsafe { kCGWindowName };
	Some(CgWindowMeta {
		layer: cf_dict_i64(&dict, key_layer),
		alpha: cf_dict_f64(&dict, key_alpha),
		name: cf_dict_string(&dict, key_name),
	})
}

fn top_onscreen_layer0_window_for_pid(pid: u32, exclude_pid: u32) -> Option<u64> {
	let options = CGWindowListOption::ExcludeDesktopElements | CGWindowListOption::OptionOnScreenOnly;
	let list = CGWindowListCopyWindowInfo(options, kCGNullWindowID)?;

	let key_layer: &CFString = unsafe { kCGWindowLayer };
	let key_pid: &CFString = unsafe { kCGWindowOwnerPID };
	let key_number: &CFString = unsafe { kCGWindowNumber };

	for idx in 0..list.count() {
		let Some(dict) = cf_array_element::<CFDictionary>(&list, idx) else {
			continue;
		};
		if cf_dict_i64(&dict, key_layer) != Some(0) {
			continue;
		}
		let Some(owner_pid) = cf_dict_i64(&dict, key_pid).and_then(|v| u32::try_from(v).ok()) else {
			continue;
		};
		if owner_pid == exclude_pid {
			continue;
		}
		if owner_pid != pid {
			return None;
		}
		return cf_dict_i64(&dict, key_number)
			.and_then(|v| u32::try_from(v).ok())
			.map(u64::from);
	}
	None
}

fn sort_windows_by_cg_z_order(records: &mut [IndexRecord], z_order: &HashMap<u64, (bool, usize)>) {
	records.sort_by_key(|record| {
		let wid = match &record.payload {
			ItemPayload::Window { window_id, .. } => Some(*window_id),
			_ => None,
		};
		match wid.and_then(|id| z_order.get(&id).copied()) {
			Some((is_non_zero_layer, cg_idx)) => (0u8, is_non_zero_layer, cg_idx),
			None => (1u8, true, usize::MAX),
		}
	});
}

/// Locates the `AXUIElement` for `window_id` on `app_ax`, checking `AXWindows`
/// first (current Space, minimized, and hidden windows), then `AXFocusedWindow`
/// / `AXMainWindow`, and finally `_AXUIElementCreateWithRemoteToken` for
/// non-focused off-Space windows.
fn find_ax_window_element(
	app_ax: &AXUIElement,
	pid: u32,
	window_id: u64,
) -> Option<CFRetained<AXUIElement>> {
	let windows_attr = CFString::from_str("AXWindows");
	if let Ok(windows_val) = ax_copy_attribute(app_ax, &windows_attr)
		&& let Ok(windows_array) = windows_val.downcast::<CFArray>()
	{
		for idx in 0..windows_array.count() {
			let Some(win_el) = cf_array_element::<AXUIElement>(&windows_array, idx) else {
				continue;
			};
			let _ = unsafe { win_el.set_messaging_timeout(AX_MESSAGING_TIMEOUT_SECS) };
			if ax_window_id(&win_el, pid, idx as u32) == window_id {
				return Some(win_el);
			}
		}
	}

	// Off-Space windows are excluded from `AXWindows`; only real CGWindowIDs can
	// match `AXFocusedWindow`, `AXMainWindow`, or remote element tokens.
	if CGWindowID::try_from(window_id).is_err() {
		return None;
	}

	for attr_name in ["AXFocusedWindow", "AXMainWindow"] {
		let key = CFString::from_str(attr_name);
		let Ok(val) = ax_copy_attribute(app_ax, &key) else {
			continue;
		};
		let Ok(win_el) = val.downcast::<AXUIElement>() else {
			continue;
		};
		let _ = unsafe { win_el.set_messaging_timeout(AX_MESSAGING_TIMEOUT_SECS) };
		let mut cg_id: CGWindowID = 0;
		if unsafe { _AXUIElementGetWindow(&win_el, &mut cg_id) } == AXError::Success
			&& u64::from(cg_id) == window_id
		{
			return Some(win_el);
		}
	}

	if let Some(elem_id) = cached_remote_element_id(pid, window_id)
		&& let Some((el, found_wid, _)) =
			verify_remote_ax_window(pid, elem_id, AX_MESSAGING_TIMEOUT_SECS)
		&& found_wid == window_id
	{
		return Some(el);
	}

	let deadline = Instant::now() + AX_REMOTE_TOKEN_FOCUS_BUDGET;
	for elem_id in 0..MAX_AX_REMOTE_TOKEN_SCAN {
		if Instant::now() >= deadline {
			break;
		}
		if let Some((el, found_wid, _)) =
			verify_remote_ax_window(pid, elem_id, AX_REMOTE_TOKEN_ENUM_TIMEOUT_SECS)
		{
			cache_remote_element_id(pid, found_wid, elem_id);
			if found_wid == window_id {
				let _ = unsafe { el.set_messaging_timeout(AX_MESSAGING_TIMEOUT_SECS) };
				return Some(el);
			}
		}
	}

	None
}

/// Raises, unminimises, and focuses a specific window owned by `pid` (including
/// windows living on another Space).
pub fn focus_window(window_id: u64, pid: u32) -> Result<(), WindowSwitchError> {
	if !is_accessibility_trusted() {
		return Err(WindowSwitchError::AccessibilityNotGranted);
	}

	let app_ax = unsafe { AXUIElement::new_application(pid as i32) };
	let _ = unsafe { app_ax.set_messaging_timeout(AX_MESSAGING_TIMEOUT_SECS) };

	let Some(win_el) = find_ax_window_element(&app_ax, pid, window_id) else {
		// If an off-Space window cannot be resolved via AX (for example, a
		// non-Cocoa app without remote tokens), SkyLight single-window fronting
		// can still switch to its Space and focus it directly by CGWindowID.
		if front_single_window(pid, window_id) {
			return Ok(());
		}
		return Err(WindowSwitchError::WindowNotFound { window_id, pid });
	};

	// Unminimise if currently in the Dock.
	let min_attr = CFString::from_str("AXMinimized");
	if let Ok(val) = ax_copy_attribute(&win_el, &min_attr)
		&& let Ok(flag) = val.downcast::<CFBoolean>()
		&& flag.as_bool()
	{
		let _ = unsafe { win_el.set_attribute_value(&min_attr, CFBoolean::new(false)) };
	}

	// Prefer SkyLight single-window fronting (`_SLPSSetFrontProcessWithOptions`
	// paired with `SLPSPostEventRecordTo`) so switching to one window of a
	// multi-window app promotes it to keyWindow without raising sibling windows.
	let fronted_single = front_single_window(pid, window_id);

	let main_attr = CFString::from_str("AXMain");
	let _ = unsafe { win_el.set_attribute_value(&main_attr, CFBoolean::new(true)) };

	let raise_action = CFString::from_str("AXRaise");
	let err = unsafe { win_el.perform_action(&raise_action) };
	if err != AXError::Success && !fronted_single {
		return Err(WindowSwitchError::AccessibilityError(err.0));
	}

	if !fronted_single {
		let frontmost_attr = CFString::from_str("AXFrontmost");
		let _ = unsafe { app_ax.set_attribute_value(&frontmost_attr, CFBoolean::new(true)) };
	}

	Ok(())
}

struct CgWindowEntry {
	window_id: CGWindowID,
	pid: u32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct CgWindowProps {
	layer: Option<i64>,
	alpha: Option<f64>,
}

fn is_phantom_or_floating_cg_window(props: Option<CgWindowProps>) -> bool {
	let Some(props) = props else {
		return false;
	};
	if props.alpha.is_some_and(|alpha| alpha <= 0.0) {
		return true;
	}
	props.layer.is_some_and(|layer| layer != 0)
}

struct CgWindowSnapshot {
	/// Standard desktop windows (`layer == 0`, opaque) in front-to-back z-order for the non-AX fallback list.
	entries: Vec<CgWindowEntry>,
	/// Unique `(pid, owner_name)` pairs ordered by first layer-0 z-order appearance.
	pids: Vec<(u32, String)>,
	/// PID -> localized `kCGWindowOwnerName` map for layer-0 processes.
	pid_to_owner: HashMap<u32, String>,
	/// Native WindowServer titles keyed by `CGWindowID` for opaque layer-0 windows
	/// and allowlisted self windows.
	titles: HashMap<u64, String>,
	/// Front-to-back WindowServer order keyed by `CGWindowID`: `(layer != 0, cg_index)`,
	/// populated only for opaque layer-0 windows (plus allowlisted self windows).
	z_order: HashMap<u64, (bool, usize)>,
}

impl CgWindowSnapshot {
	fn empty() -> Self {
		Self {
			entries: Vec::new(),
			pids: Vec::new(),
			pid_to_owner: HashMap::new(),
			titles: HashMap::new(),
			z_order: HashMap::new(),
		}
	}
}

/// Cached `CGWindowID`s confirmed to belong to excluded helper/system UI
/// processes (`is_excluded_helper_process`), pruned against the live
/// `CGWindowListCreate` set on every enumeration.
///
/// macOS's `CursorUIViewService` can accumulate thousands of `0x0` off-screen
/// windows over multi-day uptimes, inflating `CGWindowListCopyWindowInfo`
/// serialization from ~3 ms to 40–100+ ms. Because a `CGWindowID`'s owning PID
/// and process type never change during its lifetime, skipping known
/// excluded-helper IDs and querying only the remaining IDs via
/// `CGWindowListCreateDescriptionFromArray` preserves identical semantics and
/// WindowServer z-order while keeping warm snapshots around ~3 ms.
static EXCLUDED_HELPER_WINDOW_IDS: OnceLock<Mutex<HashSet<CGWindowID>>> = OnceLock::new();

fn partition_live_window_ids_for_description(
	live_ids: &[CGWindowID],
	cached_excluded: &HashSet<CGWindowID>,
) -> (
	HashSet<CGWindowID>,
	Vec<CGWindowID>,
	HashMap<CGWindowID, usize>,
) {
	let mut retained_excluded = HashSet::with_capacity(cached_excluded.len());
	let mut to_describe = Vec::new();
	let mut z_order_index = HashMap::new();
	for (cg_idx, &wid) in live_ids.iter().enumerate() {
		if cached_excluded.contains(&wid) {
			retained_excluded.insert(wid);
		} else {
			to_describe.push(wid);
			z_order_index.entry(wid).or_insert(cg_idx);
		}
	}
	(retained_excluded, to_describe, z_order_index)
}

fn collect_cg_windows(current_pid: u32, included_self_ids: &HashSet<u64>) -> CgWindowSnapshot {
	let cache = EXCLUDED_HELPER_WINDOW_IDS.get_or_init(|| Mutex::new(HashSet::new()));
	let cache_populated = cache.lock().map(|guard| !guard.is_empty()).unwrap_or(false);

	let (list, mut next_excluded, global_z_order) =
		if cache_populated && let Some(live_ids) = cg_window_list_cg_ids() {
			let (retained_excluded, to_describe, z_order_index) = match cache.lock() {
				Ok(guard) => partition_live_window_ids_for_description(&live_ids, &guard),
				Err(_) => (HashSet::new(), live_ids, HashMap::new()),
			};
			if to_describe.is_empty() {
				if let Ok(mut guard) = cache.lock() {
					*guard = retained_excluded;
				}
				return CgWindowSnapshot::empty();
			}
			match cg_window_descriptions_for_ids(&to_describe) {
				Some(desc_list) => (desc_list, retained_excluded, Some(z_order_index)),
				None => {
					let Some(full_list) =
						CGWindowListCopyWindowInfo(CGWindowListOption::ExcludeDesktopElements, kCGNullWindowID)
					else {
						return CgWindowSnapshot::empty();
					};
					(full_list, HashSet::new(), None)
				}
			}
		} else {
			let Some(full_list) =
				CGWindowListCopyWindowInfo(CGWindowListOption::ExcludeDesktopElements, kCGNullWindowID)
			else {
				return CgWindowSnapshot::empty();
			};
			(full_list, HashSet::new(), None)
		};

	let key_layer: &CFString = unsafe { kCGWindowLayer };
	let key_pid: &CFString = unsafe { kCGWindowOwnerPID };
	let key_owner: &CFString = unsafe { kCGWindowOwnerName };
	let key_name: &CFString = unsafe { kCGWindowName };
	let key_number: &CFString = unsafe { kCGWindowNumber };
	let key_alpha: &CFString = unsafe { kCGWindowAlpha };

	let mut entries = Vec::new();
	let mut pids = Vec::new();
	let mut pid_to_owner: HashMap<u32, String> = HashMap::new();
	let mut non_excluded_pids: HashSet<u32> = HashSet::new();
	let mut skipped_pids: HashSet<u32> = HashSet::new();
	let mut titles = HashMap::new();
	let mut z_order = HashMap::new();
	let has_self_windows = !included_self_ids.is_empty();

	for idx in 0..list.count() {
		let Some(dict) = cf_array_element::<CFDictionary>(&list, idx) else {
			continue;
		};

		let Some(pid) = cf_dict_i64(&dict, key_pid).and_then(|v| u32::try_from(v).ok()) else {
			continue;
		};

		let layer = cf_dict_i64(&dict, key_layer);

		if pid == current_pid {
			// Record z-order and metadata only for explicitly allowlisted self windows
			// (excluding floating launcher panels and AppKit Space menu-bar helper windows),
			// and never seed `current_pid` into cross-process AX enumeration or helper caches.
			if !has_self_windows {
				continue;
			}
			let Some(window_id) = cf_dict_i64(&dict, key_number).and_then(|v| u32::try_from(v).ok())
			else {
				continue;
			};
			let wid_u64 = u64::from(window_id);
			if !included_self_ids.contains(&wid_u64) {
				continue;
			}
			let cg_idx = global_z_order
				.as_ref()
				.and_then(|map| map.get(&window_id).copied())
				.unwrap_or(idx as usize);
			z_order.entry(wid_u64).or_insert((layer != Some(0), cg_idx));
			if !titles.contains_key(&wid_u64)
				&& let Some(name) = cf_dict_string(&dict, key_name)
			{
				let trimmed = name.trim();
				if !trimmed.is_empty() {
					titles.insert(wid_u64, trimmed.to_owned());
				}
			}
			if !pid_to_owner.contains_key(&pid)
				&& let Some(owner_name) = cf_dict_string(&dict, key_owner)
				&& !owner_name.trim().is_empty()
			{
				pid_to_owner.insert(pid, owner_name);
			}
			continue;
		}

		// Classify each external PID once across all layers so excluded system UI /
		// XPC helper windows (at any layer) enter `EXCLUDED_HELPER_WINDOW_IDS` and
		// are skipped before plist serialization on subsequent snapshots.
		if skipped_pids.contains(&pid) {
			if let Some(window_id) = cf_dict_i64(&dict, key_number).and_then(|v| u32::try_from(v).ok()) {
				next_excluded.insert(window_id);
			}
			continue;
		}
		if !non_excluded_pids.contains(&pid) {
			let Some(owner_name) = cf_dict_string(&dict, key_owner) else {
				continue;
			};
			if owner_name.trim().is_empty() {
				continue;
			}
			if is_excluded_helper_process(pid, &owner_name) {
				skipped_pids.insert(pid);
				if let Some(window_id) = cf_dict_i64(&dict, key_number).and_then(|v| u32::try_from(v).ok())
				{
					next_excluded.insert(window_id);
				}
				continue;
			}
			non_excluded_pids.insert(pid);
			if layer != Some(0) || cf_dict_f64(&dict, key_alpha).is_some_and(|a| a <= 0.0) {
				continue;
			}
			pids.push((pid, owner_name.clone()));
			pid_to_owner.insert(pid, owner_name);
		} else {
			// Filter out non-layer-0 and transparent off-screen surfaces before extracting
			// string properties or populating lookup maps.
			if layer != Some(0) {
				continue;
			}
			if cf_dict_f64(&dict, key_alpha).is_some_and(|a| a <= 0.0) {
				continue;
			}
			if let std::collections::hash_map::Entry::Vacant(slot) = pid_to_owner.entry(pid) {
				let Some(owner_name) = cf_dict_string(&dict, key_owner) else {
					continue;
				};
				if owner_name.trim().is_empty() {
					continue;
				}
				pids.push((pid, owner_name.clone()));
				slot.insert(owner_name);
			}
		}

		let Some(window_id) = cf_dict_i64(&dict, key_number).and_then(|v| u32::try_from(v).ok()) else {
			continue;
		};
		let wid_u64 = u64::from(window_id);
		let cg_idx = global_z_order
			.as_ref()
			.and_then(|map| map.get(&window_id).copied())
			.unwrap_or(idx as usize);
		z_order.entry(wid_u64).or_insert((false, cg_idx));
		if !titles.contains_key(&wid_u64)
			&& let Some(name) = cf_dict_string(&dict, key_name)
		{
			let trimmed = name.trim();
			if !trimmed.is_empty() {
				titles.insert(wid_u64, trimmed.to_owned());
			}
		}

		entries.push(CgWindowEntry { window_id, pid });
	}

	if let Ok(mut guard) = cache.lock() {
		*guard = next_excluded;
	}

	CgWindowSnapshot {
		entries,
		pids,
		pid_to_owner,
		titles,
		z_order,
	}
}

struct PendingAxWindow {
	window_id: u64,
	pid: u32,
	owner_name: String,
	ax_title: Option<String>,
	extra_aliases: Vec<String>,
}

enum AxWindowCandidate {
	Ready(IndexRecord),
	NeedsCgVerification(PendingAxWindow),
}

struct AxWorkerResults {
	chunks: Vec<(usize, Vec<AxWindowCandidate>)>,
	any_ok: bool,
}

struct AxParallelContext<'a> {
	pids: &'a [(u32, String)],
	cg_titles: &'a HashMap<u64, String>,
	cg_valid_layer0: &'a HashMap<u64, (bool, usize)>,
	next_index: AtomicUsize,
	results: Mutex<AxWorkerResults>,
}

extern "C" fn ax_enumeration_worker(ctx_ptr: *mut c_void, _iter: usize) {
	// SAFETY: `ctx_ptr` points to a live `AxParallelContext` for the duration of `dispatch_apply_f`.
	let ctx = unsafe { &*(ctx_ptr as *const AxParallelContext<'_>) };
	let attrs = AxWindowAttrs::new();
	let mut local = Vec::new();
	let mut worker_ok = false;

	loop {
		let idx = ctx.next_index.fetch_add(1, Ordering::Relaxed);
		let Some((pid, owner_name)) = ctx.pids.get(idx) else {
			break;
		};
		let mut candidates = Vec::new();
		if collect_ax_windows_for_pid(
			*pid,
			owner_name,
			&attrs,
			ctx.cg_titles,
			ctx.cg_valid_layer0,
			&mut candidates,
		) {
			worker_ok = true;
		}
		if !candidates.is_empty() {
			local.push((idx, candidates));
		}
	}

	if let Ok(mut guard) = ctx.results.lock() {
		guard.any_ok |= worker_ok;
		guard.chunks.extend(local);
	}
}

fn collect_ax_windows_parallel(
	pids: &[(u32, String)],
	cg_titles: &HashMap<u64, String>,
	cg_valid_layer0: &HashMap<u64, (bool, usize)>,
) -> (Vec<IndexRecord>, bool) {
	if pids.is_empty() {
		return (Vec::new(), false);
	}

	let worker_count = pids.len().min(MAX_AX_ENUMERATION_WORKERS);
	let (candidates, any_ok) = if worker_count <= 1 {
		let attrs = AxWindowAttrs::new();
		let mut out = Vec::new();
		let mut any_ok = false;
		for (pid, owner_name) in pids {
			any_ok |= collect_ax_windows_for_pid(
				*pid,
				owner_name,
				&attrs,
				cg_titles,
				cg_valid_layer0,
				&mut out,
			);
		}
		(out, any_ok)
	} else {
		let ctx = AxParallelContext {
			pids,
			cg_titles,
			cg_valid_layer0,
			next_index: AtomicUsize::new(0),
			results: Mutex::new(AxWorkerResults {
				chunks: Vec::with_capacity(pids.len()),
				any_ok: false,
			}),
		};
		// Reuse GCD's managed thread pool instead of spawning and joining fresh OS threads per summon.
		// SAFETY: `dispatch_apply_f` runs synchronously and returns only after all iterations complete,
		// so `&ctx` stays valid for every worker callback.
		unsafe {
			let queue = dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0);
			dispatch_apply_f(
				worker_count,
				queue,
				ptr::from_ref(&ctx).cast_mut().cast::<c_void>(),
				ax_enumeration_worker,
			);
		}

		let AxWorkerResults { mut chunks, any_ok } = ctx
			.results
			.into_inner()
			.unwrap_or_else(|poisoned| poisoned.into_inner());

		// Restore deterministic PID ordering regardless of worker completion order.
		chunks.sort_by_key(|(idx, _)| *idx);
		let flat: Vec<AxWindowCandidate> = chunks.into_iter().flat_map(|(_, recs)| recs).collect();
		(flat, any_ok)
	};

	let records = finalize_ax_candidates(candidates);
	(records, any_ok)
}

/// Resolves any AX windows whose real `CGWindowID` was not already verified as
/// an opaque `layer == 0` window during `collect_cg_windows` via a single batch
/// `CGWindowListCreateDescriptionFromArray` query, rejecting transparent
/// phantoms and non-zero-layer floating surfaces.
fn finalize_ax_candidates(candidates: Vec<AxWindowCandidate>) -> Vec<IndexRecord> {
	let unverified_ids: Vec<CGWindowID> = candidates
		.iter()
		.filter_map(|cand| match cand {
			AxWindowCandidate::NeedsCgVerification(pending) => {
				CGWindowID::try_from(pending.window_id).ok()
			}
			AxWindowCandidate::Ready(_) => None,
		})
		.collect();

	let mut batch_props: HashMap<u64, (CgWindowProps, Option<String>)> = HashMap::new();
	if let Some(desc_list) = cg_window_descriptions_for_ids(&unverified_ids) {
		let key_number: &CFString = unsafe { kCGWindowNumber };
		let key_layer: &CFString = unsafe { kCGWindowLayer };
		let key_alpha: &CFString = unsafe { kCGWindowAlpha };
		let key_name: &CFString = unsafe { kCGWindowName };
		for idx in 0..desc_list.count() {
			let Some(dict) = cf_array_element::<CFDictionary>(&desc_list, idx) else {
				continue;
			};
			let Some(wid) = cf_dict_i64(&dict, key_number)
				.and_then(|v| u32::try_from(v).ok())
				.map(u64::from)
			else {
				continue;
			};
			let props = CgWindowProps {
				layer: cf_dict_i64(&dict, key_layer),
				alpha: cf_dict_f64(&dict, key_alpha),
			};
			let cg_name = if is_phantom_or_floating_cg_window(Some(props)) {
				None
			} else {
				cf_dict_string(&dict, key_name)
					.map(|s| s.trim().to_owned())
					.filter(|s| !s.is_empty())
			};
			batch_props.entry(wid).or_insert((props, cg_name));
		}
	}

	let mut out = Vec::with_capacity(candidates.len());
	for cand in candidates {
		match cand {
			AxWindowCandidate::Ready(record) => out.push(record),
			AxWindowCandidate::NeedsCgVerification(pending) => {
				let batch_entry = batch_props.get(&pending.window_id);
				if is_phantom_or_floating_cg_window(batch_entry.map(|(props, _)| *props)) {
					continue;
				}
				let cg_name = batch_entry.and_then(|(_, name)| name.as_deref());
				let Some(title) = resolve_window_title(cg_name, pending.ax_title) else {
					continue;
				};
				let aliases = build_window_aliases(&title, &pending.owner_name, &pending.extra_aliases);
				out.push(IndexRecord {
					id: format!("win:{}", pending.window_id),
					kind: ItemKind::Window,
					title,
					subtitle: Some(pending.owner_name.clone()),
					aliases,
					icon_key: format!("pid:{}", pending.pid),
					payload: ItemPayload::Window {
						window_id: pending.window_id,
						app_name: pending.owner_name,
						pid: pending.pid,
						space: None,
					},
				});
			}
		}
	}
	out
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
	cg_valid_layer0: &HashMap<u64, (bool, usize)>,
	out: &mut Vec<AxWindowCandidate>,
) -> bool {
	let app_ax = unsafe { AXUIElement::new_application(pid as i32) };
	let _ = unsafe { app_ax.set_messaging_timeout(AX_MESSAGING_TIMEOUT_SECS) };

	let Ok(windows_val) = ax_copy_attribute(&app_ax, &attrs.windows) else {
		return false;
	};
	let Ok(windows_array) = windows_val.downcast::<CFArray>() else {
		return true;
	};

	let mut app_aliases: Option<Vec<String>> = None;
	let mut seen_ids = HashSet::new();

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
		if !seen_ids.insert(window_id) {
			continue;
		}

		// Windows absent from the pre-filtered opaque layer-0 CG map may be
		// transparent phantoms, floating overlays, or newly created windows; defer
		// real CGWindowIDs to a single batch CGWindowListCreateDescriptionFromArray check.
		if !cg_valid_layer0.contains_key(&window_id) && CGWindowID::try_from(window_id).is_ok() {
			let extra_aliases = app_aliases
				.get_or_insert_with(|| bilingual_aliases_for_pid(pid))
				.clone();
			out.push(AxWindowCandidate::NeedsCgVerification(PendingAxWindow {
				window_id,
				pid,
				owner_name: owner_name.to_owned(),
				ax_title,
				extra_aliases,
			}));
			continue;
		}

		let Some(title) = resolve_window_title(cg_titles.get(&window_id).map(String::as_str), ax_title)
		else {
			continue;
		};

		let extra_aliases = app_aliases.get_or_insert_with(|| bilingual_aliases_for_pid(pid));
		let aliases = build_window_aliases(&title, owner_name, extra_aliases);

		out.push(AxWindowCandidate::Ready(IndexRecord {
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
				space: None,
			},
		}));
	}

	true
}

/// Resolves cached bilingual app names (title, English subtitle, localized and
/// curated aliases) for the `.app` bundle owning `pid`.
///
/// `kCGWindowOwnerName` is localized to the active macOS display language, so
/// inspecting the owning bundle once and caching its names lets window search
/// match both English and Chinese app names on any system locale.
fn bilingual_aliases_for_pid(pid: u32) -> Vec<String> {
	let Some(exec_path) = process_executable_path(pid) else {
		return Vec::new();
	};
	let Some(bundle_path) = enclosing_app_bundle_path(&exec_path) else {
		return Vec::new();
	};
	bilingual_aliases_for_bundle(&bundle_path)
}

fn process_executable_path(pid: u32) -> Option<PathBuf> {
	let Ok(pid_i32) = c_int::try_from(pid) else {
		return None;
	};
	let mut buf = vec![0u8; PROC_PIDPATHINFO_MAXSIZE];
	// SAFETY: `buf` provides `PROC_PIDPATHINFO_MAXSIZE` writable bytes for `proc_pidpath`.
	let len = unsafe { proc_pidpath(pid_i32, buf.as_mut_ptr().cast::<c_void>(), buf.len() as u32) };
	if len <= 0 {
		return None;
	}
	let path_bytes = &buf[..(len as usize).min(buf.len())];
	Some(PathBuf::from(OsStr::from_bytes(path_bytes)))
}

fn enclosing_app_bundle_path(executable_path: &Path) -> Option<PathBuf> {
	for ancestor in executable_path.ancestors().skip(1) {
		if ancestor
			.extension()
			.and_then(|ext| ext.to_str())
			.is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
		{
			return Some(ancestor.to_path_buf());
		}
	}
	None
}

static BUNDLE_ALIAS_CACHE: OnceLock<Mutex<HashMap<PathBuf, Vec<String>>>> = OnceLock::new();

/// Drops cached bilingual window-app aliases after installed bundles change on disk.
pub(crate) fn invalidate_bundle_alias_cache(changed_paths: &[PathBuf], invalidate_all: bool) {
	let Some(cache) = BUNDLE_ALIAS_CACHE.get() else {
		return;
	};
	let Ok(mut guard) = cache.lock() else {
		return;
	};
	if invalidate_all {
		guard.clear();
	} else {
		for path in changed_paths {
			guard.remove(path);
		}
	}
}

fn collect_bundle_window_aliases(record: &IndexRecord) -> Vec<String> {
	let mut out = Vec::with_capacity(record.aliases.len() + 2);
	push_unique_alias(&mut out, &record.title, "");
	if let Some(sub) = &record.subtitle {
		push_unique_alias(&mut out, sub, "");
	}
	for alias in &record.aliases {
		push_unique_alias(&mut out, alias, "");
	}
	out
}

fn bilingual_aliases_for_bundle(bundle_path: &Path) -> Vec<String> {
	let cache = BUNDLE_ALIAS_CACHE.get_or_init(|| Mutex::new(HashMap::new()));

	if let Ok(guard) = cache.lock()
		&& let Some(cached) = guard.get(bundle_path)
	{
		return cached.clone();
	}

	let names = inspect_app_bundle(bundle_path)
		.map(|record| collect_bundle_window_aliases(&record))
		.unwrap_or_default();

	if let Ok(mut guard) = cache.lock() {
		guard.insert(bundle_path.to_path_buf(), names.clone());
	}
	names
}

fn build_window_aliases(title: &str, owner_name: &str, extra_aliases: &[String]) -> Vec<String> {
	let mut aliases = Vec::with_capacity(extra_aliases.len() + 1);
	push_unique_alias(&mut aliases, owner_name, title);
	for alias in extra_aliases {
		push_unique_alias(&mut aliases, alias, title);
	}
	aliases
}

fn push_unique_alias(aliases: &mut Vec<String>, candidate: &str, exclude_title: &str) {
	let trimmed = candidate.trim();
	if trimmed.is_empty() {
		return;
	}
	if !exclude_title.is_empty() && trimmed.eq_ignore_ascii_case(exclude_title) {
		return;
	}
	if !aliases
		.iter()
		.any(|existing| existing.eq_ignore_ascii_case(trimmed))
	{
		aliases.push(trimmed.to_owned());
	}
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
			let subrole = cf_array_element::<CFString>(&values, 0).map(|s| cf_string_to_string(&s));
			let title = cf_array_element::<CFString>(&values, 1).map(|s| cf_string_to_string(&s));
			return (subrole, title);
		}
	}

	let subrole = ax_copy_attribute(win_el, &attrs.subrole)
		.ok()
		.and_then(|v| v.downcast::<CFString>().ok())
		.map(|s| cf_string_to_string(&s));
	let title = ax_copy_attribute(win_el, &attrs.title)
		.ok()
		.and_then(|v| v.downcast::<CFString>().ok())
		.map(|s| cf_string_to_string(&s));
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
	if idx < 0 || idx >= array.count() {
		return None;
	}
	// SAFETY: `idx` is checked against `0..array.count()` above; the array holds CFType objects.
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

fn cf_dict_f64(dict: &CFDictionary, key: &CFString) -> Option<f64> {
	let val = cf_dict_get_cf_type(dict, key)?;
	let num = val.downcast::<CFNumber>().ok()?;
	num.as_f64()
}

fn cf_dict_bool(dict: &CFDictionary, key: &CFString) -> Option<bool> {
	let val = cf_dict_get_cf_type(dict, key)?;
	match val.downcast::<CFBoolean>() {
		Ok(flag) => Some(flag.as_bool()),
		Err(val) => val.downcast::<CFNumber>().ok()?.as_i64().map(|v| v != 0),
	}
}

fn cf_dict_bounds_size(dict: &CFDictionary, key: &CFString) -> Option<(f64, f64)> {
	let val = cf_dict_get_cf_type(dict, key)?;
	let bounds = val.downcast::<CFDictionary>().ok()?;
	let width_key = CFString::from_str("Width");
	let height_key = CFString::from_str("Height");
	let width = cf_dict_f64(&bounds, &width_key)?;
	let height = cf_dict_f64(&bounds, &height_key)?;
	Some((width, height))
}

/// Converts an immutable `CFString` snapshot into an owned UTF-8 `String`
/// without `Display::fmt`'s 32-byte loop and incremental reallocations.
///
/// Uses `CFString::as_str_unchecked` (`CFStringGetCStringPtr(EncodingASCII)` +
/// exact length) on the fast path, and falls back to a 512-byte stack buffer or
/// a single pre-sized `CFStringGetBytes` allocation for non-ASCII strings.
fn cf_string_to_string(cf_str: &CFString) -> String {
	let len = cf_str.length();
	if len <= 0 {
		return String::new();
	}
	// SAFETY: Callers only pass immutable `CFString` values freshly copied from
	// WindowServer snapshots or Accessibility IPC, and `to_owned()` copies the
	// bytes immediately without invoking any callback that could mutate `cf_str`.
	if let Some(s) = unsafe { cf_str.as_str_unchecked() } {
		return s.to_owned();
	}

	let encoding = CFStringBuiltInEncodings::EncodingUTF8.0;

	let range = CFRange {
		location: 0,
		length: len,
	};
	let mut used_len: CFIndex = 0;
	let max_size = CFString::maximum_size_for_encoding(len, encoding);
	if max_size > 0 && max_size <= 512 {
		let mut stack_buf = [0u8; 512];
		let converted = unsafe {
			cf_str.bytes(
				range,
				encoding,
				0,
				false,
				stack_buf.as_mut_ptr(),
				stack_buf.len() as CFIndex,
				&mut used_len,
			)
		};
		if converted == len
			&& used_len >= 0
			&& (used_len as usize) <= stack_buf.len()
			&& let Ok(s) = std::str::from_utf8(&stack_buf[..used_len as usize])
		{
			return s.to_owned();
		}
	} else {
		let converted =
			unsafe { cf_str.bytes(range, encoding, 0, false, ptr::null_mut(), 0, &mut used_len) };
		if converted == len && used_len > 0 {
			let mut buf = vec![0u8; used_len as usize];
			let mut written: CFIndex = 0;
			let converted2 = unsafe {
				cf_str.bytes(
					range,
					encoding,
					0,
					false,
					buf.as_mut_ptr(),
					used_len,
					&mut written,
				)
			};
			if converted2 == len && written >= 0 && (written as usize) <= buf.len() {
				buf.truncate(written as usize);
				if let Ok(s) = String::from_utf8(buf) {
					return s;
				}
			}
		}
	}
	cf_str.to_string()
}

fn cf_dict_string(dict: &CFDictionary, key: &CFString) -> Option<String> {
	let val = cf_dict_get_cf_type(dict, key)?;
	let cf_str = val.downcast::<CFString>().ok()?;
	Some(cf_string_to_string(&cf_str))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn enumerates_windows_without_panicking() {
		let _trusted = is_accessibility_trusted();
		let windows = enumerate_windows(&[]);
		for win in windows {
			assert_eq!(win.kind, ItemKind::Window);
			assert!(!win.title.is_empty());
			assert!(matches!(win.payload, ItemPayload::Window { .. }));
		}
	}

	#[test]
	fn builds_and_deduplicates_self_window_records() {
		let snapshot = CgWindowSnapshot {
			entries: Vec::new(),
			pids: Vec::new(),
			pid_to_owner: HashMap::from([(42, "Ashley".to_owned())]),
			titles: HashMap::from([(200, "From WindowServer".to_owned())]),
			z_order: HashMap::from([(100, (false, 1)), (200, (false, 0))]),
		};
		let self_windows = vec![
			SelfWindow {
				window_id: 0,
				title: "Ignored".to_owned(),
			},
			SelfWindow {
				window_id: 100,
				title: "  Ashley Settings  ".to_owned(),
			},
			SelfWindow {
				window_id: 100,
				title: "Duplicate".to_owned(),
			},
			SelfWindow {
				window_id: 200,
				title: "   ".to_owned(),
			},
		];

		let mut records = build_self_window_records(42, &self_windows, &snapshot);
		sort_windows_by_cg_z_order(&mut records, &snapshot.z_order);

		assert_eq!(records.len(), 2);
		assert_eq!(records[0].id, "win:200");
		assert_eq!(records[0].title, "From WindowServer");
		assert_eq!(records[0].subtitle.as_deref(), Some("Ashley"));
		assert_eq!(records[0].icon_key, "pid:42");
		assert_eq!(
			records[0].payload,
			ItemPayload::Window {
				window_id: 200,
				app_name: "Ashley".to_owned(),
				pid: 42,
				space: None,
			}
		);

		assert_eq!(records[1].id, "win:100");
		assert_eq!(records[1].title, "Ashley Settings");
		assert_eq!(records[1].subtitle.as_deref(), Some("Ashley"));
	}

	#[test]
	fn live_window_ids_returns_valid_ids() {
		if let Some(ids) = live_window_ids() {
			for id in ids {
				assert!(id > 0 && id <= u64::from(u32::MAX));
			}
		}
	}

	#[test]
	fn cf_string_conversion_handles_empty_ascii_unicode_and_long_strings() {
		for sample in [
			"",
			"Finder",
			"a\0aaaaaaaaaaaaaaaa",
			"中中\0a",
			"访达 — 桌面",
			"🚀 Emoji + 中文 + ASCII",
			&"长标题测试 ".repeat(120),
		] {
			let cf = CFString::from_str(sample);
			assert_eq!(cf_string_to_string(&cf), sample);
		}
	}

	#[test]
	fn cg_window_descriptions_for_ids_handles_empty_and_missing() {
		assert!(cg_window_descriptions_for_ids(&[]).is_none());
		if let Some(arr) = cg_window_descriptions_for_ids(&[u32::MAX]) {
			assert_eq!(arr.count(), 0);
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

	#[test]
	fn locates_enclosing_app_bundle_and_builds_bilingual_window_aliases() {
		assert_eq!(
			enclosing_app_bundle_path(Path::new(
				"/System/Library/CoreServices/Finder.app/Contents/MacOS/Finder"
			)),
			Some(PathBuf::from("/System/Library/CoreServices/Finder.app"))
		);
		assert_eq!(
			enclosing_app_bundle_path(Path::new(
				"/Applications/Xcode.app/Contents/Applications/Simulator.app/Contents/MacOS/Simulator"
			)),
			Some(PathBuf::from(
				"/Applications/Xcode.app/Contents/Applications/Simulator.app"
			))
		);
		assert_eq!(
			enclosing_app_bundle_path(Path::new("/usr/bin/python3")),
			None
		);

		let extra = vec![
			"Finder".to_owned(),
			"访达".to_owned(),
			"文件管理器".to_owned(),
		];
		assert_eq!(
			build_window_aliases("Downloads", "访达", &extra),
			vec!["访达", "Finder", "文件管理器"]
		);
		assert_eq!(
			build_window_aliases("Finder", "访达", &extra),
			vec!["访达", "文件管理器"]
		);

		let finder = Path::new("/System/Library/CoreServices/Finder.app");
		if finder.is_dir() {
			let host_aliases = bilingual_aliases_for_bundle(finder);
			assert!(
				host_aliases
					.iter()
					.any(|a| a.eq_ignore_ascii_case("Finder"))
			);
			assert!(host_aliases.iter().any(|a| a == "File Manager"));

			let zh_hans = vec!["zh-Hans-US".to_owned(), "en-US".to_owned()];
			let zh_record = crate::macos::apps::inspect_app_bundle_for_languages(finder, &zh_hans, false)
				.expect("Finder.app should parse");
			let zh_aliases = collect_bundle_window_aliases(&zh_record);
			assert!(zh_aliases.iter().any(|a| a.eq_ignore_ascii_case("Finder")));
			assert!(zh_aliases.iter().any(|a| a == "访达"));

			let en_only = vec!["en-US".to_owned()];
			let en_record = crate::macos::apps::inspect_app_bundle_for_languages(finder, &en_only, false)
				.expect("Finder.app should parse");
			let en_aliases = collect_bundle_window_aliases(&en_record);
			assert!(en_aliases.iter().any(|a| a.eq_ignore_ascii_case("Finder")));
			assert!(!en_aliases.iter().any(|a| a == "访达"));
		}
	}

	#[test]
	fn sorts_windows_by_cg_z_order_preferring_layer_zero_then_unmapped() {
		let make_win = |window_id: u64, title: &str| IndexRecord {
			id: format!("win:{window_id}"),
			kind: ItemKind::Window,
			title: title.to_owned(),
			subtitle: Some("App".to_owned()),
			aliases: Vec::new(),
			icon_key: "pid:1".to_owned(),
			payload: ItemPayload::Window {
				window_id,
				app_name: "App".to_owned(),
				pid: 1,
				space: None,
			},
		};

		let mut records = vec![
			make_win(10, "Unmapped A"),
			make_win(20, "Layer 0 Lower"),
			make_win(30, "Dialog Higher Layer"),
			make_win(40, "Layer 0 Top"),
			make_win(50, "Unmapped B"),
		];
		let z_order = HashMap::from([(30, (true, 0)), (40, (false, 1)), (20, (false, 5))]);

		sort_windows_by_cg_z_order(&mut records, &z_order);
		let ids: Vec<&str> = records.iter().map(|r| r.id.as_str()).collect();
		assert_eq!(ids, vec!["win:40", "win:20", "win:30", "win:10", "win:50"]);
	}

	#[test]
	fn focused_window_ignores_self_and_zero_pid() {
		assert_eq!(focused_window_id_for_pid(0), None);
		assert_eq!(focused_window_id_for_pid(std::process::id()), None);
	}

	#[test]
	fn classifies_focused_ax_elements_for_sheets_dialogs_and_desktop() {
		assert_eq!(
			classify_focused_ax_element(
				Some("AXWindow"),
				Some("AXStandardWindow"),
				true,
				Some(0),
				Some(1.0)
			),
			FocusedElementClassification::DirectWindow
		);
		assert_eq!(
			classify_focused_ax_element(Some("AXSheet"), None, false, Some(0), Some(1.0)),
			FocusedElementClassification::ResolveHostWindow
		);
		assert_eq!(
			classify_focused_ax_element(Some("AXWindow"), Some("AXSheet"), true, Some(0), Some(1.0)),
			FocusedElementClassification::ResolveHostWindow
		);
		assert_eq!(
			classify_focused_ax_element(
				Some("AXWindow"),
				Some("AXDialog"),
				false,
				Some(0),
				Some(1.0)
			),
			FocusedElementClassification::ResolveHostWindow
		);
		assert_eq!(
			classify_focused_ax_element(Some("AXWindow"), Some("AXDialog"), true, Some(0), Some(1.0)),
			FocusedElementClassification::MaybeStandaloneDialog
		);
		// Positive-layer modal panels (e.g. NSModalPanelWindowLevel = 8) and
		// floating palettes (NSFloatingWindowLevel = 3) are excluded by
		// `enumerate_windows` and must resolve back to a layer-0 host window
		// regardless of title or subrole.
		assert_eq!(
			classify_focused_ax_element(Some("AXWindow"), Some("AXDialog"), true, Some(8), Some(1.0)),
			FocusedElementClassification::ResolveHostWindow
		);
		assert_eq!(
			classify_focused_ax_element(
				Some("AXWindow"),
				Some("AXStandardWindow"),
				true,
				Some(8),
				Some(1.0)
			),
			FocusedElementClassification::ResolveHostWindow
		);
		assert_eq!(
			classify_focused_ax_element(
				Some("AXWindow"),
				Some("AXFloatingWindow"),
				true,
				Some(3),
				Some(1.0)
			),
			FocusedElementClassification::ResolveHostWindow
		);
		assert_eq!(
			classify_focused_ax_element(
				Some("AXWindow"),
				Some("AXStandardWindow"),
				true,
				Some(0),
				Some(0.0)
			),
			FocusedElementClassification::ResolveHostWindow
		);
		assert_eq!(
			classify_focused_ax_element(
				Some("AXWindow"),
				Some("AXStandardWindow"),
				true,
				Some(-2_147_483_623),
				Some(1.0)
			),
			FocusedElementClassification::Reject
		);
		assert_eq!(
			classify_focused_ax_element(Some("AXScrollArea"), None, false, Some(0), Some(1.0)),
			FocusedElementClassification::Reject
		);
		assert_eq!(
			classify_focused_ax_element(Some("AXScrollArea"), None, false, Some(8), Some(1.0)),
			FocusedElementClassification::Reject
		);
	}

	#[test]
	fn cg_window_meta_returns_none_for_missing_window_id() {
		assert!(cg_window_meta(u32::MAX).is_none());
		let empty: CFRetained<CFArray<CFString>> = CFArray::from_objects(&[]);
		assert!(cf_array_element::<CFString>(empty.as_opaque(), 0).is_none());
		assert!(cf_array_element::<CFString>(empty.as_opaque(), -1).is_none());
	}

	#[allow(clippy::too_many_arguments)]
	fn make_cg_window_dict(
		window_id: i64,
		pid: i64,
		layer: i64,
		alpha: f64,
		onscreen: bool,
		owner: &str,
		name: Option<&str>,
		size: (f64, f64),
	) -> CFRetained<CFDictionary<CFString, CFType>> {
		let key_number: &CFString = unsafe { kCGWindowNumber };
		let key_pid: &CFString = unsafe { kCGWindowOwnerPID };
		let key_layer: &CFString = unsafe { kCGWindowLayer };
		let key_alpha: &CFString = unsafe { kCGWindowAlpha };
		let key_onscreen: &CFString = unsafe { kCGWindowIsOnscreen };
		let key_owner: &CFString = unsafe { kCGWindowOwnerName };
		let key_name: &CFString = unsafe { kCGWindowName };
		let key_bounds: &CFString = unsafe { kCGWindowBounds };

		let width_key = CFString::from_str("Width");
		let height_key = CFString::from_str("Height");
		let width_val = CFNumber::new_f64(size.0);
		let height_val = CFNumber::new_f64(size.1);
		let bounds =
			CFDictionary::from_slices(&[&*width_key, &*height_key], &[&*width_val, &*height_val]);

		let num_val = CFNumber::new_i64(window_id);
		let pid_val = CFNumber::new_i64(pid);
		let layer_val = CFNumber::new_i64(layer);
		let alpha_val = CFNumber::new_f64(alpha);
		let onscreen_val = CFBoolean::new(onscreen);
		let owner_val = CFString::from_str(owner);
		let name_val = name.map(CFString::from_str);

		let mut keys: Vec<&CFString> = vec![
			key_number,
			key_pid,
			key_layer,
			key_alpha,
			key_onscreen,
			key_owner,
			key_bounds,
		];
		let mut vals: Vec<&CFType> = vec![
			num_val.as_ref(),
			pid_val.as_ref(),
			layer_val.as_ref(),
			alpha_val.as_ref(),
			onscreen_val.as_ref(),
			owner_val.as_ref(),
			bounds.as_ref(),
		];
		if let Some(ref name_cf) = name_val {
			keys.push(key_name);
			vals.push(name_cf.as_ref());
		}

		CFDictionary::from_slices(&keys, &vals)
	}

	#[test]
	fn quick_snapshot_backfill_rejects_modal_floating_and_transparent_windows() {
		let modal = make_cg_window_dict(
			23767,
			55813,
			8,
			1.0,
			true,
			"Adobe Photoshop 2024",
			Some("图层样式"),
			(769.0, 532.0),
		);
		let floating = make_cg_window_dict(
			23464,
			55813,
			3,
			1.0,
			true,
			"Adobe Photoshop 2024",
			Some("Palette"),
			(257.0, 175.0),
		);
		let phantom = make_cg_window_dict(
			23000,
			55813,
			0,
			0.0,
			true,
			"Adobe Photoshop 2024",
			Some("Hidden"),
			(400.0, 300.0),
		);
		let main_win = make_cg_window_dict(
			22758,
			55813,
			0,
			1.0,
			true,
			"Adobe Photoshop 2024",
			Some("Untitled-1"),
			(1479.0, 971.0),
		);
		let list = CFArray::from_objects(&[
			modal.as_opaque(),
			floating.as_opaque(),
			phantom.as_opaque(),
			main_win.as_opaque(),
		]);

		let mut remaining: HashSet<u64> = [23767, 23464, 23000, 22758].into_iter().collect();
		let mut out = HashMap::new();
		unsafe {
			extract_window_meta_from_array(
				list.as_opaque(),
				99999,
				&mut remaining,
				&mut out,
				kCGWindowOwnerPID,
				kCGWindowNumber,
				kCGWindowLayer,
				kCGWindowAlpha,
				kCGWindowOwnerName,
				kCGWindowName,
			);
		}

		assert!(remaining.is_empty());
		assert_eq!(out.len(), 1);
		assert_eq!(
			out.get(&22758),
			Some(&(
				55813,
				"Adobe Photoshop 2024".to_owned(),
				Some("Untitled-1".to_owned())
			))
		);
	}

	#[test]
	fn fallback_host_window_skips_modal_floating_offscreen_and_excluded_entries() {
		let other_app = make_cg_window_dict(
			10001,
			42000,
			0,
			1.0,
			true,
			"Finder",
			Some("Downloads"),
			(900.0, 600.0),
		);
		let modal = make_cg_window_dict(
			23767,
			55813,
			8,
			1.0,
			true,
			"Adobe Photoshop 2024",
			Some("图层样式"),
			(769.0, 532.0),
		);
		let floating = make_cg_window_dict(
			23464,
			55813,
			3,
			1.0,
			true,
			"Adobe Photoshop 2024",
			Some("Palette"),
			(257.0, 175.0),
		);
		let tiny = make_cg_window_dict(
			22752,
			55813,
			0,
			1.0,
			true,
			"Adobe Photoshop 2024",
			None,
			(1.0, 29.0),
		);
		let offscreen = make_cg_window_dict(
			22746,
			55813,
			0,
			1.0,
			false,
			"Adobe Photoshop 2024",
			None,
			(760.0, 510.0),
		);
		let main_win = make_cg_window_dict(
			22758,
			55813,
			0,
			1.0,
			true,
			"Adobe Photoshop 2024",
			Some("Untitled-1"),
			(1479.0, 971.0),
		);
		let list = CFArray::from_objects(&[
			other_app.as_opaque(),
			modal.as_opaque(),
			floating.as_opaque(),
			tiny.as_opaque(),
			offscreen.as_opaque(),
			main_win.as_opaque(),
		]);

		assert_eq!(
			top_onscreen_layer0_window_owned_by_pid_in_list(list.as_opaque(), 55813, Some(23767)),
			Some(22758)
		);
		assert_eq!(
			top_onscreen_layer0_window_owned_by_pid_in_list(list.as_opaque(), 55813, Some(22758)),
			None
		);
	}

	#[test]
	fn filters_transparent_and_non_zero_layer_cg_windows() {
		assert!(!is_phantom_or_floating_cg_window(None));
		assert!(!is_phantom_or_floating_cg_window(Some(CgWindowProps {
			layer: Some(0),
			alpha: Some(1.0),
		})));
		assert!(is_phantom_or_floating_cg_window(Some(CgWindowProps {
			layer: Some(0),
			alpha: Some(0.0),
		})));
		assert!(is_phantom_or_floating_cg_window(Some(CgWindowProps {
			layer: Some(3),
			alpha: Some(1.0),
		})));
		assert!(is_phantom_or_floating_cg_window(Some(CgWindowProps {
			layer: Some(-2_147_483_623),
			alpha: Some(1.0),
		})));
	}

	#[test]
	fn process_info_rec_matches_64bit_packed_layout_and_xpc_exceptions() {
		assert_eq!(std::mem::size_of::<ProcessSerialNumber>(), 8);
		assert_eq!(std::mem::size_of::<ProcessInfoRec>(), 72);
		assert!(is_user_facing_xpc_path(Path::new(
			"/System/Applications/Passwords.app/Contents/MacOS/Passwords"
		)));
		assert!(is_user_facing_xpc_path(Path::new(
			"/Users/dev/Library/Android/sdk/emulator/qemu/darwin-aarch64/qemu-system-aarch64"
		)));
		assert!(!is_user_facing_xpc_path(Path::new(
			"/System/Library/PrivateFrameworks/TextInputUIMacHelper.framework/Versions/A/XPCServices/CursorUIViewService.xpc/Contents/MacOS/CursorUIViewService"
		)));
		// Live test process is not an XPC helper.
		assert!(!classify_process_as_excluded_helper(std::process::id()));
	}

	#[test]
	fn make_key_window_event_pair_encodes_expected_fields_and_resolves_skylight_api() {
		assert!(skylight_fronting_api().is_some());

		let wid: CGWindowID = 0x1234_5678;
		let (down, up) = build_make_key_window_event_pair(wid, false);
		assert_eq!(down.len(), 0x100);
		assert_eq!(up.len(), 0x100);
		assert_eq!(
			u32::from_ne_bytes(down[0x04..0x08].try_into().unwrap()),
			0xf8
		);
		assert_eq!(
			u32::from_ne_bytes(down[0x08..0x0c].try_into().unwrap()),
			0x01
		);
		assert_eq!(u32::from_ne_bytes(up[0x08..0x0c].try_into().unwrap()), 0x02);
		for offset in [0x10, 0x18, 0x20, 0x28] {
			let value = f64::from_ne_bytes(down[offset..offset + 8].try_into().unwrap());
			assert!(value.is_finite());
			assert_eq!(value, SLPS_OFF_CONTENT_COORD);
		}
		assert_eq!(down[0x3a], 0x10);
		assert_eq!(
			u32::from_ne_bytes(down[0x3c..0x40].try_into().unwrap()),
			wid
		);
		assert_eq!(u32::from_ne_bytes(down[0xc4..0xc8].try_into().unwrap()), 0);
		assert_eq!(&down[0xf8..0x100], &[0u8; 8]);
		// Down and up packets differ only in the event type field at 0x08..0x0c.
		let mut up_as_down = up;
		up_as_down[0x08..0x0c].copy_from_slice(&down[0x08..0x0c]);
		assert_eq!(up_as_down, down);

		let (drag_down, drag_up) = build_make_key_window_event_pair(wid, true);
		assert_eq!(
			u32::from_ne_bytes(drag_down[0xc4..0xc8].try_into().unwrap()),
			1
		);
		assert_eq!(
			u32::from_ne_bytes(drag_up[0xc4..0xc8].try_into().unwrap()),
			1
		);
	}

	#[test]
	fn partitions_live_window_ids_pruning_dead_excluded_entries_and_preserving_z_order() {
		let live = vec![10, 20, 30, 40, 50];
		let cached = HashSet::from([20, 40, 999]);
		let (retained, to_describe, z_order) =
			partition_live_window_ids_for_description(&live, &cached);

		assert_eq!(retained, HashSet::from([20, 40]));
		assert_eq!(to_describe, vec![10, 30, 50]);
		assert_eq!(z_order.get(&10), Some(&0));
		assert_eq!(z_order.get(&30), Some(&2));
		assert_eq!(z_order.get(&50), Some(&4));
		assert!(!z_order.contains_key(&20));
	}

	#[test]
	fn warm_cg_window_snapshot_reuses_excluded_helper_cache() {
		let empty_self = HashSet::new();
		let current_pid = std::process::id();
		let cold = collect_cg_windows(current_pid, &empty_self);
		let warm = collect_cg_windows(current_pid, &empty_self);
		// Every non-excluded entry in both snapshots must have a valid owner and z-order.
		for snap in [&cold, &warm] {
			for entry in &snap.entries {
				assert!(snap.pid_to_owner.contains_key(&entry.pid));
				assert!(snap.z_order.contains_key(&u64::from(entry.window_id)));
			}
		}
	}

	#[test]
	fn builds_appkit_20_byte_ax_remote_token() {
		let token = build_ax_remote_token(46318, 42);
		assert_eq!(token.len(), 20);
		assert_eq!(i32::from_ne_bytes(token[0..4].try_into().unwrap()), 46318);
		assert_eq!(i32::from_ne_bytes(token[4..8].try_into().unwrap()), 0);
		assert_eq!(
			u32::from_ne_bytes(token[8..12].try_into().unwrap()),
			0x636f_636f
		);
		assert_eq!(u64::from_ne_bytes(token[12..20].try_into().unwrap()), 42);
	}

	#[test]
	fn maps_window_spaces_deduplicates_sticky_windows_and_names_fullscreen_spaces() {
		let topology = SpaceTopology {
			spaces: vec![
				SpaceDescriptor {
					id: 1,
					order: 0,
					is_current: true,
					is_fullscreen: false,
					label: "Desktop 1".into(),
				},
				SpaceDescriptor {
					id: 3,
					order: 1,
					is_current: false,
					is_fullscreen: false,
					label: "Desktop 2".into(),
				},
				SpaceDescriptor {
					id: 4,
					order: 2,
					is_current: false,
					is_fullscreen: true,
					label: "Fullscreen".into(),
				},
			],
			by_id: HashMap::from([(1, 0), (3, 1), (4, 2)]),
			window_spaces: HashMap::from([
				(10, vec![1]),
				(11, vec![1, 3, 4]),
				(20, vec![3]),
				(30, vec![4]),
				(31, vec![4]),
			]),
		};

		let make = |wid: u64, app: &str| IndexRecord {
			id: format!("win:{wid}"),
			kind: ItemKind::Window,
			title: app.into(),
			subtitle: Some(app.into()),
			aliases: Vec::new(),
			icon_key: format!("pid:{wid}"),
			payload: ItemPayload::Window {
				window_id: wid,
				app_name: app.into(),
				pid: wid as u32,
				space: None,
			},
		};

		let mut records = vec![
			make(10, "Zed"),
			make(11, "Telegram"),
			make(20, "Brave"),
			make(30, "Safari"),
			make(31, "Notes"),
		];
		apply_space_metadata(&mut records, Some(&topology));

		let spaces: Vec<Option<WindowSpace>> = records
			.into_iter()
			.map(|rec| match rec.payload {
				ItemPayload::Window { space, .. } => space,
				_ => None,
			})
			.collect();

		// Current-space window keeps its Space descriptor so fast-sync can flip it on Space change.
		assert_eq!(
			spaces[0],
			Some(WindowSpace {
				id: 1,
				label: "Desktop 1".into(),
				order: 0,
				is_current: true,
			})
		);
		// Sticky ("All Desktops") window stays `None` so it never jumps into an off-Space group.
		assert_eq!(spaces[1], None);
		assert_eq!(
			spaces[2],
			Some(WindowSpace {
				id: 3,
				label: "Desktop 2".into(),
				order: 1,
				is_current: false,
			})
		);
		// Split-View fullscreen space combines owning app names.
		assert_eq!(
			spaces[3],
			Some(WindowSpace {
				id: 4,
				label: "Safari & Notes".into(),
				order: 2,
				is_current: false,
			})
		);
		assert_eq!(spaces[4], spaces[3]);
	}

	#[test]
	fn skylight_space_topology_loads_on_macos() {
		assert!(skylight_space_api().is_some());
		let active = collect_active_space_ids();
		let topology = collect_space_topology();
		if let Some(topo) = topology {
			assert!(!topo.spaces.is_empty());
			assert!(!active.is_empty());
			assert!(topo.spaces.iter().any(|s| s.is_current));
		}
	}
}
