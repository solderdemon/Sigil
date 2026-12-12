#!/usr/bin/env bash
# Build the npm package for the web repo. Output: crates/sigil-wasm/pkg
# Usage: scripts/build-wasm.sh [--cpu-only] [extra wasm-pack args]
set -euo pipefail
cd "$(dirname "$0")/.."
command -v wasm-pack >/dev/null || { echo "install wasm-pack: cargo install wasm-pack" >&2; exit 1; }

features=()
if [[ "${1:-}" == "--cpu-only" ]]; then features=(--no-default-features); shift; fi

wasm-pack build crates/sigil-wasm --release --target web --scope sigil "$@" -- "${features[@]}"
echo "npm package ready in crates/sigil-wasm/pkg"
