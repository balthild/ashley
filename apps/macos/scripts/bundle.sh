#!/usr/bin/env bash
#
# Builds the SwiftPM executable and assembles an unsigned macOS app bundle at
# apps/macos/build/Ashley.app. `make macos-app` supplies ARCHS and
# CONFIGURATION. The fallbacks below only apply when it is run by hand.

set -euo pipefail

macos_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
app_name="Ashley"

configuration="${CONFIGURATION:-Debug}"
archs=(${ARCHS:-arm64})

if [[ "$configuration" == "Release" ]]; then
	swift_config=release
else
	swift_config=debug
fi

arch_flags=()
for arch in "${archs[@]}"; do
	arch_flags+=(--arch "$arch")
done

swift build \
	--package-path "$macos_dir" \
	--configuration "$swift_config" \
	"${arch_flags[@]}"

bin_dir="$(
	swift build \
		--package-path "$macos_dir" \
		--configuration "$swift_config" \
		"${arch_flags[@]}" \
		--show-bin-path
)"

bin_path="$bin_dir/$app_name"
if [[ ! -x "$bin_path" ]]; then
	echo "error: built binary not found at $bin_path" >&2
	exit 1
fi

app_dir="$macos_dir/build/$app_name.app"
contents_dir="$app_dir/Contents"
macos_out_dir="$contents_dir/MacOS"

rm -rf "$app_dir"
mkdir -p "$macos_out_dir"

cp "$bin_path" "$macos_out_dir/$app_name"
chmod +x "$macos_out_dir/$app_name"
cp "$macos_dir/Info.plist" "$contents_dir/Info.plist"
plutil -lint "$contents_dir/Info.plist"
printf 'APPL????' >"$contents_dir/PkgInfo"
