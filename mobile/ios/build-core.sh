#!/bin/bash
# Build phase of the target SshrCore. The settings Xcode passes on are for the
# app and would break the Rust programs that run on this computer.
set -euo pipefail
exec env -i HOME="$HOME" USER="${USER:-}" TMPDIR="${TMPDIR:-/tmp}" LANG=en_US.UTF-8 \
    PATH="$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin" \
    CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}" ${DEVELOPER_DIR:+DEVELOPER_DIR="$DEVELOPER_DIR"} \
    "$SRCROOT/../../scripts/build-mobile-ios.sh" "$PLATFORM_NAME"
