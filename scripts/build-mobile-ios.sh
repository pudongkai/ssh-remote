#!/usr/bin/env bash
# Builds the library of the iOS app from crates/mobile-core; the Xcode project
# in mobile/ios runs this for the platform it builds for.
#   scripts/build-mobile-ios.sh [iphoneos|iphonesimulator]...   both by default
#   target/mobile/ios/<platform>/libsshr_mobile_core.a   static library
#   target/mobile/ios/include/                           C interface, for the Swift compiler
#   target/mobile/ios/swift/SshrCore.swift               Swift API, compiled as part of the app
# Needs Xcode.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=common.sh
source "$ROOT/scripts/common.sh"

OUT="$ROOT/target/mobile/ios"
# Oldest supported iOS; the app's deployment target must not be lower.
export IPHONEOS_DEPLOYMENT_TARGET=16.0

[[ $# -gt 0 ]] || set -- iphoneos iphonesimulator
cd "$ROOT"

rust_target() {
    case "$1" in
        iphoneos) echo aarch64-apple-ios ;;
        iphonesimulator) echo aarch64-apple-ios-sim ;;
        *) echo "usage: $0 [iphoneos|iphonesimulator]..." >&2; return 2 ;;
    esac
}

# An unchanged file keeps its date, so that Xcode does not compile the app again.
install_file() {
    cmp -s "$1" "$2" && return
    mkdir -p "$(dirname "$2")"
    cp "$1" "$2"
}

for platform in "$@"; do
    target="$(rust_target "$platform")"
    rustup target list --installed | grep -qx "$target" || rustup target add "$target"
    log "building for $target"
    cargo rustc -p sshr-mobile-core --lib --crate-type staticlib --release --target "$target"
    install_file "target/$target/release/libsshr_mobile_core.a" "$OUT/$platform/libsshr_mobile_core.a"
done

log "generating the Swift API"
# Its own directory, because Xcode and this script may run at the same time.
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
GENERATED="$TMP/swift"
generate_mobile_bindings swift "$GENERATED"
install_file "$GENERATED/SshrCore.swift" "$OUT/swift/SshrCore.swift"
install_file "$GENERATED/SshrCoreFFI.h" "$OUT/include/SshrCoreFFI.h"
# The name under which the compiler finds a module in a header directory.
install_file "$GENERATED/SshrCoreFFI.modulemap" "$OUT/include/module.modulemap"
log "built $OUT"
