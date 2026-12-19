#!/usr/bin/env bash
# Fail if `wit search` regresses back to grep.app.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

# grep returns 1 for no matches. Missing tools and read failures must fail CI.
if grep -rnE 'GrepClient::new|repo_search\(|https://grep\.app|/api/search2' crates/wit/src; then
  echo "error: grep.app wiring must not appear anywhere under crates/wit/src." >&2
  exit 1
else
  status=$?
  [[ $status == 1 ]] || exit "$status"
fi
