#!/bin/bash
# Build phase of the app: gives it the version of the whole project.
set -euo pipefail
ROOT="$SRCROOT/../.."
source "$ROOT/scripts/common.sh"
version="$(workspace_version)"
IFS=. read -r major minor patch <<<"$version"
plist="$TARGET_BUILD_DIR/$INFOPLIST_PATH"
/usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString $version" \
    -c "Set :CFBundleVersion $((major * 1000000 + minor * 1000 + patch))" "$plist"
