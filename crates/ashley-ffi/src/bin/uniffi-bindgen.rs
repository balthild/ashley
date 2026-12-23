//! Generates native language bindings (Swift, and later C#) from the compiled
//! `ashley-ffi` archive using UniFFI's CLI entry point.

fn main() {
	uniffi::uniffi_bindgen_main();
}
