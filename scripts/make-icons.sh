#!/usr/bin/env bash
# Regenerates packaging/icons/Client.{png,icns,ico} and the icon of the iOS app
# from scripts/make-icons.swift.
# The generated files are checked in, so builds don't need to run this.
#   scripts/make-icons.sh            everything
#   scripts/make-icons.sh --ico-only only Client.ico, from the checked-in Client.png
#   scripts/make-icons.sh --ios-only only the icon of the iOS app
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT="$ROOT/packaging/icons"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

# Every size/scale pair iconutil expects in an .iconset.
make_icns() {
    local name="$1"
    local master="$TMP/$name.png" set="$TMP/$name.iconset"
    swift "$ROOT/scripts/make-icons.swift" "$master"
    mkdir -p "$set"
    for px in 16 32 128 256 512; do
        sips -z "$px" "$px" "$master" --out "$set/icon_${px}x${px}.png" >/dev/null
        sips -z $((px * 2)) $((px * 2)) "$master" --out "$set/icon_${px}x${px}@2x.png" >/dev/null
    done
    iconutil -c icns "$set" -o "$OUT/$name.icns"
    cp "$master" "$OUT/$name.png"
    echo "==> $OUT/$name.icns" >&2
}

# Windows icon: the sizes Explorer, the taskbar and the Start menu pick from,
# packed as PNG entries by make-ico.py.
make_ico() {
    local name="$1"
    local master="$OUT/$name.png" pngs=()
    for px in 16 24 32 48 64 128 256; do
        sips -z "$px" "$px" "$master" --out "$TMP/$name-$px.png" >/dev/null
        pngs+=("$TMP/$name-$px.png")
    done
    python3 "$ROOT/scripts/make-ico.py" "$OUT/$name.ico" "${pngs[@]}"
    echo "==> $OUT/$name.ico" >&2
}

make_ios() {
    local out="$ROOT/mobile/ios/SSHRemote/Assets.xcassets/AppIcon.appiconset/AppIcon.png"
    swift "$ROOT/scripts/make-icons.swift" "$out" --full
    echo "==> $out" >&2
}

mkdir -p "$OUT"
case "${1:-}" in
    "") make_icns Client; make_ico Client; make_ios ;;
    --ico-only) make_ico Client ;;
    --ios-only) make_ios ;;
    *) echo "usage: $0 [--ico-only|--ios-only]" >&2; exit 2 ;;
esac
