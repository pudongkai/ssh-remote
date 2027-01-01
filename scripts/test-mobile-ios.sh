#!/usr/bin/env bash
# Runs the tests of the iOS app in a simulator. The user interface tests
# connect to crates/mobile-core/examples/fake-host.rs, which has only invented
# sessions.
#   scripts/test-mobile-ios.sh [options of xcodebuild, like -only-testing:SSHRemoteTests]
# SSHR_SIMULATOR names the simulator; "iPhone 17" by default. The app is removed
# from it first, with everything it stored there.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=common.sh
source "$ROOT/scripts/common.sh"

SIMULATOR="${SSHR_SIMULATOR:-iPhone 17}"
TMP="$(mktemp -d)"
HOST_PID=
cleanup() {
    if [[ -n "$HOST_PID" ]]; then
        kill "$HOST_PID" 2>/dev/null || true
        wait "$HOST_PID" 2>/dev/null || true
    fi
    rm -rf "$TMP"
}
trap cleanup EXIT

cd "$ROOT"
cargo build -p sshr-mobile-core --example fake-host
# The host runs until its input ends, which this script never does.
mkfifo "$TMP/input"
"$ROOT/target/debug/examples/fake-host" <"$TMP/input" >"$TMP/port" &
HOST_PID=$!
exec 3>"$TMP/input"
until [[ -s "$TMP/port" ]]; do
    kill -0 "$HOST_PID" 2>/dev/null || { log "the fake host did not start"; exit 1; }
    sleep 0.1
done
log "the fake host listens on port $(<"$TMP/port")"

xcrun simctl bootstatus "$SIMULATOR" -b >/dev/null
xcrun simctl uninstall "$SIMULATOR" com.sshr.ios

# Variables with this prefix reach the tests, without it.
TEST_RUNNER_SSHR_FAKE_PORT="$(<"$TMP/port")" xcodebuild test \
    -project mobile/ios/SSHRemote.xcodeproj -scheme SSHRemote -derivedDataPath target/mobile/ios-build -jobs 4 \
    -parallel-testing-enabled NO -destination "platform=iOS Simulator,name=$SIMULATOR" "$@"
