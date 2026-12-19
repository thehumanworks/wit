#!/usr/bin/env bash
# Exercise the bot fast-forward against only a disposable local Git remote.
set -euo pipefail
repo=$PWD
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
git init --quiet --bare --initial-branch=main "$tmp/origin"
git init --quiet --initial-branch=main "$tmp/source"
cd "$tmp/source"
git config user.email test@example.org
git config user.name Fixture
git remote add origin "$tmp/origin"
mkdir -p crates/wit scripts/release
cp "$repo/scripts/release/set-cargo-version.mjs" scripts/release/
printf '[package]\nname = "wit"\nversion = "1.0.0"\n' >crates/wit/Cargo.toml
printf '[[package]]\nname = "wit"\nversion = "1.0.0"\n' >Cargo.lock
git add .
git commit -qm base
git push -q origin main
base=$(git rev-parse HEAD)
export GITHUB_REF_NAME=v1.0.1
node scripts/release/set-cargo-version.mjs --version 1.0.1 --cargo-toml crates/wit/Cargo.toml --cargo-lock Cargo.lock
git commit -qam bump
bump=$(git rev-parse HEAD)
# No accumulating blank lines during each version update.
test "$(git diff --numstat "$base" "$bump" | grep -c $'^1\t1\t')" = 2

remote_head() { git --git-dir="$tmp/origin" rev-parse main; }
advance() { bash "$repo/scripts/release/advance-main.sh"; }

git switch --detach -q "$bump"
echo 'unexpected' >unexpected
git add unexpected
git commit --amend -qm unrelated
if advance >/dev/null 2>&1; then echo 'accepted unrelated code' >&2; exit 1; fi
test "$(remote_head)" = "$base"

git switch --detach -q "$bump"
echo '# unrelated edit' >>Cargo.lock
git commit --amend -qam incorrect
if advance >/dev/null 2>&1; then echo 'accepted unrelated lock changes' >&2; exit 1; fi
test "$(remote_head)" = "$base"

git switch --detach -q "$bump"
advance
test "$(remote_head)" = "$bump"
# A newer main must not be overwritten even on a redelivery.
git commit --allow-empty -qm newer
newer=$(git rev-parse HEAD)
git push -q origin HEAD:refs/heads/main
git switch --detach -q "$bump"
advance
test "$(remote_head)" = "$newer"
echo 'release fast-forward tests passed'
