#!/usr/bin/env bash
# Verify the executable Rust command contracts, independently of the Lean model.
set -euo pipefail
cd "$(dirname "$0")/.."

version=$(node -p "require('./scripts/verus.json').version")
rust=$(node -p "require('./scripts/verus.json').rust")
work=$(mktemp -d)
trap 'rm -r -- "$work"' EXIT

verifier="${VERUS_BIN:-$(command -v verus || true)}"
# Nix supplies the verifier together with its exact compiler and solver.
# The upstream launcher uses rustup when no packaged verifier is available.
if [ -z "${VERUS_BIN:-}" ] && command -v rustup >/dev/null 2>&1; then
  if ! rustup run "$rust" rustc --version >/dev/null 2>&1; then
    rustup toolchain install "$rust" --profile minimal
  fi
  export RUSTUP_TOOLCHAIN="$rust"
fi

if [ -z "$verifier" ]; then
  command -v rustup >/dev/null || { echo "Use nix develop or install rustup to run Verus" >&2; exit 1; }
  case "$(uname -s)/$(uname -m)" in
    Linux/x86_64) target=x86-linux ;;
    Linux/aarch64) target=arm64-linux ;;
    Darwin/arm64) target=arm64-macos ;;
    Darwin/x86_64) target=x86-macos ;;
    *) echo "Set VERUS_BIN to Verus $version for this platform" >&2; exit 1 ;;
  esac
  digest=$(node -p "require('./scripts/verus.json').sha256['$target']")
  url="https://github.com/verus-lang/verus/releases/download/release/$version/verus-$version-$target.zip"
  echo "Installing Verus $version for this check"
  curl --proto '=https' -fsSL --retry 3 "$url" -o "$work/verus.zip"
  if command -v sha256sum >/dev/null; then
    hash=(sha256sum)
  else
    hash=(shasum -a 256)
  fi
  echo "$digest  $work/verus.zip" | "${hash[@]}" -c -
  unzip -q "$work/verus.zip" -d "$work"
  verifier="$work/verus-$target/verus"
fi

node scripts/check_verus.mjs "$verifier" "$version" "$work"
