#!/bin/bash
# macOS 14.4+ with a graphical login session, Metal and Python 3.
set -euo pipefail
bundle="${1:-$(dirname "$0")/build/GSH Studio.app}"
if [[ "$bundle" != /* ]]; then bundle="$PWD/$bundle"; fi
cd "$(dirname "$0")"
codesign --verify --strict "$bundle"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
bash build.sh "$tmp" --tests
app="$tmp/GSH Studio.app/Contents/MacOS/GSHInspector"
"$app" --test
if [[ "${2:-}" == "--headless" ]]; then exit 0; fi
"$app" --window-test
"$app" --acceptance --isolated
python3 -B Tests/e2e.py "$app"
if [[ -x ../DSH/skills/gsh/scripts/gsh ]]; then
  python3 -B Tests/vision.py "$app"
  python3 -B ../DSH/test_observe.py
  python3 -B ../DSH/test_bridge.py "$app"
fi
