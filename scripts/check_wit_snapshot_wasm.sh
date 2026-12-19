#!/usr/bin/env bash
# Build wit-snapshot for wasm32 without reqwest, then run the wasmtime fixture host.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"

# Without rustup (e.g. the Nix dev shell) the toolchain already ships the target.
if command -v rustup >/dev/null 2>&1 && ! rustup target list --installed | grep -qx 'wasm32-unknown-unknown'; then
  rustup target add wasm32-unknown-unknown
fi

echo "==> cargo check wit-snapshot (wasm32, no default features / no reqwest)"
cargo check --locked -p wit-snapshot --target wasm32-unknown-unknown --no-default-features

echo "==> cargo build wit-snapshot wasm32 module"
cargo build --locked -p wit-snapshot --target wasm32-unknown-unknown --no-default-features

wasm="${CARGO_TARGET_DIR:-$root/target}/wasm32-unknown-unknown/debug/wit_snapshot.wasm"
if [[ ! -f "$wasm" ]]; then
  echo "missing $wasm" >&2
  exit 1
fi

# Guard: wasm build must not pull reqwest into the dependency graph for this target.
echo "==> ensure reqwest is not a wasm32 dependency"
if cargo tree --locked -p wit-snapshot --target wasm32-unknown-unknown --no-default-features -i reqwest >/dev/null 2>&1; then
  echo "reqwest must not appear in wit-snapshot wasm32 dependency tree" >&2
  cargo tree --locked -p wit-snapshot --target wasm32-unknown-unknown --no-default-features -i reqwest || true
  exit 1
fi
echo "reqwest: not present (ok)"

echo "==> stage wasm next to browser demo (optional local use)"
cp "$wasm" "$root/crates/wit-snapshot/demo/browser/wit_snapshot.wasm"

echo "==> wasmtime fixture smoke (module runs; not browser-ready)"
cargo run --locked -p wit-snapshot --features wasmtime-fixture --bin wit-snapshot-wasmtime-fixture -- "$wasm"

echo "==> host repo-cache unit tests (hit / miss / expiry / independent TTL)"
node --test "$root/crates/wit-snapshot/demo/browser/repo-cache.test.js"

echo "check_wit_snapshot_wasm: ok"
