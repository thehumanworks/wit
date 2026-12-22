# Repository Guidelines

## Project Structure

This is a Cargo workspace with several crates:

### `crates/wit/` — main CLI
- `src/quick_help.rs` owns `-h` examples. `src/session.rs` parses stdin commands and binds existing read handlers to one in-memory snapshot.
- `src/evidence.rs`, `traceback.rs` and `go_target.rs` implement shared CLI and MCP selection. Keep disk and memory parity tests in sync with `tests/fixtures/investigation.rs`.
- `src/cli.rs`: Primary CLI binary entrypoint (`wit`). Contains all subcommand definitions (clap derive) and display/output logic. The top-level help and shared `--backend` / `--refresh-cache` docs are the `ROOT_AFTER_HELP` / `BACKEND_HELP` / `REFRESH_CACHE_HELP` constants; `tests/cli_help.rs` snapshots every command's help under `tests/snapshots/help/`.
- `src/lib.rs`: Library crate root; exposes `gitops`, `sed`, `search`, `search_run`, and `snapshot`.
- `src/search.rs`: GitHub repository search (`GitHubSearchClient`, octocrab), raw query assembly, and limit-aware pagination for `wit search`.
- `src/search_run.rs`: `wit search` orchestration for GitHub-only repository discovery and result shaping.
- `src/gitops/`: Git operations module for bare-repo caching, file access, tree display, directory listing, head/tail, and ripgrep-style search (`ops.rs`, `mod.rs`).
- `src/gitops/cloud.rs`: shared cloud pack cache fill source (ADR 0009). `recache_repo` / `refresh_repo_with_context` try `WIT_CACHE_URL` for the ls-remote-resolved SHA before cloning; the pack is verified locally (`index-pack --strict` with a client-written `shallow`, `update-ref`, connectivity, HEAD) and every failure falls back to the GitHub clone. Release builds default to the hosted instance, debug builds to off; `metadata.json` records `fill_source`.
- `src/snapshot/`: Disk adapter + memory helpers (`memory_ops.rs`) for the shared `wit-snapshot` open/list/tree/read/search contract; CLI `--backend memory|disk` for tree/ls/cat/rg/sed/head/tail, cache pin, and branches.
- `src/sed.rs`: POSIX-style sed parser and execution engine for `wit sed`. ~1140 lines including 25+ unit tests.
- `src/ast.rs`: tree-sitter AST search (`symbols` definition index with exact ranges and nesting; `run_query` raw queries) for rust/python/javascript/typescript/tsx/go/java/c. Backs `wit ast` and MCP `wit_ast`; grammars are native-only (ADR 0008). Adding a language = grammar crate + extension list + definition query + kind labels; `every_builtin_symbol_query_compiles` guards the queries.
- `src/ast/member.rs` checks method owners in the syntax tree. Keep overloads and match direct declarations before excerpt and page limits. Never infer a receiver from the displayed signature.
- `src/operation_registry.rs` defines direct operations and Code Mode method metadata. After changing a method, run `bash scripts/generate_codemode_declarations.sh` to regenerate the TypeScript declarations and the worker catalog in `crates/wit-quickjs-spike/src/codemode.methods.json`.

### `crates/wit-snapshot/` — no-FS memory snapshots (+ wasm32 fetch client)
- `src/lib.rs`: `SnapshotBackend` / `RepoSnapshot` traits and shared provenance types.
- `src/memory.rs`: `MemoryBackend<C: GitHubHttpClient>` — sole no-FS snapshot impl (`open` / `list` / `tree` / `read`).
- `src/memory/browse.rs` (native HTTP) pins a commit and caches bounded shallow directories for the CLI and MCP. Never publish a listing as a complete scan index.
- `src/memory/browse/locate.rs` takes only path hints from GitHub code search. Check the committed file and keep candidate coverage incomplete. `src/memory/links.rs` and the disk backend use `src/symlink.rs` to follow explicit paths inside the pinned tree.
- `src/memory/raw.rs` reads large blobs by pinned object ID. A finite range may stop at LF. Never cache a prefix or expand broad scan limits based on a filter match.
- `src/memory/files.rs` (native HTTP) batches explicit CLI reads and filtered scans through GitHub.com GraphQL when authenticated. Use `open_index` for metadata-only reads. A scoped snapshot covers only the requested paths and descendants.
- `src/fetch.rs` + `src/wasm_abi.rs` (wasm32 only): `FetchGitHubClient` via host `http_get`; exports `open` / `list` / `read` + typed errors.
- Native `ReqwestGitHubClient` stays behind the `http` feature; wasm32 builds use `--no-default-features` (no reqwest).
- `src/bin/wit_nofS_demo.rs`: Live + fixture demo harness (`cargo run -p wit-snapshot --features demo --bin wit-nofS-demo`).
- `demo/browser/`: in-page fixture demo of the three exports. `wit-snapshot-wasmtime-fixture`: CI evidence the module runs (not browser-ready).
- `tests/memory_backend.rs`: Wiremock + failure-case coverage (rate limit, private, oversized, binary, OOM budget).
- Docs: `docs/adr/0004-wasm-fetch-snapshot-client.md` + `docs/adr/0004-wasm-fetch-howto.md`.

### `crates/wits/` — grep.app client crate (also standalone CLI `wits`)
- `src/lib.rs`: Library root; re-exports `client`, `types`, `RepoListMetric`, and `print_search_results()`.
- `src/client.rs`: grep.app HTTP client (`GrepClient`) with configurable base URL for testing.
- `src/types.rs`: Serde response types and parsed result structs.
- `src/bin/main.rs`: Standalone `wits` CLI binary.
- `tests/integration.rs`: VCR integration tests using wiremock with cassette recording/replay.
- `tests/cassettes/`: Recorded grep.app API responses (JSON fixtures).

### `showcase/url-api/` — hosted URL API (Cloudflare Pages Worker + browser page)
- `lib/routes.js`, `lib/handle.js`: route table and request handler for `stats|tree|ls|outline|cat|head|tail|rg|refs|commits|search` (+ `/api`, `/api/openapi.json`, `/api/llms.txt`).
- `lib/github.js`, `lib/repo-cache.js`, `lib/persistent-cache.js`: GitHub prefetch with rate-limit mapping and raw-blob fetch, sync host cache for the wasm `http_get` import, Workers KV persistence.
- `lib/textops.js`, `lib/stats.js`, `lib/outline.js`, `lib/format.js`: pure views (line ranges, grep, repo stats, symbol outline, CLI plaintext).
- `public/lib/` is a committed copy of `lib/` — run `npm run sync-lib` after editing `lib/` (CI and the deploy guard diff them).
- Tests: `tests/*.test.js` (node:test, fixture GitHub in `tests/helpers.js`, no network). Docs: `docs/adr/0005-*.md`, `0006-*.md`, `0007-url-api-agent-verbs.md`.

### `services/wit-cache/` — shared no-login pack cache (Cloudflare Worker, ADR 0009)
- `src/index.js`: `GET|HEAD /v1/github/{owner}/{repo}/{commit}.pack?branch=` from R2; a miss answers 404 at once and requests a fill in `ctx.waitUntil`; `GET /v1/stats`; operator `DELETE /v1/github/{owner}/{repo}` (`X-Wit-Admin-Key`, disabled without the `ADMIN_KEY` secret); queue consumer runs fills.
- `src/upload-pack.js` + `src/fill.js` + `src/store.js`: anonymous git smart-HTTP v2 (`ls-refs` tip check, then `want`/`deepen 1`, no tags), side-band demux, SHA-1 trailer check, streamed single PUT / 16 MiB multipart into R2.
- `src/coordinator.js`: global `FillCoordinator` Durable Object (SQLite) owning daily budgets, single-flight, negative cache, and oldest-first eviction beyond `STORAGE_CAP_BYTES`.
- `src/auth.js` is a verbatim copy of `showcase/url-api/lib/auth.js` (a test enforces it). Limits live in `wrangler.toml` `[vars]` / `src/config.js`.
- Tests: `tests/*.test.js` (node:test, `node:sqlite` fake DO storage, fake R2 with multipart rules, fake GitHub upload-pack; no network). Deploy: `.github/workflows/cache-worker-deploy.yml`.

### `crates/wit-contracts/` — Rust command semantics
- Production code calls these functions directly. Update the `ensures` clauses, [command coverage table](crates/wit-contracts/README.md), independent tests and a negative example in `scripts/check_verus.mjs` when changing a public command.
- `bash scripts/check_verus.sh` runs the pinned verifier with `--no-cheating`, checks proof coverage and rejects deliberately incorrect implementations. The CLI help tests check the public command inventory against the table.

### `formal/` — Lean 4 proofs of ADR invariants (ADR 0010)
- Lake project, core Lean only (no Mathlib), toolchain pinned in `formal/lean-toolchain`. Modules under `formal/Wit/`: `Coordinator` (FillCoordinator state machine: single-flight, budgets, storage cap, takedown), `Budget` (`Fits`: free-tier arithmetic on the deployed limits), `Integrity`, `ReadOnly`, `Streaming`, `Keys`, `Swr` (ADR 0002), `CacheSource` (the `wit cache --help` claims about backends and the cloud cache).
- `Wit/Generated/Constants.lean` is generated by `scripts/gen_formal_constants.mjs` from the Worker source, `wrangler.toml`, the deploy workflow, and `cloud.rs`/`ops.rs`; never edit it by hand. `Wit/Assumptions.lean` holds the only hand-written numbers (Cloudflare limits, account baseline).
- Changing a modeled limit or code shape: `bash scripts/check_formal.sh --write`, then fix the proof or `Fits` field that fails. No `sorry`/`admit`/`axiom`/`native_decide`.
- `CacheSource` proves the backend and cache claims (`ROOT_AFTER_HELP`, rendered by `wit cache --help`, and `BACKEND_HELP` in `cli.rs`: default backend, disk read order, release/debug cloud defaults, disable values, limits) against the code (`snapshot/mod.rs`, `cloud.rs`, `ops.rs`). The generator parses fixed sentences of the help; rewording one means updating its regex in `scripts/gen_formal_constants.mjs`.

### `sdk/` — clients for the URL API
- `sdk/typescript/src/index.ts`: `@nothumanwork/wit-sdk` (fetch-based, typed, `node --test tests/*.test.ts`, `tsc --noEmit`). Published by `.github/workflows/publish-sdk.yml` on pushes to `main` that touch `sdk/typescript/` when `package.json` `version` is new (`NPM_TOKEN` secret); bump the version to release.
- `sdk/python/wit_api/__init__.py`: `wit-api` (urllib-based, `python -m unittest discover -s tests`).
- Keep both SDKs' method surface identical (`stats`, `tree`, `ls`, `cat(lines)`, `head`, `tail`, `outline`, `rg*`, `refs`, `commits`, `search`, `readSymbol`/`read_symbol`, `context`).

### `flake.nix` + `nix/` — Nix packaging and dev shell
- `nix/package.nix`: `buildRustPackage` for `wit` + `wit-mcp` (version from `crates/wit/Cargo.toml`, deps from `Cargo.lock`, so no hashes to bump); wraps both with `git` on `PATH`; `defaultCacheUrl` override bakes `WIT_DEFAULT_CACHE_URL`.
- `nix/modules.nix`: `nixosModules.default` / `homeManagerModules.default` (`programs.wit.{enable,package,cacheUrl}`).
- `flake.nix`: `packages.{wit,default}`, `apps.{default,wit-mcp}`, `overlays.default`, `devShells.default` (Rust + wasm32, Verus, Lean, cmake, Node 22, TypeScript, Python), `checks`, `formatter` (nixfmt). `nix/checks.nix` builds the workspace and hook tests and both proof suites. `.github/workflows/ci.yml` calls `.github/workflows/nix.yml`. A new native build dependency (C library, build tool) goes into `nix/package.nix` `nativeBuildInputs`/`buildInputs`.

### Top-level
- `tasks/`: Task/planning files (e.g., `sed.txt`).
- `README.md`: User-facing installation and usage examples.
- `docs/index.html` + `docs/try/`: static GitHub Pages try-it (`tree|ls|cat|rg|sed|head|tail` as host JS views over wasm open/list/read; `search` via thin wasm `get_json` wrap for `/search/repositories`).
- `target/`: Build artifacts (ignored via `.gitignore`).

## CLI Subcommands

| Subcommand | Alias | Description | Key Flags |
|------------|-------|-------------|-----------|
| `session` | | Reuse a pinned in-memory snapshot across stdin commands | `--ref`, `--scope` |
| `dep` | | Follow a Cargo or npm dependency to its GitHub commit | `--ref`, `--from`, `-- COMMAND` |
| `search`   | `s`   | Repo discovery via the GitHub REST repository search API | `-p`, `-q`, `-l`, `-n` |
| `branches` |       | List remote branches with default-branch comparison metadata | `-r` / `--repo`, `--backend` |
| `cache`    | `c`   | Refill the disk cache (cloud pack, else GitHub clone) or pin a memory snapshot | `-r` / `--repo`, `--ref` (alias `--branch`), `--backend` |
| `tree`     | `t`   | Show file tree of a repo (or subtree) | `-r` / `--repo`, `-l` (line counts + token estimates) |
| `ls`       |       | List directory contents (non-recursive, one level) | `-r` / `--repo`, `-l` (line counts + token estimates) |
| `cat`      |       | Print a file or an ordered batch of one-based line ranges at one commit. `WIT_CAT_MAX_LINES` defaults to 500 across the batch. | `-r`, `--ranges`, `--traceback`, `--lines`, `--full`, `-n`, `-b`, `-s`, `-E`, `-T`, `-A` |
| `rg`       | `grep` | Ripgrep-style search within a cached repo | `-r` / `--repo`, `-l`, `-g`, `-C`, `-W`, `--full-lines`, `--pair-tests`, `--go-target`, `--show-skipped`, `--files`, `--heading`, `--long` (sizes with `-l`) |
| `sed`      |       | POSIX-style sed on a file from a cached repo | `-r` / `--repo`, `-n`, `-e`, `-f` |
| `head`     |       | First N lines of a file (default: 10) | `-r` / `--repo`, `-n`, `-N` |
| `tail`     |       | Last N lines / from line N onward | `-r` / `--repo`, `-n`, `-p`, `-N` |
| `ast`      |       | tree-sitter structural search: `symbols` (definitions with exact ranges) or `query` (raw tree-sitter query) | `-k/--kind`, `--name`, `--member`, `--source`, `--export`, `--go-target`, `--show-skipped`, `-g`, `--lang`, `--json` |
| `skill`    |       | Print or install the bundled agent skill | `load`, `install --path` |
| `mcp`      |       | Start the MCP server (direct by default; Code Mode experimental) | `--transport stdio`, `--mode` |

Top-level: `wit --version` / `-V` prints the `crates/wit` crate version. Repo-reading commands and `cache` take `--ref REF` (branch, tag, or full commit SHA; default branch when absent; `--branch` is an alias): branches use the stale-while-revalidate branch cache, tags and commits an immutable per-commit cache (`gitops::ops::cache_github_ref`), and every disk read prints `snapshot: backend=disk ... commit=SHA cache=branch|pinned` on stderr (`tests/ref_cli_integration.rs`). `session` always uses memory. `dep` also reads public repositories in memory. `src/dependency.rs` resolves lockfile evidence for the CLI and `wit_open`. Keep registry requests anonymous, check the locked integrity and verify the exact GitHub commit before publishing a snapshot. Other repo commands take `--backend disk|memory` (default disk, or `WIT_SNAPSHOT_BACKEND`); disk reads try the local cache, then the shared cloud pack cache (`WIT_CACHE_URL`, on in release builds, off in debug builds), then a GitHub clone. `wit cache --help` states this (the root `wit --help` is a short agent quickstart), `formal/Wit/CacheSource.lean` proves the claims against the code, and `crates/wit/tests/cli_help.rs` checks this table, the README command table, and per-command help snapshots against the binary.

## Build, Test, and Development Commands

- `cargo build --workspace`: Compile all crates.
- `nix develop`: Enter the dev shell and install the pre-commit hook. `nix build` builds the package. `nix flake check -L` also runs proofs and tests.
- `cargo run -p wit -- search -p "ratatui" -l "Rust" --limit 20`: Run the wit CLI from source.
- `cargo run -p wits -- -p "ratatui" -l "Rust"`: Run the standalone `wits` search CLI (grep.app only).
- `cargo install --path crates/wit`: Install `wit` locally from the working tree.
- `sh install.sh`: Install from GitHub release artifacts using the repository installer script.
- `cargo fmt --all`: Format code with rustfmt (standard Rust style).
- `cargo clippy --workspace --all-targets -- -D warnings`: Lint and treat warnings as errors.
- `cargo test --workspace`: Run unit tests. `cargo test -- --ignored` for integration tests (require network).
- `bash scripts/check_wit_search_migration.sh`: Enforce `wit search` stays GitHub-only and does not reintroduce grep.app wiring under `crates/wit/src`.
- `bash scripts/check_wit_snapshot_wasm.sh`: Build `wit-snapshot` for `wasm32-unknown-unknown` without reqwest; run wasmtime fixture smoke.
- `bash scripts/check_docs_site.sh`: Pages try-it parser/formatter tests plus fixture wasm smoke (`wit tree demo/repo`).
- `bash scripts/check_url_api_deploy_workflow.sh`: Enforce that `showcase/url-api` deploys to Cloudflare Pages (`wit-url-api`) from `main` and never folds onto GitHub Pages.
- `(cd showcase/url-api && npm run check)`: Sync `public/lib` and run the URL API host tests (fixture-backed, no network).
- `bash scripts/check_cache_worker.sh`: `services/wit-cache` Worker tests plus guards (credentials only from secrets, CLI `HOSTED_CACHE_URL` matches the deployed Worker).
- `bash scripts/check_formal.sh`: Lean proofs in `formal/`: generated constants match the sources (`--write` regenerates), no proof escape hatches, `lake build` (installs elan if missing), and standard axioms only.
- `bash scripts/check_cli_help.sh`: `wit --help` / `--version` drift guard (`crates/wit/tests/cli_help.rs`): help snapshots for every command, `--version` = crate version, and the README/AGENTS command tables and README cloud cache claims match the help. After an intended help change run `WIT_UPDATE_HELP_SNAPSHOTS=1 cargo test -p wit --test cli_help`, review the snapshot diff, and update the tables.
- `(cd sdk/typescript && npm run check)` and `(cd sdk/python && python3 -m unittest discover -s tests)`: SDK type check and tests.
- `cargo test -p wits --test integration`: Run VCR replay tests for the `wits` crate.
- `cargo test -p wits --test integration -- --ignored`: Re-record VCR cassettes from real API.
- `cargo test -p wit --test search_github_live -- --ignored`: Optional live GitHub smoke test (`GITHUB_TOKEN` recommended).

## Coding Style & Naming Conventions

- Rust edition: **2024** (see `Cargo.toml`).
- Formatting: prefer `cargo fmt`; avoid manual alignment.
- Naming: modules/functions `snake_case`, types/traits `CamelCase`, constants `SCREAMING_SNAKE_CASE`.
- CLI: subcommands use `kebab-case`, flags use long `--kebab-case` and short `-x` where helpful.

## Testing Guidelines

- Unit tests are inline with `#[cfg(test)] mod tests { ... }` (36 unit tests in sed.rs and ops.rs).
- Integration tests are marked `#[ignore]` and require network access.
- Live `wits` grep.app tests can be rate-limited behind a Vercel Security Checkpoint; keep cassette replay coverage strict, but let live-only ignored tests exit cleanly when the service returns checkpoint HTML instead of JSON.
- `wit search` query tests should cover both raw qualifier passthrough and limit-aware pagination; prefer wiremock over live GitHub for this surface.
- Prefer tests that validate parsing and output formatting deterministically (use small, embedded fixtures).
- Cache concurrency has subprocess integration tests at `tests/cache_lock_integration.rs` (including 4x parallel `wit rg`); run them with `cargo test --test cache_lock_integration -- --ignored`.

## Commit & Pull Request Guidelines

- Commit history uses short, imperative subjects (e.g., "add ls command"); follow the same pattern:
  - Subject <= ~50 chars, present tense; add a body for rationale and edge cases.
- PRs should include:
  - A clear description of behavior changes and any user-visible output changes.
  - Repro commands (e.g., `wit search -p "..." -q "stars:>1000 archived:false" --limit 20`).
  - Updates to `README.md` when flags/output change.

## Security & Network Notes

- `wit search` uses the **GitHub REST API** only. `-q/--query` passes raw GitHub repository-search terms and qualifiers through to `q`, and `--limit` should bound paging work as well as output. Avoid adding tokens/secrets to logs or CLI output.
- Be mindful of rate limits and handle HTTP failures gracefully in `wits` client code (`crates/wits/src/client.rs`).
- Repos are cached as bare git repos in the system temp directory under `.wit/cache` (override with `WIT_CACHE_DIR`); the `cache_github_repo` function handles both initial caching and forced refresh.
- A failed `gix` fetch can leave a poisoned cache directory (for example unborn `HEAD`); cache logic should delete partial state before retrying, and falls back to `git clone --bare --depth 1` when the gix transfer times out or is interrupted (connection reset, truncated stream).
- The gix clone must pass `Tags::None`: gix otherwise clones with `Tags::All`, fetching one shallow tip per tag (openai/codex: ~400 MB instead of ~19 MB).
- Cache operations are serialized by a global cache lock file (`.cache.lock`) plus an in-process mutex; cache reads/writes should continue to route through `cache_github_repo` to preserve this safety.
- `wit rg` max-count semantics now mirror ripgrep: omit `-m` for unlimited matches, use `-m 0` to return no matches.
- Shared cloud cache (ADR 0009): the CLI must never send credentials to `WIT_CACHE_URL` and must treat every cloud failure as a fallback to the GitHub clone, never as an error. The Worker must stay anonymous toward GitHub (no credential, so private repos cannot enter), ignore caller Authorization headers, and only fill a commit that `ls-refs` reports as the current branch tip. Test fixtures that commit should set `GIT_CONFIG_GLOBAL=/dev/null` so a host `commit.gpgsign` cannot slow or break them.

## Release Packaging

- `.github/workflows/release.yml` must run from a semver tag ref, build Linux/macOS/Windows artifacts on GitHub-hosted runners, publish the GitHub release, and then invoke `.github/workflows/publish-npm.yml` to publish npm from the release assets.
- Release assets are named `wit-<platform>-<arch>.tar.gz` (Unix) and `wit-<platform>-<arch>.zip` (Windows), plus `wit-checksums.txt`.
- Keep artifact naming in sync with `install.sh`; changes to one should update the other in the same patch.

## Agent-Specific Notes

- Prefer `rg` / `rg --files` for repo search while working on changes.
- Keep patches focused and avoid committing generated artifacts under `target/`.
- Run `nix develop` in a new clone. Stage the intended files, check `python3 scripts/verify.py --plan` and run `git hook run pre-commit` before handing off. The hook runs automatically at commit. Never skip failed checks. Keep `scripts/verify.py`, `scripts/test_verify.py` and the file inputs in `nix/checks.nix` in sync when adding a proof input, command, or test suite. See [verification](docs/verification.md).
- URL API error messages pass through `scrubSecrets`, which redacts anything after the words `token` or `Bearer`; phrase messages as "credentials" / "Authorization header" so guidance stays readable (tests assert no `[REDACTED]`).
- The `sed` subcommand aims for broad POSIX coverage; update tests and docs alongside behavior changes.
