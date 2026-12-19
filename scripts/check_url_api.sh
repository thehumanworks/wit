#!/usr/bin/env bash
# Test the current sources without updating committed deployment artifacts.
set -euo pipefail
cd "$(dirname "$0")/.."
api=showcase/url-api
diff -r "$api/lib" "$api/public/lib"

tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
mkdir -p "$tmp/$api"
cp -R "$api"/{lib,public,tests,package.json} "$tmp/$api/"
ln -s "$PWD/crates" "$tmp/crates"

cargo build --locked -p wit-snapshot --release --target wasm32-unknown-unknown --no-default-features
cp "${CARGO_TARGET_DIR:-target}/wasm32-unknown-unknown/release/wit_snapshot.wasm" "$tmp/$api/public/"
npm --prefix "$tmp/$api" test
