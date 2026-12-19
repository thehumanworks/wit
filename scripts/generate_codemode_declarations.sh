#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."
generated="$(mktemp -d "${TMPDIR:-/tmp}/wit-codemode.XXXXXX")"
trap 'rm -r -- "$generated"' EXIT

# Generate both clients from the same registry before updating either file.
generator=(cargo run --quiet --locked -p wit --example generate_codemode_declarations)
"${generator[@]}" >"$generated/codemode.wit.d.ts"
"${generator[@]}" -- --worker >"$generated/codemode.methods.json"
mv "$generated/codemode.wit.d.ts" crates/wit/
mv "$generated/codemode.methods.json" crates/wit-quickjs-spike/src/
