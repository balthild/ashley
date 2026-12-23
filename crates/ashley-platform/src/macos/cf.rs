//! Minimal RAII wrappers around macOS CoreFoundation types.
//!
//! Keeps `ashley-platform` free of heavy Objective-C/CoreFoundation bindings
//! while guaranteeing every owned `CFTypeRef` is released via `CFRelease`.

use core::ffi::c_void;
use core::ptr::{self, NonNull};

pub(crate) type CFTypeRef = *const c_void;
pub(crate) type CFIndex = isize;
pub(crate) type CFStringEncoding = u32;

/// UTF-8 encoding constant (`kCFStringEncodingUTF8`).
pub(crate) const K_CF_STRING_ENCODING_UTF8: CFStringEncoding = 0x0800_0100;

/// CoreFoundation `CFRange` measured in UTF-16 code units for `CFString`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct CFRange {
	pub(crate) location: CFIndex,
	pub(crate) length: CFIndex,
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
	pub(crate) fn CFRelease(cf: CFTypeRef);
	pub(crate) fn CFGetTypeID(cf: CFTypeRef) -> usize;

	pub(crate) fn CFStringGetTypeID() -> usize;
	pub(crate) fn CFStringCreateWithBytes(
		alloc: CFTypeRef,
		bytes: *const u8,
		num_bytes: CFIndex,
		encoding: CFStringEncoding,
		is_external_representation: u8,
	) -> CFTypeRef;
	pub(crate) fn CFStringGetLength(the_string: CFTypeRef) -> CFIndex;
	pub(crate) fn CFStringGetBytes(
		the_string: CFTypeRef,
		range: CFRange,
		encoding: CFStringEncoding,
		loss_byte: u8,
		is_external_representation: u8,
		buffer: *mut u8,
		max_buf_len: CFIndex,
		used_buf_len: *mut CFIndex,
	) -> CFIndex;
}

/// Owned CoreFoundation reference released via `CFRelease` on drop.
pub(crate) struct CFRef(NonNull<c_void>);

impl CFRef {
	/// Takes ownership of a newly created or copied `CFTypeRef` (Create/Copy rule).
	///
	/// # Safety
	/// `ptr` must either be null or a valid CoreFoundation object owned by the caller.
	pub(crate) unsafe fn from_owned(ptr: CFTypeRef) -> Option<Self> {
		NonNull::new(ptr.cast_mut()).map(Self)
	}

	/// Returns the raw pointer without transferring ownership.
	#[inline]
	pub(crate) fn as_ptr(&self) -> CFTypeRef {
		self.0.as_ptr().cast_const()
	}
}

impl Drop for CFRef {
	fn drop(&mut self) {
		// SAFETY: `self.0` is a valid owned CoreFoundation object.
		unsafe { CFRelease(self.as_ptr()) };
	}
}

/// Allocates an owned `CFString` from a UTF-8 Rust string slice.
pub(crate) fn cf_string_from_str(text: &str) -> Option<CFRef> {
	// SAFETY: `text.as_ptr()` is valid for `text.len()` UTF-8 bytes.
	let raw = unsafe {
		CFStringCreateWithBytes(
			ptr::null(),
			text.as_ptr(),
			text.len() as CFIndex,
			K_CF_STRING_ENCODING_UTF8,
			0,
		)
	};
	// SAFETY: `CFStringCreateWithBytes` follows the Create rule.
	unsafe { CFRef::from_owned(raw) }
}

/// Returns the UTF-16 code unit length of a `CFStringRef`.
///
/// # Safety
/// `cf` must be a valid `CFStringRef`.
pub(crate) unsafe fn cf_string_len(cf: CFTypeRef) -> CFIndex {
	// SAFETY: caller guarantees `cf` is a valid `CFStringRef`.
	unsafe { CFStringGetLength(cf) }
}

/// Converts a borrowed `CFStringRef` into an owned Rust `String`.
///
/// Returns `None` if `cf` is null or not a `CFString`.
///
/// # Safety
/// `cf` must either be null or a valid CoreFoundation object pointer.
pub(crate) unsafe fn cf_string_to_rust(cf: CFTypeRef) -> Option<String> {
	if cf.is_null() {
		return None;
	}
	// SAFETY: caller guarantees `cf` is a valid CFTypeRef.
	if unsafe { CFGetTypeID(cf) != CFStringGetTypeID() } {
		return None;
	}
	let utf16_len = unsafe { CFStringGetLength(cf) };
	if utf16_len == 0 {
		return Some(String::new());
	}
	let range = CFRange {
		location: 0,
		length: utf16_len,
	};
	let mut used_bytes: CFIndex = 0;
	let converted = unsafe {
		CFStringGetBytes(
			cf,
			range,
			K_CF_STRING_ENCODING_UTF8,
			0,
			0,
			ptr::null_mut(),
			0,
			&mut used_bytes,
		)
	};
	if converted <= 0 || used_bytes < 0 {
		return None;
	}

	let mut buf = vec![0u8; used_bytes as usize];
	let mut written: CFIndex = 0;
	let converted = unsafe {
		CFStringGetBytes(
			cf,
			range,
			K_CF_STRING_ENCODING_UTF8,
			0,
			0,
			buf.as_mut_ptr(),
			buf.len() as CFIndex,
			&mut written,
		)
	};
	if converted <= 0 || written < 0 {
		return None;
	}
	buf.truncate(written as usize);
	String::from_utf8(buf).ok()
}
