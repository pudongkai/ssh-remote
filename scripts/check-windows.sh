#!/usr/bin/env bash
# Cross-checks the workspace for Windows with cargo-xwin: `cargo xwin check`
# followed by `cargo xwin clippy -- -D warnings`, both with --all-targets.
#   scripts/check-windows.sh                    whole workspace, x86_64
#   scripts/check-windows.sh -p sshr-proto      only the given packages
#   scripts/check-windows.sh --arm64            aarch64-pc-windows-msvc
#   scripts/check-windows.sh --all-features     also check optional features
# The first run downloads the MSVC CRT and Windows SDK into cargo-xwin's cache
# (XWIN_CACHE_DIR when set), which requires accepting Microsoft's license.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=common.sh
source "$ROOT/scripts/common.sh"

ARCH_FLAG=""
PACKAGES=()
EXTRA=()
while [[ $# -gt 0 ]]; do
    case "$1" in
        --arm64) ARCH_FLAG="--arm64"; shift ;;
        --all-features) EXTRA+=("--all-features"); shift ;;
        -p|--package) PACKAGES+=("-p" "$2"); shift 2 ;;
        *) echo "unknown option: $1" >&2; exit 2 ;;
    esac
done
if [[ ${#PACKAGES[@]} -eq 0 ]]; then
    PACKAGES=(--workspace)
fi

command -v cargo-xwin >/dev/null || { log "cargo-xwin not found; run: cargo install cargo-xwin"; exit 1; }
use_llvm_tools
export XWIN_ACCEPT_LICENSE=1
TARGET="$(windows_target "$ARCH_FLAG")"

cd "$ROOT"
log "cargo xwin check ${PACKAGES[*]} --target $TARGET"
cargo xwin check "${PACKAGES[@]}" ${EXTRA[@]+"${EXTRA[@]}"} --all-targets --target "$TARGET"
log "cargo xwin clippy ${PACKAGES[*]} --target $TARGET"
cargo xwin clippy "${PACKAGES[@]}" ${EXTRA[@]+"${EXTRA[@]}"} --all-targets --target "$TARGET" -- -D warnings
log "Windows check passed ($TARGET)"
