#!/bin/bash
set -eu
cd "$(dirname "$0")"
tmp=$(mktemp -d)
trap 'rm -f "$tmp/probe"; rmdir "$tmp"' EXIT
sources=()
for file in ../../../Sources/*.swift; do
  if [[ "${file##*/}" != main.swift ]]; then sources+=("$file"); fi
done
swiftc -parse-as-library -module-cache-path "${TMPDIR:-/tmp}/gsh-inspector-swift-cache" "${sources[@]}" ./*.swift -o "$tmp/probe"
"$tmp/probe" "$@"
