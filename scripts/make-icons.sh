#!/usr/bin/env bash
# Regenerates packaging/icons/{Host,Client}.icns from scripts/make-icons.swift.
# The .icns files are checked in, so builds don't need to run this.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT="$ROOT/packaging/icons"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

# Every size/scale pair iconutil expects in an .iconset.
make_icns() {
    local kind="$1" name="$2"
    local master="$TMP/$kind.png" set="$TMP/$name.iconset"
    swift "$ROOT/scripts/make-icons.swift" "$kind" "$master"
    mkdir -p "$set"
    for px in 16 32 128 256 512; do
        sips -z "$px" "$px" "$master" --out "$set/icon_${px}x${px}.png" >/dev/null
        sips -z $((px * 2)) $((px * 2)) "$master" --out "$set/icon_${px}x${px}@2x.png" >/dev/null
    done
    iconutil -c icns "$set" -o "$OUT/$name.icns"
    cp "$master" "$OUT/$name.png"
    echo "==> $OUT/$name.icns" >&2
}

mkdir -p "$OUT"
make_icns host Host
make_icns client Client
