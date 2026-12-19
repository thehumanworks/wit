#!/usr/bin/env bash
# Verify the executable Rust command contracts, independently of the Lean model.
set -euo pipefail
cd "$(dirname "$0")/.."

version=0.2026.12.13.c2ee748
rust=1.100.1
work=$(mktemp -d)
trap 'rm -r -- "$work"' EXIT

if ! rustup run "$rust" rustc --version >/dev/null 2>&1; then
  rustup toolchain install "$rust" --profile minimal
fi
export RUSTUP_TOOLCHAIN="$rust"

verifier="${VERUS_BIN:-$(command -v verus || true)}"
if [ -z "$verifier" ]; then
  case "$(uname -s)/$(uname -m)" in
    Linux/x86_64) target=x86-linux
      digest=89abcab3d7c28414c3f6b8a438e67a5d1f45d4432e67a6f565130be60d76e865 ;;
    Linux/aarch64) target=arm64-linux
      digest=5911851bd2a2083bf4072359f14d06c57f92c31ab17237f6e75506f3d4dfc5ac ;;
    Darwin/arm64) target=arm64-macos
      digest=cd4dadc450ecead8bc9b52a7e14f8da43d9d38d4fc57f157a23fc06a08afa6e3 ;;
    Darwin/x86_64) target=x86-macos
      digest=70042d176161d91590d1fc5ba785dcc510ae02ffeec040948108c99a96d2c4ef ;;
    *) echo "Set VERUS_BIN to Verus $version for this platform" >&2; exit 1 ;;
  esac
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
