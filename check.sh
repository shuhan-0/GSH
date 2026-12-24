#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/DSH/visual-context"
node --test ../../GSH/Tests/context.test.mjs ../../GSH/Tests/mcp.test.mjs ../../GSH/Tests/local.test.mjs
for test in cooperation listener program program-native report hand feedback discovery launch desktop; do
  node "$test-test.mjs"
done
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cp tail.mjs views.mjs sketch.mjs hand.mjs "$tmp/"
swiftc -module-cache-path "$tmp/cache" Views.swift -o "$tmp/gsh-views"
node views-test.mjs "$tmp"
