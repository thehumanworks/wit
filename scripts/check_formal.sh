#!/usr/bin/env bash
# Guard for the Lean proofs in formal/ (ADR 0010):
#   1. formal/Wit/Generated/Constants.lean matches what
#      scripts/gen_formal_constants.mjs extracts from the Worker, wrangler.toml,
#      the deploy workflow, and the Rust client, so the proofs are about the
#      committed values (`--write` regenerates it instead of failing);
#   2. no proof escape hatch appears in the Lean sources;
#   3. `lake build` succeeds (installs elan and the pinned toolchain if needed);
#   4. every theorem depends on no axioms beyond Lean's standard three.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"

formal="formal"
generated="$formal/Wit/Generated/Constants.lean"

fail() {
  echo "error: $1" >&2
  exit 1
}

if [ "${1:-}" = "--write" ]; then
  node scripts/gen_formal_constants.mjs --write
else
  expected="$(mktemp)"
  trap 'rm -f "$expected"' EXIT
  node scripts/gen_formal_constants.mjs >"$expected"
  if ! cmp -s "$expected" "$generated"; then
    diff -u "$generated" "$expected" >&2 || true
    fail "$generated is stale: the sources above changed a modeled value. Run 'bash scripts/check_formal.sh --write', rebuild, and fix any proof that no longer holds"
  fi
fi

# Comments may mention these words; code may not.
files=$(find "$formal" -name '*.lean' -not -path '*/.lake/*' | sort)
while IFS= read -r file; do
  perl -0777 -ne '
    s{/-.*?-/}{}gs;
    s{--[^\n]*}{}g;
    die "$ARGV uses forbidden construct $1\n"
      if /\b(sorry|admit|axiom|native_decide|implemented_by|extern|unsafe|opaque|skipKernelTC)\b/;
  ' "$file"
done <<< "$files"

export PATH="$PATH:$HOME/.elan/bin"
if ! command -v lake >/dev/null 2>&1; then
  curl -sSfL https://raw.githubusercontent.com/leanprover/elan/master/elan-init.sh |
    sh -s -- -y --default-toolchain none --no-modify-path
fi

version=$(cat "$formal/lean-toolchain")
actual=$(cd "$formal" && lake env lean --version)
[[ "$actual" == "Lean (version ${version##*:v},"* ]] || fail "expected $version, got $actual"

(cd "$formal" && lake build)

# `#print axioms` for every theorem; `sorryAx` or any declared axiom shows up here.
probe="$formal/.lake/AxiomProbe.lean"
mkdir -p "$formal/.lake"
{
  echo "import Wit"
  while IFS= read -r file; do
    [[ $file == "$formal/Wit/"* ]] || continue
    awk '
      /^namespace / { ns = $2 }
      /^end / && $2 == ns { ns = "" }
      {
        for (i = 1; i < NF; i++) if ($i == "theorem") { print "#print axioms " ns "." $(i + 1); break }
      }
    ' "$file"
  done <<< "$files"
} >"$probe"
count="$(grep -c '^#print axioms' "$probe")"
[ "$count" -gt 0 ] || fail "found no theorems to check"
report="$(cd "$formal" && lake env lean .lake/AxiomProbe.lean 2>&1)" || fail "axiom probe failed:
$report"
# Refuse empty or partial output, even when the tool returned status zero.
printf '%s\n' "$report" | awk -v expected="$count" '
  / does not depend on any axioms$/ { seen++; next }
  / depends on axioms: \[.*\]$/ {
    seen++
    sub(/^.* depends on axioms: \[/, "")
    sub(/\]$/, "")
    n = split($0, axioms, /, */)
    for (i = 1; i <= n; i++)
      if (axioms[i] !~ /^(propext|Classical\.choice|Quot\.sound)$/) exit 1
    next
  }
  /error|unknown/ { exit 1 }
  END { if (seen != expected) exit 1 }
' || fail "incomplete axiom report or non-standard axioms:
$report"
echo "formal proofs checked: $count theorems, standard axioms only, constants match the sources"
