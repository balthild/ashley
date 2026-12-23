//! Generates the C header from the items this crate exports.
//!
//! The file is written into `include/` rather than `OUT_DIR` so that the Swift
//! side can point at a fixed path and the header shows up in a diff when the
//! ABI changes.

use std::path::PathBuf;

fn main() {
	println!("cargo:rerun-if-changed=src");
	println!("cargo:rerun-if-changed=Cargo.toml");

	let base = std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR should be set");
	let base = PathBuf::from(base);

	cbindgen::Builder::new()
		.with_crate(&base)
		.with_language(cbindgen::Language::C)
		.with_pragma_once(true)
		.with_cpp_compat(true)
		.with_header("/* Generated with cbindgen. Do not edit. */")
		.generate()
		.expect("generate the C header")
		.write_to_file(base.join("include/ashley_ffi.h"));
}
