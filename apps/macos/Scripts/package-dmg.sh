#!/usr/bin/env bash
#
# Packages a signed macOS app bundle into a drag-to-install DMG under
# apps/macos/build/dist/. `make macos-package` runs `macos-sign` first and
# supplies SEMVER (and optionally MKDMG).
#
#   apps/macos/Scripts/package-dmg.sh [app-bundle] [output-dmg]

set -euo pipefail

macos_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
root="$(cd "$macos_dir/../.." && pwd)"
app_name="Ashley"

semver="${SEMVER:-$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -1)}"
semver="${semver:-0.0.0}"

app_bundle="${1:-$macos_dir/build/$app_name.app}"
output_dmg="${2:-$macos_dir/build/dist/$app_name-v$semver.dmg}"

if [[ ! -d "$app_bundle" ]]; then
	echo "error: app bundle not found at $app_bundle (run 'make macos-sign' first)" >&2
	exit 1
fi

out_dir="$(dirname "$output_dmg")"
mkdir -p "$out_dir"

bg_png="$out_dir/dmg-background.png"
swift "$macos_dir/Scripts/dmg-background.swift" "$bg_png"

if [[ -n "${MKDMG:-}" ]]; then
	mkdmg_cmd=("$MKDMG")
elif command -v mkdmg >/dev/null 2>&1; then
	mkdmg_cmd=(mkdmg)
elif command -v nix >/dev/null 2>&1; then
	mkdmg_cmd=(nix run "github:balthild/mkdmg#mkdmg-bin" --)
else
	echo "error: 'mkdmg' not found on PATH and 'nix' is unavailable. Install mkdmg or set MKDMG." >&2
	exit 1
fi

"${mkdmg_cmd[@]}" \
	--volname "$app_name" \
	--background "$bg_png" \
	--window-size 600,400 \
	--window-position 400,400 \
	--icon "$app_name.app:150,190" \
	--app-drop-link 450,190 \
	--output "$output_dmg" \
	"$app_bundle"

echo "Created $output_dmg"
