#!/usr/bin/env bash
# Installs the sshr client from this source checkout with cargo install
# (into ~/.cargo/bin, or --root DIR, e.g. --root ~/.local). Options are passed to cargo.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cargo install --locked --path "$ROOT/crates/client" --bin sshr "$@"
