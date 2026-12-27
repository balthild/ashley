#!/usr/bin/env bash
#
# Assembles an unsigned macOS app bundle at apps/macos/build/Ashley.app from the
# already-built SwiftPM executable. `make macos-app` runs `macos-build` first
# and supplies ARCHS, CONFIGURATION, SEMVER, and BUILD_NUMBER. The fallbacks
# below only apply when it is run by hand.

set -euo pipefail

macos_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
root="$(cd "$macos_dir/../.." && pwd)"
app_name="Ashley"

configuration="${CONFIGURATION:-Debug}"
archs=(${ARCHS:-arm64})
semver="${SEMVER:-$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -1)}"
semver="${semver:-0.0.0}"
build_number="${BUILD_NUMBER:-$(git -C "$root" rev-list --count HEAD 2>/dev/null || echo 1)}"

if [[ "$configuration" == "Release" ]]; then
	swift_config=release
else
	swift_config=debug
fi

arch_flags=()
for arch in "${archs[@]}"; do
	arch_flags+=(--arch "$arch")
done

bin_dir="$(
	swift build \
		--package-path "$macos_dir" \
		--configuration "$swift_config" \
		"${arch_flags[@]}" \
		--show-bin-path
)"

bin_path="$bin_dir/$app_name"
if [[ ! -x "$bin_path" ]]; then
	echo "error: built binary not found at $bin_path (run 'make macos-build' first)" >&2
	exit 1
fi

icon_src="$root/assets/icon.png"
icon_script="$macos_dir/Scripts/make-icns.swift"
if [[ ! -f "$icon_src" ]]; then
	echo "error: app icon not found at $icon_src" >&2
	exit 1
fi

icon_cache="$macos_dir/build/AppIcon.icns"
mkdir -p "$(dirname "$icon_cache")"
if [[ ! -f "$icon_cache" || "$icon_src" -nt "$icon_cache" || "$icon_script" -nt "$icon_cache" ]]; then
	swift "$icon_script" "$icon_src" "$icon_cache"
fi

status_icon_src="$root/assets/symbol.svg"
status_icon_script="$macos_dir/Scripts/make-status-icon.swift"
if [[ ! -f "$status_icon_src" ]]; then
	echo "error: status bar icon not found at $status_icon_src" >&2
	exit 1
fi

status_icon_cache="$macos_dir/build/StatusBarIcon.pdf"
if [[ ! -f "$status_icon_cache" || "$status_icon_src" -nt "$status_icon_cache" || "$status_icon_script" -nt "$status_icon_cache" ]]; then
	swift "$status_icon_script" "$status_icon_src" "$status_icon_cache"
fi

app_dir="${APP_BUNDLE:-$macos_dir/build/$app_name.app}"
contents_dir="$app_dir/Contents"
macos_out_dir="$contents_dir/MacOS"
resources_out_dir="$contents_dir/Resources"

rm -rf "$app_dir"
mkdir -p "$macos_out_dir" "$resources_out_dir"

cp "$bin_path" "$macos_out_dir/$app_name"
chmod +x "$macos_out_dir/$app_name"
cp "$icon_cache" "$resources_out_dir/AppIcon.icns"
cp "$status_icon_cache" "$resources_out_dir/StatusBarIcon.pdf"
cp "$macos_dir/Info.plist" "$contents_dir/Info.plist"
/usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString $semver" "$contents_dir/Info.plist"
/usr/libexec/PlistBuddy -c "Set :CFBundleVersion $build_number" "$contents_dir/Info.plist"
plutil -lint "$contents_dir/Info.plist"
printf 'APPL????' >"$contents_dir/PkgInfo"
