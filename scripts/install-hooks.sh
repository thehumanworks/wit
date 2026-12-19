#!/usr/bin/env bash
# Install only in this repository. Leave other hooks (including Entire) intact.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
configured=$(git config --get core.hooksPath || :)
if [[ -n $configured ]]; then
  if [[ $configured == .githooks && -x .githooks/pre-commit ]]; then
    exit 0
  fi
  echo "wit: core.hooksPath=$configured is already configured. Use .githooks or chain the wit hook from your pre-commit hook." >&2
  exit 1
fi

dir=$(git rev-parse --git-path hooks)
mkdir -p "$dir"
hook="$dir/pre-commit"
tmp=$(mktemp "$dir/wit-hook.XXXXXXXX")
trap 'rm -f -- "$tmp"' EXIT
# Fetch the hook from the index each time. Works in linked worktrees, on
# partial commits and after upgrades, even when the working file differs.
cat >"$tmp" <<'HOOK'
#!/bin/sh
set -eu
hook=$(git show :.githooks/pre-commit)
exec bash -c "$hook"
HOOK
if [[ -e $hook || -L $hook ]]; then
  if [[ -x $hook ]] && cmp -s "$tmp" "$hook"; then exit 0; fi
  echo "wit: existing $hook was left untouched. Include .githooks/pre-commit before installing." >&2
  exit 1
fi
chmod +x "$tmp"
ln "$tmp" "$hook"
echo "wit: installed $hook"
