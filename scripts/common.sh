# Shared helpers for the scripts in this directory; source it, don't run it.
# Callers set ROOT to the repository root.

log() { echo "==> $*" >&2; }

workspace_version() {
    sed -n '/^\[workspace.package\]/,/^\[/s/^version *= *"\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -n 1
}
