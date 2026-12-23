//! C ABI consumed by native platform shells.
//!
//! Only plain C types cross this boundary. Input events flow into the unified
//! state machine, and view state snapshots plus platform effect commands flow
//! back out.

pub mod abi;

use core::ffi::{CStr, c_char};

const VERSION: &CStr = c"0.0.0";

/// Returns the core version as a NUL-terminated UTF-8 string.
///
/// The pointer is `'static`. The caller must not free it.
#[unsafe(no_mangle)]
pub extern "C" fn ashley_ffi_version() -> *const c_char {
	VERSION.as_ptr()
}
