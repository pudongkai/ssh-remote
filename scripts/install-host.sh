#!/usr/bin/env bash
# Installs the host from this source checkout: builds the app, copies
# SSHRemote.app to ~/Applications and runs its `sshr host install`, which
# writes the com.sshr.host LaunchAgent and (re)starts the service.
# Safe to run repeatedly. Options (e.g. --adhoc) are passed to build-apps.sh.
# --uninstall runs `sshr host uninstall` and removes the app (logs are kept).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP_DEST="$HOME/Applications/SSHRemote.app"
EXE="$APP_DEST/Contents/MacOS/sshr"

# shellcheck source=common.sh
source "$ROOT/scripts/common.sh"

install() {
    "$ROOT/scripts/build-apps.sh" "$@"
    log "installing $APP_DEST"
    mkdir -p "$(dirname "$APP_DEST")"
    rm -rf "$APP_DEST"
    # ditto keeps the bundle's code signature intact.
    ditto "$ROOT/target/SSHRemote.app" "$APP_DEST"
    "$EXE" host install
    cat >&2 <<MSG

Installed. First time only: open $APP_DEST in Finder (or run: open "$APP_DEST")
and click 启用被控 to request Screen Recording and Accessibility, enable
SSHRemote in System Settings -> Privacy & Security, then click the button
once more.
MSG
}

uninstall() {
    if [[ -x "$EXE" ]]; then
        "$EXE" host uninstall
    else
        log "$EXE not found, skipping service removal"
    fi
    log "removing $APP_DEST"
    rm -rf "$APP_DEST"
}

if [[ "${1:-}" == "--uninstall" ]]; then
    uninstall
else
    install "$@"
fi
