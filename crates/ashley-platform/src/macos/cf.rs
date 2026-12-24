//! Minimal RAII wrappers around macOS CoreFoundation types.
//!
//! Keeps `ashley-platform` free of heavy Objective-C/CoreFoundation bindings
//! while guaranteeing every owned `CFTypeRef` is released via `CFRelease`.

use core::ffi::c_void;
use core::ptr::{self, NonNull};

pub(crate) type CFTypeRef = *const c_void;
pub(crate) type CFIndex = isize;
pub(crate) type CFStringEncoding = u32;
pub(crate) type CFNumberType = isize;

/// UTF-8 encoding constant (`kCFStringEncodingUTF8`).
pub(crate) const K_CF_STRING_ENCODING_UTF8: CFStringEncoding = 0x0800_0100;
/// Signed 64-bit integer number type (`kCFNumberSInt64Type`).
pub(crate) const K_CF_NUMBER_SINT64_TYPE: CFNumberType = 4;

/// CoreFoundation `CFRange` measured in UTF-16 code units for `CFString`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct CFRange {
	pub(crate) location: CFIndex,
	pub(crate) length: CFIndex,
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
	pub(crate) static kCFBooleanTrue: CFTypeRef;
	pub(crate) static kCFBooleanFalse: CFTypeRef;
	pub(crate) static kCFTypeDictionaryKeyCallBacks: c_void;
	pub(crate) static kCFTypeDictionaryValueCallBacks: c_void;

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

	pub(crate) fn CFArrayGetTypeID() -> usize;
	pub(crate) fn CFArrayGetCount(the_array: CFTypeRef) -> CFIndex;
	pub(crate) fn CFArrayGetValueAtIndex(the_array: CFTypeRef, idx: CFIndex) -> CFTypeRef;

	pub(crate) fn CFDictionaryGetTypeID() -> usize;
	pub(crate) fn CFDictionaryCreate(
		allocator: CFTypeRef,
		keys: *const CFTypeRef,
		values: *const CFTypeRef,
		num_values: CFIndex,
		key_callbacks: *const c_void,
		value_callbacks: *const c_void,
	) -> CFTypeRef;
	pub(crate) fn CFDictionaryGetValue(the_dict: CFTypeRef, key: CFTypeRef) -> CFTypeRef;

	pub(crate) fn CFNumberGetTypeID() -> usize;
	pub(crate) fn CFNumberGetValue(
		number: CFTypeRef,
		the_type: CFNumberType,
		value_ptr: *mut c_void,
	) -> u8;

	pub(crate) fn CFBooleanGetTypeID() -> usize;
	pub(crate) fn CFBooleanGetValue(boolean: CFTypeRef) -> u8;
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

/// Reads an `i64` from a borrowed `CFNumberRef`.
///
/// # Safety
/// `cf` must either be null or a valid CoreFoundation object pointer.
pub(crate) unsafe fn cf_number_to_i64(cf: CFTypeRef) -> Option<i64> {
	if cf.is_null() {
		return None;
	}
	if unsafe { CFGetTypeID(cf) != CFNumberGetTypeID() } {
		return None;
	}
	let mut out: i64 = 0;
	let ok = unsafe { CFNumberGetValue(cf, K_CF_NUMBER_SINT64_TYPE, (&raw mut out).cast()) };
	(ok != 0).then_some(out)
}

/// Reads a `bool` from a borrowed `CFBooleanRef`.
///
/// # Safety
/// `cf` must either be null or a valid CoreFoundation object pointer.
pub(crate) unsafe fn cf_bool_to_rust(cf: CFTypeRef) -> Option<bool> {
	if cf.is_null() {
		return None;
	}
	if unsafe { CFGetTypeID(cf) != CFBooleanGetTypeID() } {
		return None;
	}
	Some(unsafe { CFBooleanGetValue(cf) != 0 })
}

/// Returns the number of elements in a borrowed `CFArrayRef`, or `None` if not an array.
///
/// # Safety
/// `cf` must either be null or a valid CoreFoundation object pointer.
pub(crate) unsafe fn cf_array_len(cf: CFTypeRef) -> Option<CFIndex> {
	if cf.is_null() {
		return None;
	}
	if unsafe { CFGetTypeID(cf) != CFArrayGetTypeID() } {
		return None;
	}
	Some(unsafe { CFArrayGetCount(cf) })
}

/// Returns the element at `idx` from a borrowed `CFArrayRef`.
///
/// # Safety
/// `cf` must be a valid `CFArrayRef` and `0 <= idx < CFArrayGetCount(cf)`.
pub(crate) unsafe fn cf_array_get(cf: CFTypeRef, idx: CFIndex) -> CFTypeRef {
	unsafe { CFArrayGetValueAtIndex(cf, idx) }
}

/// Looks up `key` in a borrowed `CFDictionaryRef`.
///
/// # Safety
/// `dict` must either be null or a valid CoreFoundation object pointer, and `key`
/// must be a valid `CFTypeRef`.
pub(crate) unsafe fn cf_dict_get(dict: CFTypeRef, key: CFTypeRef) -> CFTypeRef {
	if dict.is_null() {
		return ptr::null();
	}
	if unsafe { CFGetTypeID(dict) != CFDictionaryGetTypeID() } {
		return ptr::null();
	}
	unsafe { CFDictionaryGetValue(dict, key) }
}

/// Builds a single-entry owned `CFDictionary`.
///
/// # Safety
/// `key` and `value` must be valid `CFTypeRef` pointers.
pub(crate) unsafe fn cf_dict_single(key: CFTypeRef, value: CFTypeRef) -> Option<CFRef> {
	unsafe { cf_dict_from_pairs(&[(key, value)]) }
}

/// Builds an owned `CFDictionary` from key-value `CFTypeRef` pairs.
///
/// # Safety
/// Every key and value pointer in `pairs` must be a valid `CFTypeRef`.
pub(crate) unsafe fn cf_dict_from_pairs(pairs: &[(CFTypeRef, CFTypeRef)]) -> Option<CFRef> {
	let keys: Vec<CFTypeRef> = pairs.iter().map(|(k, _)| *k).collect();
	let values: Vec<CFTypeRef> = pairs.iter().map(|(_, v)| *v).collect();
	let raw = unsafe {
		CFDictionaryCreate(
			ptr::null(),
			keys.as_ptr(),
			values.as_ptr(),
			pairs.len() as CFIndex,
			&raw const kCFTypeDictionaryKeyCallBacks,
			&raw const kCFTypeDictionaryValueCallBacks,
		)
	};
	unsafe { CFRef::from_owned(raw) }
}
