# Shared helpers for the scripts in this directory; source it, don't run it.
# Callers set ROOT to the repository root.

log() { echo "==> $*" >&2; }

workspace_version() {
    sed -n '/^\[workspace.package\]/,/^\[/s/^version *= *"\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -n 1
}

# Puts LLVM's clang-cl, llvm-rc and llvm-readobj on PATH for the Windows
# cross builds: Homebrew's llvm on macOS (Apple's toolchain does not ship
# them), the newest /usr/lib/llvm-<n> on Debian/Ubuntu, where only some of
# the tools get unversioned names in /usr/bin.
use_llvm_tools() {
    local prefix
    for prefix in /opt/homebrew/opt/llvm /usr/local/opt/llvm $(ls -d /usr/lib/llvm-* 2>/dev/null | sort -t- -k2 -n -r); do
        if [[ -x "$prefix/bin/clang-cl" ]]; then
            export PATH="$prefix/bin:$PATH"
            return 0
        fi
    done
    command -v clang-cl >/dev/null || { log "clang-cl not found; run: brew install llvm (macOS) or apt install clang clang-tools llvm lld (Ubuntu)"; return 1; }
}

# Target triple for the Windows builds: x86_64 by default, aarch64 with --arm64.
windows_target() {
    if [[ "${1:-}" == "--arm64" ]]; then
        echo aarch64-pc-windows-msvc
    else
        echo x86_64-pc-windows-msvc
    fi
}

# Writes the bindings of the mobile library for a language (swift or kotlin)
# to a new directory. They are read from a build for this computer, so they
# do not depend on the mobile targets.
generate_mobile_bindings() {
    local language="$1" out="$2" library
    rm -rf "$out"
    library="$(cargo build -p sshr-mobile-core --lib --message-format=json-render-diagnostics |
        sed -nE 's/.*"([^"]*libsshr_mobile_core\.(dylib|so))".*/\1/p' | tail -n 1)"
    [[ -n "$library" ]] || { log "the build produced no shared library"; return 1; }
    cargo run -q -p sshr-mobile-core --features bindgen --bin uniffi-bindgen -- \
        generate "$library" --language "$language" --no-format --out-dir "$out"
}
