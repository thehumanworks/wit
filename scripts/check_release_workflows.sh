#!/usr/bin/env bash
# Workflow expressions below are deliberately literal.
# shellcheck disable=SC2016
set -euo pipefail

release_workflow=".github/workflows/release.yml"
ci_workflow=".github/workflows/ci.yml"
npm_workflow=".github/workflows/publish-npm.yml"
npm_targets="npm/targets.json"
npm_builder="scripts/npm/build-packages.mjs"
mcp_smoke="scripts/smoke_mcp_modes.mjs"

fail() {
  echo "error: $1" >&2
  exit 1
}

assert_contains() {
  local file="$1"
  local needle="$2"
  local message="$3"

  grep -Fq "$needle" "$file" || fail "$message"
}

assert_not_contains() {
  local file="$1"
  local needle="$2"
  local message="$3"

  if grep -Fq "$needle" "$file"; then
    fail "$message"
  fi
}

assert_contains "$release_workflow" 'uses: ./.github/workflows/publish-npm.yml' \
  "release workflow must call the reusable npm publish workflow"
assert_contains "$release_workflow" 'release_tag: ${{ github.ref_name }}' \
  "release workflow must pass the pushed tag to npm publish"
assert_not_contains "$release_workflow" 'gh workflow run publish-npm.yml' \
  "release workflow must not dispatch npm publish via gh CLI"
assert_not_contains "$release_workflow" 'continue-on-error: ${{ matrix.experimental == true }}' \
  "release workflow must not mark advertised release artifacts as optional"
assert_not_contains "$release_workflow" 'experimental: true' \
  "release workflow must not mark advertised release artifacts as optional"
assert_contains "$release_workflow" 'cross build --locked --release --target "${{ matrix.target }}" -p wit --bins' \
  "cross release builds must build only wit's two binary targets"
assert_contains "$release_workflow" 'cargo build --locked --release --target "${{ matrix.target }}" -p wit --bins' \
  "cargo release builds must build only wit's two binary targets"

assert_contains "$npm_workflow" 'workflow_call:' \
  "publish-npm workflow must be reusable via workflow_call"
assert_contains "$npm_workflow" 'workflow_dispatch:' \
  "publish-npm workflow must remain manually re-runnable"
assert_not_contains "$npm_workflow" 'release:' \
  "publish-npm workflow must not auto-trigger from release events"

assert_contains "$release_workflow" 'runner: ubuntu-latest' \
  "release workflow must build Linux artifacts on an Ubuntu runner"
assert_contains "$release_workflow" 'runner: macos-15' \
  "release workflow must build macOS artifacts on a macOS runner"
# GitHub retired the macos-14 image (2026-11); jobs that ask for it are
# cancelled at once with no runner, which silently drops the macOS archives.
for workflow in .github/workflows/*.yml; do
  assert_not_contains "$workflow" 'macos-14' \
    "$workflow must not use the retired macos-14 runner image"
done
assert_contains "$release_workflow" 'runner: windows-latest' \
  "release workflow must build Windows artifacts on a Windows runner"
assert_contains "$release_workflow" 'mcp_bin: wit-mcp' \
  "release workflow must package the Unix wit-mcp binary"
assert_contains "$release_workflow" 'mcp_bin: wit-mcp.exe' \
  "release workflow must package the Windows wit-mcp binary"
assert_contains "$npm_targets" '"mcpBinaryName": "wit-mcp"' \
  "npm targets must expose the wit-mcp launcher"
assert_contains "$npm_targets" '"mcpBinaryFile": "wit-mcp"' \
  "npm targets must install the Unix wit-mcp binary"
assert_contains "$npm_targets" '"mcpBinaryFile": "wit-mcp.exe"' \
  "npm targets must install the Windows wit-mcp binary"
assert_contains "$npm_workflow" 'wit-mcp --version' \
  "npm smoke tests must exercise the wit-mcp launcher"
assert_contains "$release_workflow" 'node scripts/smoke_mcp_modes.mjs' \
  "release smoke tests must inspect direct and Code Mode tools/list surfaces"
assert_contains "$npm_workflow" 'node scripts/smoke_mcp_modes.mjs wit-mcp' \
  "npm smoke tests must inspect direct and Code Mode tools/list surfaces"
assert_contains "$mcp_smoke" '["code"]' \
  "MCP smoke test must assert the one-tool Code Mode surface"
assert_contains "$mcp_smoke" '"wit_open"' \
  "MCP smoke test must assert the direct tool surface"
assert_not_contains "$mcp_smoke" 'shell: process.platform === "win32",' \
  "MCP smoke test must not route explicit binary paths through cmd.exe (it parses / as a switch)"
assert_contains "$mcp_smoke" 'path.resolve(binary)' \
  "MCP smoke test must spawn explicit binary paths directly"
assert_contains "$ci_workflow" 'native_smoke: true' \
  "pull-request CI must run the MCP smoke test on native package targets"
for workflow in "$release_workflow" "$npm_workflow" "$ci_workflow"; do
  if grep -Fq 'shell: pwsh' "$workflow" && grep -Fq 'smoke_mcp_modes.mjs' "$workflow"; then
    assert_contains "$workflow" '$PSNativeCommandUseErrorActionPreference = $true' \
      "$workflow pwsh smoke steps must fail on native command exit codes"
  fi
done
assert_contains "$npm_builder" 'must contain exactly the two configured binaries' \
  "npm package validation must reject release archives containing a third binary"
assert_contains "$npm_builder" 'archiveFileEntries' \
  "npm package validation must inspect full normalized archive entries"
assert_contains "$npm_builder" 'entries must exactly match' \
  "npm package validation must reject nested, duplicate, or extra entries"
assert_contains "$npm_builder" 'skipped missing artifact' \
  "npm packer must skip a missing native archive instead of failing publish"
assert_contains "$release_workflow" 'output-file: dist/wit-sbom.spdx.json' \
  "release workflow must generate the Code Mode dependency SBOM"
assert_contains "$release_workflow" 'THIRD-PARTY-LICENSES.md' \
  "release workflow must attach Code Mode dependency notices"
assert_contains "$npm_builder" 'wit-sbom.spdx.json' \
  "npm package must include the release SBOM"
assert_contains "$npm_builder" 'THIRD-PARTY-LICENSES.md' \
  "npm package must include Code Mode dependency notices"

for target in \
  x86_64-unknown-linux-musl \
  aarch64-unknown-linux-musl \
  x86_64-apple-darwin \
  aarch64-apple-darwin \
  x86_64-pc-windows-msvc \
  aarch64-pc-windows-msvc
do
  assert_contains "$release_workflow" "target: $target" \
    "release workflow omits mandatory target $target"
  assert_contains "$ci_workflow" "target: $target" \
    "pull-request CI omits mandatory package target $target"
done

assert_contains "$ci_workflow" 'cross build --locked --release --target "${{ matrix.target }}" -p wit --bins' \
  "pull-request cross-target gate must compile both public binaries"
assert_contains "$ci_workflow" 'cargo build --locked --release --target "${{ matrix.target }}" -p wit --bins' \
  "pull-request native-target gate must compile both public binaries"
assert_contains "$ci_workflow" 'tar -C "target/${{ matrix.target }}/release" -czf "$artifact" "${{ matrix.bin }}" "${{ matrix.mcp_bin }}"' \
  "pull-request Unix package gate must include wit and wit-mcp"
assert_contains "$ci_workflow" 'Compress-Archive -Path $files -DestinationPath $artifact -Force' \
  "pull-request Windows package gate must include wit.exe and wit-mcp.exe"

assert_contains "$release_workflow" 'sha256sum "${natives[@]}" wit_snapshot.wasm > wit-checksums.txt' \
  "release checksums must hash existing native archives and always include wit_snapshot.wasm"
assert_contains "$release_workflow" 'natives=(wit-*.tar.gz wit-*.zip)' \
  "release checksums must only consider native archives that actually downloaded"
assert_contains "$release_workflow" 'test -f wit_snapshot.wasm' \
  "release publish must require wit_snapshot.wasm"
assert_contains "$release_workflow" 'name: Require every native archive' \
  "release publish must refuse to publish when a native archive is missing"
assert_contains "$release_workflow" 'require("./npm/targets.json").targets' \
  "release completeness gate must check every target in npm/targets.json"
assert_contains "$release_workflow" 'cargo build -p wit-snapshot --release --target wasm32-unknown-unknown --no-default-features' \
  "release workflow must build wit_snapshot.wasm without default features"
assert_contains "$release_workflow" 'name: wit_snapshot.wasm' \
  "release workflow must upload wit_snapshot.wasm as an artifact"
assert_contains "$release_workflow" 'dist/wit_snapshot.wasm' \
  "release workflow must attach wit_snapshot.wasm to the GitHub release"
assert_contains "$release_workflow" 'needs:'$'\n''      - build'$'\n''      - build-wasm' \
  "publish release must still list needs for native build and build-wasm"
assert_contains "$release_workflow" "needs.build-wasm.result == 'success' && needs.verification.result == 'success'" \
  "publishing requires a verified tag and successful wasm build"
assert_contains "$release_workflow" '.#checks.x86_64-linux.{verus,lean,tests,policy}' \
  "the versioned commit must pass proofs and tests before advancing main"
assert_contains "$ci_workflow" $'auto-tag:\n    needs: verification' \
  "auto-tag must wait for required verification"
assert_not_contains ".github/workflows/auto-tag.yml" 'git push origin main' \
  "auto-tag must not publish an unchecked version bump to main"
assert_contains "$release_workflow" 'if: ${{ !cancelled() && needs.release.result == '\''success'\'' }}' \
  "npm publish must run when the GitHub release job succeeds even if a native matrix cell is red"
assert_not_contains "$release_workflow" 'if-no-files-found: ignore' \
  "download-artifact does not support if-no-files-found"
assert_not_contains "$release_workflow" 'needs.build.result' \
  "publish must not gate on needs.build.result (the completeness gate reports missing archives by name instead)"
assert_contains "$ci_workflow" 'cargo build -p wit-snapshot --release --target wasm32-unknown-unknown --no-default-features' \
  "CI must build the release wit_snapshot.wasm artifact"
assert_contains "$ci_workflow" 'name: wit_snapshot.wasm' \
  "CI must upload artifact named wit_snapshot.wasm"
assert_contains "$ci_workflow" 'path: wit_snapshot.wasm' \
  "CI must upload path wit_snapshot.wasm"
assert_contains "$release_workflow" 'node scripts/npm/assert-release-version.mjs --tag "${GITHUB_REF_NAME}" --cargo-toml crates/wit/Cargo.toml' \
  "release workflow must check the tag against the crate version wit --version prints"
assert_contains "$release_workflow" '[ "${actual}" = "wit ${GITHUB_REF_NAME#v}" ]' \
  "release smoke must check that wit --version prints the tag version"
assert_contains "$npm_workflow" '[ "${actual}" = "wit ${{ needs.publish.outputs.version }}" ]' \
  "npm smoke (Unix) must check that wit --version prints the npm version"
assert_contains "$npm_workflow" 'if ($actual -ne "wit ${{ needs.publish.outputs.version }}")' \
  "npm smoke (Windows) must check that wit --version prints the npm version"
assert_contains "$ci_workflow" 'scripts/verify.py --check' \
  "CI must execute the selected checks"
assert_contains "scripts/verify.py" 'script("cli_help")' \
  "verification must include the help and version drift guard"

target_count="$(grep -c '"id":' "$npm_targets")"
[ "$target_count" -eq 6 ] || fail "npm targets must contain exactly six release targets"

node --test scripts/npm/build-packages.test.mjs

bash scripts/release/advance-main.test.sh
