#!/usr/bin/env bash
# Verify a large repository via its scoped GitHub tree, without cloning.
set -euo pipefail
export WIT_SNAPSHOT_BACKEND=memory
export WIT_CACHE_DIR
WIT_CACHE_DIR=$(mktemp -d)
trap 'rmdir "$WIT_CACHE_DIR"' EXIT
wit=${WIT_AFTER:-wit}
rev=01501348095533e86c662735e2b45e32950f77a6
repo=torvalds/linux
dir=rust/kernel/sync
oid=$(gh api graphql -f query="query {repository(owner:\"torvalds\",name:\"linux\"){object(expression:\"$rev:$dir\"){oid}}}" --jq .data.repository.object.oid)
test "$oid" = 336f4724a6be643b6c6040cc5593455894b1ccfb
expected=$(gh api "repos/$repo/git/trees/$oid?recursive=1" |
  jq -er --arg dir "$dir" 'select(.truncated == false) | .tree[] | select(.type == "blob" and (.path|endswith(".rs"))) | $dir + "/" + .path' | LC_ALL=C sort)
actual=$("$wit" rg --files -t rust --ref "$rev" "$repo" "$dir")
diff -u <(echo "$expected") <(echo "$actual")
test "$(echo "$actual" | wc -l)" -eq 21
header=$(gh api -H 'Accept: application/vnd.github.raw+json' "repos/$repo/contents/rust/kernel/lib.rs?ref=$rev" | sed -n '1,20p')
got=$("$wit" head -n 20 --ref "$rev" "$repo" rust/kernel/lib.rs)
diff -u <(echo "$header") <(echo "$got")
test -z "$(ls -A "$WIT_CACHE_DIR")"
echo "Verified all 21 Rust paths, the 20-line header and an empty cache."
