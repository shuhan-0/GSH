#!/bin/bash
set -euo pipefail
out="${1:-$(dirname "$0")/build}/GSH Studio.app"
if [[ "$out" != /* ]]; then out="$PWD/$out"; fi
cd "$(dirname "$0")"
cache="${TMPDIR:-/tmp}/gsh-inspector-swift-cache"
mkdir -p "$out/Contents/"{MacOS,Resources} "$cache"
sources=(Sources/*.swift)
if [[ "${2:-}" == --tests ]]; then sources+=(-D GSH_TESTS Tests/*.swift); fi
swiftc -swift-version 5 -target "$(uname -m)-apple-macosx14.0" -O -module-cache-path "$cache" "${sources[@]}" -o "$out/Contents/MacOS/GSHInspector"
cp Info.plist "$out/Contents/"
cp Sources/Canvas.metal "$out/Contents/Resources/"
codesign --force --sign - "$out"
codesign --verify --strict "$out"
echo "$out"
