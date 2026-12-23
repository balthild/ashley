#!/usr/bin/env bash
#
# Builds the Rust static library for macOS into
# apps/macos/build/lib/libashley_ffi.a. `make macos-rust` supplies ARCHS and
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
