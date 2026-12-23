#!/usr/bin/env bash
#
# Builds the Rust static library for macOS into
# apps/macos/build/lib/libashley_ffi.a and regenerates UniFFI Swift bindings
# under apps/macos/build/generated/. `make macos-rust` supplies ARCHS and
# CONFIGURATION. The fallbacks below only apply when it is run by hand.

set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"

cargo="${CARGO:-cargo}"
if ! command -v "$cargo" >/dev/null; then
	echo "Error: 'cargo' command not found. Set CARGO to its path" >&2
	exit 1
fi

configuration="${CONFIGURATION:-Debug}"
archs=(${ARCHS:-arm64})

if [[ "$configuration" == "Release" ]]; then
	cargo_profile=release
	cargo_flag=--release
else
	cargo_profile=debug
	cargo_flag=
fi

slices=()
for arch in "${archs[@]}"; do
	case "$arch" in
		arm64)
			target=aarch64-apple-darwin
			;;
		x86_64)
			target=x86_64-apple-darwin
			;;
		*)
			echo "error: unsupported arch $arch" >&2
			exit 1
			;;
	esac

	(
		cd "$root" && "$cargo" build \
			--package ashley-ffi \
			--target "$target" \
			${cargo_flag:+"$cargo_flag"}
	)

	slices+=("$root/target/$target/$cargo_profile/libashley_ffi.a")
done

out_dir="$root/apps/macos/build/lib"
mkdir -p "$out_dir"

lipo -create "${slices[@]}" -output "$out_dir/libashley_ffi.a"

# Generate Swift bindings from the first single-architecture slice (universal
# archives are not parsed directly by uniffi-bindgen).
generated_root="$root/apps/macos/build/generated"
tmp_dir="$generated_root/.tmp"
c_dir="$generated_root/CAshley"
swift_dir="$generated_root/AshleyFFI"

rm -rf "$tmp_dir" "$c_dir" "$swift_dir"
mkdir -p "$tmp_dir" "$c_dir" "$swift_dir"

(
	cd "$root" && "$cargo" run \
		--package ashley-ffi \
		--features bindgen-cli \
		--bin uniffi-bindgen -- \
		generate \
		--library "${slices[0]}" \
		--language swift \
		--out-dir "$tmp_dir"
)

mv "$tmp_dir/ashley_ffiFFI.h" "$c_dir/ashley_ffiFFI.h"
mv "$tmp_dir/ashley_ffiFFI.modulemap" "$c_dir/module.modulemap"
mv "$tmp_dir/ashley_ffi.swift" "$swift_dir/ashley_ffi.swift"
rm -rf "$tmp_dir"
