#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")"
out="$PWD/build"
mkdir -p "$out"
[[ ! -e "$out/.previous-release" ]] || { echo "Previous build interrupted" >&2; exit 1; }
stage=$(mktemp -d "$out/.stage.XXXXXX")
trap 'rm -rf "$stage"' EXIT
mkdir "$stage/release"
bash GSH/build.sh "$stage/release"
cargo build --locked --release --manifest-path GSH/core-rs/Cargo.toml --target-dir "$stage/rust" --bin gsh-mcp
cp "$stage/rust/release/gsh-mcp" "$stage/release/"
if [[ "${1:-}" != --mcp-only ]]; then
cp -R DSH/visual-context "$stage/plugin"
(
  cd "$stage/plugin"
  for tool in Views Sketch; do
    swiftc -O -module-cache-path "$stage/cache" "$tool.swift" -o "gsh-$(echo "$tool" | tr '[:upper:]' '[:lower:]')"
  done
  npm pack --offline --ignore-scripts --silent --cache "$stage/npm" --pack-destination "$stage/release"
)
# Check the files consumers actually get, including the native helper path.
tar -xzf "$stage/release"/dsh-gsh-visual-context-*.tgz -C "$stage"
(
  cd "$stage/package"
  GSH_HOME="$stage/release" node --input-type=module <<'JS'
import {accessSync, constants} from 'node:fs'
import {helper} from './discovery.mjs'
import './index.mjs'
import './cooperation.mjs'
for (const file of [helper, './gsh-sketch', './gsh-views']) accessSync(file, constants.X_OK)
JS
)
# Keep local source-mode tests on the same helpers shipped in the plugin.
cp "$stage/package"/gsh-{views,sketch} DSH/visual-context/
fi
python3 GSH/package-mac.py "$stage/release"
unzip -q "$stage/release"/GSH-macOS-*.zip -d "$stage/mac"
(
  cd "$stage/mac"
  unset GSH_HOME
  test -x 'GSH Studio.app/Contents/MacOS/GSHInspector'
  python3 - <<'PY'
import subprocess, json
request = json.dumps(dict(jsonrpc='2.0',id=1,method='tools/list'))+'\n'
reply = subprocess.check_output(['./gsh-mcp'],input=request,text=True,timeout=10)
names = [t['name'] for t in json.loads(reply)['result']['tools']]
if not {'vision','screen','control'} <= set(names):
    raise SystemExit(f'Unexpected MCP tools: {names}')
PY
)
cp -R DSH/skills "$stage/release/skills"
if [[ -e "$out/release" ]]; then
  [[ -f "$out/release/GSH Studio.app/Contents/Info.plist" ]] || { echo "Unexpected build/release contents" >&2; exit 1; }
  mv "$out/release" "$out/.previous-release"
fi
if ! mv "$stage/release" "$out/release"; then
  mv "$out/.previous-release" "$out/release"
  exit 1
fi
if [[ -d "$out/.previous-release" ]]; then mv "$out/.previous-release" "$stage/old"; fi
echo "$out/release"
