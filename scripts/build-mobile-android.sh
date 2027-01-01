#!/usr/bin/env bash
# Builds the library of the Android app from crates/mobile-core:
#   target/mobile/android/jniLibs/<abi>/libsshr_mobile_core.so   arm64-v8a (devices), x86_64 (emulators)
#   target/mobile/android/kotlin                                 Kotlin API; the app also needs JNA
# Needs cargo-ndk and the Android NDK (ANDROID_NDK_HOME or ANDROID_HOME).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=common.sh
source "$ROOT/scripts/common.sh"

OUT="$ROOT/target/mobile/android"
# Oldest supported Android (8.0); the app's minSdk must not be lower.
API_LEVEL=26

[[ $# -eq 0 ]] || { echo "usage: $0" >&2; exit 2; }
cargo ndk --version >/dev/null 2>&1 || { log "cargo-ndk not found; run: cargo install cargo-ndk"; exit 1; }
[[ -n "${ANDROID_NDK_HOME:-}${ANDROID_HOME:-}" ]] || { log "set ANDROID_NDK_HOME or ANDROID_HOME"; exit 1; }
cd "$ROOT"
rustup target add aarch64-linux-android x86_64-linux-android

rm -rf "$OUT/jniLibs"
log "building for arm64-v8a and x86_64"
CARGO_PROFILE_RELEASE_STRIP=symbols cargo ndk --target arm64-v8a --target x86_64 --platform "$API_LEVEL" \
    --output-dir "$OUT/jniLibs" rustc -p sshr-mobile-core --lib --crate-type cdylib --release

log "generating the Kotlin API"
generate_mobile_bindings kotlin "$OUT/kotlin"
log "built $OUT"
