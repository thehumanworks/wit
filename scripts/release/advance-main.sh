#!/usr/bin/env bash
# The CI bot tags a child of the checked commit. Never advance main to other
# code, or overwrite a subsequent push while the tag is being checked.
set -euo pipefail
git fetch origin refs/heads/main
base=$(git rev-parse FETCH_HEAD)
if [[ $(git rev-parse HEAD^) != "$base" ]]; then
  echo "main has moved on. Leaving it unchanged."
  exit 0
fi

git diff --exit-code "$base" HEAD -- . ':!Cargo.lock' ':!crates/wit/Cargo.toml'
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
git show "$base:crates/wit/Cargo.toml" > "$tmp/Cargo.toml"
git show "$base:Cargo.lock" > "$tmp/Cargo.lock"
node scripts/release/set-cargo-version.mjs \
  --version "${GITHUB_REF_NAME#v}" --cargo-toml "$tmp/Cargo.toml" --cargo-lock "$tmp/Cargo.lock"
cmp "$tmp/Cargo.toml" crates/wit/Cargo.toml
cmp "$tmp/Cargo.lock" Cargo.lock
git push origin HEAD:refs/heads/main
