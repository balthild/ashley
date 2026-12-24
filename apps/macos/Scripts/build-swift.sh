#!/usr/bin/env bash
#
# Builds the bare unsigned SwiftPM executable for macOS. `make macos-build`
# supplies ARCHS and CONFIGURATION. The fallbacks below only apply when it is
# run by hand.

set -euo pipefail

macos_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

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
