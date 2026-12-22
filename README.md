# wit

GitHub for AI Agents -- explore GitHub repositories without cloning. By default (the disk backend) repos are cached as shallow bare clones under your system temp directory (override with `WIT_CACHE_DIR`); release builds fill that cache from a [shared cloud pack cache](#shared-cloud-cache) when they can and clone from GitHub otherwise. `--backend memory` reads public repos over the GitHub API into RAM instead.

## Status

**v0.1.0** - Early development

## Try without installing

A static GitHub Pages page runs `wit tree`, `ls`, `cat`, `rg`, `sed`,
`head`, `tail`, and `wit search -p PATTERN` in the browser as host JS
views over the existing `wit_snapshot.wasm` exports (`open` / `list` /
`read`, plus a thin `get_json` wrap for search) — not a second wasm and
not the full CLI. `demo/repo` is fixture-backed; live `api.github.com`
is best-effort. The published host loads same-origin
`try/wit_snapshot.wasm`, then the GitHub release asset stamped at Pages
assemble time — never a cargo `target/` path. Build the same module
locally with
`cargo build -p wit-snapshot --release --target wasm32-unknown-unknown --no-default-features`.

https://thehumanworks.github.io/wit/

```bash
# same page documents this one-liner
mise x github:thehumanworks/wit -- wit tree owner/repo
```

Local preview from this repo:

```bash
bash scripts/serve_docs_site.sh
# open http://127.0.0.1:8765/ and run: wit tree demo/repo
```

## Installation

### Install from npm

```bash
npm i @nothumanwork/wit
```

Run without global install:

```bash
npx @nothumanwork/wit --help
```

`@nothumanwork/wit` is a single npm package. During `npm install`, its `postinstall` script detects the host platform, selects the matching bundled release archive, and extracts both `wit` and `wit-mcp` into npm's bin-managed install location, so one package covers:
- `darwin-x64`
- `darwin-arm64`
- `linux-x64`
- `linux-arm64`
- `win32-x64`
- `win32-arm64`

### Install from binary release (`.sh` installer)

```bash
curl -fsSL https://raw.githubusercontent.com/thehumanworks/wit/main/install.sh | sh
```

Install a specific version:

```bash
curl -fsSL https://raw.githubusercontent.com/thehumanworks/wit/main/install.sh | sh -s -- --version v0.1.0
```

Install to a specific bin directory:

```bash
curl -fsSL https://raw.githubusercontent.com/thehumanworks/wit/main/install.sh | sh -s -- --bin-dir ~/.local/bin
```

The installer auto-detects platform and fetches these release artifacts:
- `wit-linux-x86_64.tar.gz`
- `wit-linux-aarch64.tar.gz`
- `wit-macos-x86_64.tar.gz`
- `wit-macos-aarch64.tar.gz`
- `wit-windows-x86_64.zip`
- `wit-windows-aarch64.zip` (best effort; falls back to x64 in shell environments if unavailable)

### Run with mise (GitHub release)

```bash
mise x github:thehumanworks/wit -- wit tree owner/repo
```

To also fetch the release wasm module (`wit_snapshot.wasm`), set in mise config:

```toml
[tools]
"github:thehumanworks/wit" = { version = "latest", additional_asset_patterns = ["wit_snapshot.wasm"] }
```

CI uploads `wit_snapshot.wasm` when snapshot or workspace inputs change. Semver tags attach it to the GitHub release and list it in `wit-checksums.txt`.

### Install from source

```bash
cargo install --path crates/wit --bins
```

### Install with Nix

The repository is a flake. It builds `wit` and `wit-mcp` from `Cargo.lock` (with `git` on their `PATH` for the disk backend).

```bash
nix run github:thehumanworks/wit -- --version         # Run without installing
nix profile install github:thehumanworks/wit          # Install into your profile
```

In a flake-based NixOS or Home Manager configuration, add the input and enable the module:

```nix
{
  inputs.wit.url = "github:thehumanworks/wit";

  # NixOS: modules = [ wit.nixosModules.default ];
  # Home Manager: imports = [ inputs.wit.homeManagerModules.default ];
  programs.wit.enable = true;
  # programs.wit.cacheUrl = "off";  # sets WIT_CACHE_URL; null keeps the built-in default
}
```

Or use the package directly: `environment.systemPackages = [ inputs.wit.packages.${pkgs.system}.default ];`, or apply `wit.overlays.default` to get `pkgs.wit`. `pkgs.wit.override { defaultCacheUrl = ""; }` builds a binary with the shared cloud cache off by default (`WIT_DEFAULT_CACHE_URL`).

### Verify a change

Run `nix develop` once in each clone. This installs the repository's pre-commit
hook and provides the pinned Rust, Verus, Lean, Node.js and Python tools.
The hook tests an isolated copy of the Git index. Your unstaged changes stay
in place. A failed command or a missing tool blocks the commit.

```bash
python3 scripts/verify.py --plan  # Preview checks for the staged paths
git hook run pre-commit           # Check the staged snapshot now
nix flake check -L                # Build both proofs, workspace tests, hook tests and package
```

A CLI edit runs Verus and the Rust tests. An edit to a modeled cache value
also runs Lean. A Python SDK edit runs the hook and Python tests alone.
[Verification and release checks](docs/verification.md) explains the selection
rules, non-Nix setup and required GitHub check.

## Quick Start

Use `wit -h` or `wit COMMAND -h` for one runnable example. Use `--help`
for the command list or a command's full options. For several reads of
one public repository, [start a session](#session) to reuse downloaded files.

For a headless investigation of a public repository, set the backend once.
If you know the definition names, ask for their source directly.

```bash
export WIT_SNAPSHOT_BACKEND=memory
wit ast symbols --source --name '^(should_strip_auth|get_auth_from_url)$' psf/requests src/requests
wit rg --heading -C 2 'should_strip_auth' psf/requests src/requests/sessions.py
```

If you know a function name but have no file path, try
`wit ast symbols --name '^tcp_sendmsg_locked$' torvalds/linux`.
[Large repository lookups](#ast-symbols) can be partial.

Use `--ref SHA` from the first result to keep later reads on that commit.
For repeated wide scans, the default disk cache can be faster. See the
[agent evaluation](benchmarks/navigation/README.md) for measurements.

```bash
wit search -p 'ratatui' -l 'Rust'                        # Find repos
wit tree -r ratatui/ratatui                                   # See structure
wit ls -l -r ratatui/ratatui src                              # Browse with sizes
wit rg -l 'impl Widget' -r ratatui/ratatui                    # Find files
wit rg -n 'fn render' ratatui/ratatui/src                      # Search one directory; prints path:line:text
wit cat -n -r ratatui/ratatui src/lib.rs                      # Read a file (first 500 lines; --full for all)
wit head -n 30 -r ratatui/ratatui Cargo.toml                  # Preview a file
wit sed -n -r ratatui/ratatui '100,150p' src/lib.rs           # Extract range
wit ast symbols ratatui/ratatui src/widgets/block.rs          # Definitions with exact line ranges (tree-sitter)
wit ast query '(impl_item type: (type_identifier) @t)' ratatui/ratatui src --lang rust  # Raw tree-sitter query
wit branches -r ratatui/ratatui                               # List branches before choosing --ref
wit cat --ref main -r ratatui/ratatui README.md               # Read a named branch
wit cat --ref v0.29.0 -r ratatui/ratatui Cargo.toml           # Read a tag (or a full commit SHA)
wit tree --refresh-cache -r ratatui/ratatui src               # Force fresh cache before reading
wit --version                                                 # Installed version (also -V)
wit rg 'TODO' -r ratatui/ratatui --ignore '.git' --ignore '*.png'  # Exclude paths
```

## URL API (no install)

The same explorer is hosted at `https://wit.thehuman.sh/api`: one `GET` per
verb, CLI-identical plaintext (or `?format=json`), every response pinned to a
commit reported in `x-wit-commit`. Start with `stats`, then `outline`, then
read exactly the lines you need:

```bash
B=https://wit.thehuman.sh/api
curl "$B/stats/ratatui/ratatui"                                   # files, bytes, ~tokens, languages
curl "$B/outline/ratatui/ratatui?path=src/widgets/block.rs"       # symbols with line ranges
curl "$B/cat/ratatui/ratatui?path=src/widgets/block.rs&lines=40-80&n=1"
curl "$B/rg/ratatui/ratatui?q=impl%20Widget&glob=*.rs&l=1"        # locate, files only
curl "$B/search?q=terminal%20ui&lang=rust"                        # find owner/repo
curl "$B/llms.txt"                                                # the agent guide
```

Verbs: `stats`, `tree`, `ls`, `outline`, `cat`, `head`, `tail`, `rg`,
`refs`, `commits`, `search`. `?ref=` takes a branch, tag, or commit SHA.
Details, quotas, and self-hosting: [`showcase/url-api/README.md`](showcase/url-api/README.md)
and [ADR 0007](docs/adr/0007-url-api-agent-verbs.md).

Zero-dependency SDKs wrap the JSON surface and chain the workflow for you:
[`sdk/typescript`](sdk/typescript/README.md) and [`sdk/python`](sdk/python/README.md).

```ts
const repo = new WitClient().repo("ratatui/ratatui");
const hit = await repo.readSymbol("src/widgets/block.rs", "Block", { kind: "impl" });
```

## MCP Server

`wit mcp --transport stdio` starts the agent-native MCP v2 server. The standalone `wit-mcp` binary provides the same default surface. V2 is snapshot-first: call `wit_open` to pin a repository ref to an immutable commit, then reuse its `snapshot_id` with the semantic exploration tools:

- `wit_find_repositories`: discover `owner/repo` when it is unknown.
- `wit_refs`: discover the default branch, branches, and tags.
- `wit_open`: pin the default branch, a named branch, tag, or full commit SHA.
- `wit_list`: list repository structure with explicit depth.
- `wit_search_code`: run bounded multi-query code search with context and provenance.
- `wit_read`: read explicit one-based inclusive line ranges.
- `wit_context`: rank and merge deterministic multi-file evidence without an internal model.
- `wit_ast`: tree-sitter structural search — definitions with exact line ranges (`symbols`) or raw tree-sitter queries (`query`) for Rust, Python, JavaScript, TypeScript/TSX, Go, Java, and C.

Every evidence item includes the repository, immutable commit, path, blob identity, and applicable line range. Collection responses are structured, use a 64 KiB default whole-response budget, and return `next_cursor` whenever `has_more` is true. A cursor is bound to the tool, snapshot, and normalized arguments; changing any of them returns an error instead of silently mixing result sets.

For a question about both timeouts and retries, send separate expressions in
one `wit_search_code` call, for example `{"snapshot_id":"owner/repo@main",
"queries":["timeout","retry"],"path_prefix":"src"}`. The first hit for
each expression comes before repeats. Both groups retain file and line
order. The default page holds up to 20 hits with two context lines.

- For a definition in an unknown file, pass `name: "^identifier$"` to
  `wit_ast` without `path`. If `coverage.candidates_only` is true, Wit
  checked likely files at the requested commit. A miss is inconclusive.
- For a specific method, pass `member: "Group.invoke"` to `wit_ast`
  or `codemode.wit.ast`. This selects direct declarations before paging.
  Use the returned path and range with `wit_read`. Check that the server
  advertises `member` first. Older servers can ignore unknown fields.
- `wit_search_code` and `wit_context` mark cuts on long lines with `[…]`.
  Use `wit_read` for original source. An explicit symlink path returns
  the destination's path, blob and line numbers.
- When a scan skips a large file, pass its exact path as `path_prefix`
  to `wit_search_code`. That single file can be up to 16 MiB, as can
  `wit_read` input. A directory or glob still has a 4 MiB per-file limit.
  Response budgets, pagination and syntax parsing limits stay the same.
- `coverage.query_status` follows input order for multi-query searches.
  `matched` means a hit appeared on this or a previous page. `pending`
  means its first hit is still ahead. `no_match` means a complete scan
  found none. `unknown` means gaps prevent that conclusion.
- Check `coverage.complete` before claiming absence. Follow `next_cursor` for
  remaining results. Even a final page can have `skipped_files` or reach
  `max_files`. Request `show_skipped: true` on search, context or AST scans
  for up to 20 paths and reasons. Narrow the scope if `paths_truncated`
  is true. The counts cover eligible files encountered up to the scan stop.
- Set `function_context: true` on `wit_search_code` to include the enclosing
  function. `function.start_line` and `function.end_line` identify the full
  definition even when `function.truncated` is true. Use `wit_read` for any
  missing lines. Without an enclosing function, ordinary line context applies.
- Pass `{"path":"src/flask/__init__.py","export":"redirect"}` with the
  Flask snapshot ID to `wit_ast` for the public binding and its definition.
  Each item carries its own file and line range. Check `unresolved` before
  citing an implementation.

- Give `wit_context` one exact identifier in `queries` and set
  `pair_tests: true` to see an assignment, a use and a test together.
  Alternatively, send a Python stack in `traceback` with the release in
  `snapshot_id`, e.g. `pallets/click@8.1.7`. Omit `queries` for this mode.
  Inspect `ranking_reasons` for the role and any uncertainty in each excerpt.
- Pass `go_target: "linux/amd64"` to `wit_search_code` or `wit_ast` for
  production Go files. Check `coverage.unknown_build` for files that need
  further build settings.

The same options work with Code Mode's `searchCode`, `context` and `ast`.

Direct MCP is the default and the recommended mode for a simple operation such as one open, list,
search, or read. It exposes eight typed tools directly, so existing client configurations continue
to work unchanged. Code Mode is experimental and is intended for bounded composition where one
model call can open, search, filter, and read before returning a focused result. It exposes one
normal MCP tool named `code`; Code Mode is an optional wit workflow, not an MCP protocol
requirement.

Example MCP client configurations using both supported entrypoints:

```json
{
  "mcpServers": {
    "wit-direct": {
      "command": "wit",
      "args": ["mcp", "--transport", "stdio", "--mode", "direct"],
      "env": {
        "WIT_CACHE_DIR": "/tmp/wit-mcp-cache"
      }
    },
    "wit-code-experimental": {
      "command": "wit",
      "args": ["mcp", "--transport", "stdio", "--mode", "code"]
    }
  }
}
```

Omit `--mode` from either entrypoint to select direct mode. The equivalent explicit commands are
`wit mcp --transport stdio --mode direct|code` and `wit-mcp --mode direct|code`. Both are native
binaries; Code Mode starts a hidden child of the installed executable and requires no Node.js,
npm, Wrangler, Cloudflare, or external JavaScript runtime. Both entrypoints write MCP protocol
frames only to stdout and diagnostics to stderr.

`wit_open` uses the branch-keyed stale-while-revalidate cache by default and reports that state explicitly. Set `freshness: "require_fresh"` to refresh a branch before pinning it. Tags and full commit SHAs are fetched directly into the immutable server-lifetime snapshot store. Pull-request head refs are not yet resolved directly; pass the PR head's full commit SHA.

### Experimental Code Mode

The `code` tool accepts an async JavaScript function body, not TypeScript and not a complete module.
Call `codemode.wit.help()` for the method list, signatures, examples, and result limits, or
`codemode.wit.help("read")` for one method. Use `await`, ordinary JavaScript control flow, and the
generated `codemode.wit` methods `findRepositories`, `refs`, `open`, `list`, `searchCode`, `read`,
`ast` and `context`. Unknown method errors include a nearest-name suggestion. The Rust operation
registry generates the [TypeScript declarations](crates/wit/codemode.wit.d.ts) and
[worker methods](crates/wit-quickjs-spike/src/codemode.methods.json).

Use `codemode.wit.ast` to find a definition and pass its exact span to `read` in the same call.

```js
const { snapshot_id } = await codemode.wit.open({ repo: "thehumanworks/wit" });
const { items } = await codemode.wit.ast({
  snapshot_id, path: "crates/wit/src/ast.rs", name: "^line_range$"
});
if (!items.length) return { snapshot_id, items };
const { path, start_line, end_line } = items[0];
return await codemode.wit.read({ snapshot_id, path, start_line, end_line });
```

When the repository name is fuzzy, discovery stays in Code Mode:

```js
const repositories = await codemode.wit.findRepositories({
  pattern: "ratatuizilla",
  max_items: 5
});
return repositories.items.map(repo => repo.full_name);
```

This example performs open, search, and precise read in one Code Mode invocation and returns only
provenance-bearing evidence:

```js
const opened = await codemode.wit.open({ repo: "thehumanworks/wit" });
const matches = await codemode.wit.searchCode({
  snapshot_id: opened.snapshot_id,
  queries: ["fn code_tool_description"],
  path_prefix: "crates/wit/src",
  glob: "**/*.rs",
  exclude: ["**/tests/**"],
  max_results: 4,
  max_bytes: 16_384
});
const match = matches.items[0];
if (!match) return { snapshot_id: opened.snapshot_id, items: [] };

const read = await codemode.wit.read({
  snapshot_id: opened.snapshot_id,
  path: match.path,
  start_line: match.start_line,
  end_line: match.end_line,
  max_bytes: 16_384
});
return read;
```

In Code Mode, `read` defaults to `format: "text"`, which returns `text` plus one top-level
provenance envelope instead of repeating it for every line. Use `format: "lines"` for
`{ line_number, text }` pairs or `format: "structured"` for the full per-line shape. Use
`list({ ..., format: "paths" })` for a compact paths-only listing. `searchCode` accepts
`path_prefix`, one `glob` or several `globs`, and `exclude` globs so broad matches do not flood
changelogs, examples, or generated paths. Direct MCP keeps its structured list/read defaults.

Snapshots live only for the parent MCP server process; after restart, call `open` again. A snapshot
can be reused by later `code` calls while that parent remains alive. Pagination is never implicit:
when `has_more` is true, pass `next_cursor` as `cursor` with the same method arguments and
`snapshot_id`. Cursors are opaque and bound to the operation, snapshot, and normalized arguments.
Return one focused JSON-serializable value. Page budgets report `serialized_bytes`,
`remaining_bytes`, and a `warning` near `max_bytes`. Final JSON is rejected atomically rather than
truncated; an oversized-result error reports the actual limit and points to the compact read/list
formats. Repository evidence should retain `repo`, `commit_sha`, `snapshot_id`, `path`, `blob_sha`,
and line ranges from the host results.

Code runs with fixed fail-closed limits: 32 KiB of source, 10 seconds wall time, 16 host calls (at
most 4 concurrent), 8 page-producing calls, 2 snapshot opens, 64 KiB per host result, 256 KiB of
cumulative host results, and a 48 KiB final result. The sandbox has no filesystem, network,
environment, process, subprocess, shell, or module-loader capability. GitHub credentials, cache and
snapshot access, and every privileged operation remain in the Rust parent; code cannot raise its
own budgets or invoke arbitrary MCP/host APIs.

Host-operation failures are catchable JavaScript `Error` objects with stable `code`, `operation`,
and redacted `message` fields. MCP-level policy/resource failures return structured `code` and
`message`; cancellation and timeout use `cancelled` and `deadline_exceeded`. A timed-out, cancelled,
wedged, crashed, or malformed worker is killed and reaped; each invocation uses a fresh worker, so
the next call can recover without reusing worker state. Worker stderr is continuously drained, but
only its capped byte count and truncation flag are retained—content is not returned or logged.
Generated source is held only for the invocation and is not persisted or logged. Do not
place secrets in generated source or returned values. Parent-side diagnostics redact privileged
operation failures, and Code Mode clears `OpenResult.cache.last_error` because it can contain paths
or token-shaped backend text.

The checked-in [benchmark status](benchmarks/codemode/results/status.json) says the external model
evaluation has not run, promotion is ineligible, Code Mode is experimental, and direct is the
recommendation. Therefore wit currently makes no token, call-count, or latency improvement claim.
Code Mode can leave experimental status only after a complete report passes every predeclared gate
in the [benchmark contract](benchmarks/codemode/README.md), including correctness and provenance
with no regression from direct mode, the composition-heavy reduction threshold, latency/startup
ceilings, and the invalid-call ceiling. Missing, incomplete, or failed evidence keeps the status
experimental, and the fail-closed recommendation remains direct mode.

See the [Code Mode security boundary](docs/codemode-security.md) for the complete limits and error
contract and the [native release contract](docs/codemode-release.md) for packaging, target, license,
SBOM, and size evidence.

The implementation status and remaining verification work for the snapshot, pagination, and semantic-tool foundations are recorded in [Direct MCP foundation status](docs/direct-mcp-foundation-status.md).

## Global Options

| Flag | Description |
|------|-------------|
| `--ignore <PATH\|GLOB>` | Exclude files/directories/globs from file operations. Repeat the flag to provide multiple patterns. |

Ignore examples:

```bash
wit tree -r ratatui/ratatui --ignore '.github' --ignore 'assets/**'
wit ls -r ratatui/ratatui src --ignore 'generated'
wit rg 'fn main' -r ratatui/ratatui --ignore '.git' --ignore '*.lock'
wit cat -r ratatui/ratatui src/main.rs --ignore 'src/main.rs'   # blocked (explicitly ignored)
```

`search` ignores `--ignore`, because repository discovery is done through GitHub's repository search API rather than cached file traversal.

`wit --version` (or `-V`) prints the installed version, which is the `crates/wit` crate version; the release and npm workflows check it against the release tag and the npm package version.

## Commands

| Command | Alias | Description |
|---------|-------|-------------|
| `session` | | Reuse a pinned snapshot in RAM |
| `dep` | | Follow a Cargo or npm dependency to its GitHub commit |
| `search` | `s` | Find repositories |
| `branches` | | List remote branches with default-branch comparison metadata |
| `cache` | `c` | Refresh or pin a snapshot |
| `tree` | `t` | List paths recursively |
| `ls` | | List a directory |
| `cat` | | Read files or line ranges |
| `rg` | `grep` | Search file contents |
| `sed` | | Transform text with sed |
| `head` | | Read the first lines |
| `tail` | | Read the last lines |
| `ast` | | Find definitions or query syntax |
| `skill` | | Manage the agent skill |
| `mcp` | | Start wit MCP (direct by default; Code Mode experimental) |

This table mirrors `wit --help`; `crates/wit/tests/cli_help.rs` fails when they differ, and snapshots every command's `--help` under `crates/wit/tests/snapshots/help/` (regenerate with `WIT_UPDATE_HELP_SNAPSHOTS=1 cargo test -p wit --test cli_help`).

### session

Use one process for follow-up questions against a public repository.
The first line on stderr names the pinned commit. Each completed command
reports its input line and abbreviated commit after flushing stdout.

```bash
wit session pallets/flask --scope src/flask \
  --ref 49943b5a94413a530761350f04e896f76e8d620e <<'WIT'
rg TRAP_HTTP_EXCEPTIONS src/flask/app.py
cat --lines 228-229 src/flask/app.py
ast symbols --name '^Flask$' src/flask/app.py
WIT
```

Pass the repository, `--ref` and optional `--scope DIR` once. Paths stay
relative to the repository root. Send one command per line, up to 64 KiB,
with shell-style quoting and an optional leading `wit`. Supported commands
are `rg`, `ls`, `tree`, `cat`, `head`, `tail`, `ast` and read-only `sed`.
No shell expansion, local script files or nested stdin readers. Put
`--ignore` on the session to exclude paths throughout the investigation.

Without a scope, the session loads directories on demand. A repository-wide
search requests the complete tree and fails explicitly if GitHub truncates it.
The directory index and an 8 MiB blob cache live in RAM. Evicted files can be
fetched again at the same commit. EOF or a command error ends the session.
Start another to refresh. Independent processes keep their own caches.

### dep

Follow a Cargo or npm import to the GitHub commit recorded for that dependency.
For example, Codex pins a [fork of Crossterm](https://github.com/openai/codex/blob/ad29dc197acc3e38c27f01969b6826214825e188/codex-rs/Cargo.lock#L6704).
This prints the definition from the fork, including its source range.

```bash
wit dep crossterm openai/codex --ref ad29dc197acc3e38c27f01969b6826214825e188 \
  --from codex-rs/Cargo.lock -- ast symbols --source --name '^enable_raw_mode$' src/terminal.rs
wit dep rand openai/codex --from codex-rs/tui/src/tui.rs
wit dep follow-redirects axios/axios --from lib/adapters/http.js -- ls
```

Without a trailing command, stdout contains `owner/repo@SHA`. With `-- COMMAND`,
stdout contains the result of one [session read](#session) against that commit.
Use paths relative to the dependency repository. Stderr identifies the consumer
commit and lockfile line, plus the upstream package directory when recorded.
In MCP and Code Mode, pass `dependency` and optionally `from` to `wit_open`.
Use the returned `snapshot_id` for upstream reads and `dependency` for the
consumer evidence. The parent `ref` always selects the consuming project.

- Supply a package name or an import path such as `crossterm::terminal` or
  `@scope/package/subpath`. The package is resolved, with no inference about
  conditional builds, re-exports or which functions run.
- `--from FILE` selects the nearest lockfile. Rust uses the enclosing package,
  including renamed and workspace dependencies. JavaScript and TypeScript
  follow the nearest locked `node_modules` entry. A manifest or directory
  also works. Pass a lockfile directly to skip discovery.
- Without `--from`, Wit checks matching root lockfiles. When absent it looks
  for up to eight nested locks in a complete tree. If several sources match,
  specify the importing file or an exact version such as `rand@0.9.3`.
- Uses public GitHub.com repositories in RAM. Git pins require a full commit.
  For crates.io, Wit checks the downloaded archive against the locked SHA-256
  and reads Cargo's repository and revision metadata in memory (8 MiB compressed,
  32 MiB expanded). For npm v2/v3 lockfiles, the official registry's release
  identity, tarball URL and integrity must agree before Wit uses `gitHead`.
  Registry requests carry no GitHub credentials. No packages are installed or
  executed. The commit is publisher-supplied evidence. Generated files in a
  release can differ from the Git tree. Unsupported sources, dirty Cargo
  checkouts and missing pins produce errors.

### search (alias: s)

Discover repositories using **GitHub’s repository search API** only. Results are ordered by **stars** and the table shows **stars**. Use `-p/--pattern` for a repository-name filter, `-l/--lang` for a GitHub `language:` qualifier, and `-q/--query` to pass raw GitHub repository-search terms and qualifiers through unchanged.

Set **`GITHUB_TOKEN`** for higher GitHub rate limits. GitHub’s `language:` filter must match [GitHub language names](https://github.com/search?q=language%3ARust&type=repositories). `wit search` fetches only enough GitHub pages to satisfy `--limit` (default: `10`, max: `1000`). GitHub may return at most 1000 repositories per query; if GitHub sets `incomplete_results`, a warning is printed.

```bash
wit search -p 'ratatui' -l 'Rust' --limit 20                 # Rust repos named ratatui (by stars)
wit search -q 'stars:>1000 topic:tui archived:false'         # Raw GitHub qualifiers
wit search -p 'auth' -q 'user:ory language:Go pushed:>2025-01-01'
```

| Flag | Long | Description |
|------|------|-------------|
| `-p` | `--pattern` | Optional repository-name filter (`in:name`) |
| `-l` | `--lang` | Optional GitHub `language:` qualifier |
| `-q` | `--query` | Raw GitHub search terms and qualifiers, passed through as-is |
| `-n` | `--limit` | Maximum repositories to print (default `10`, max `1000`) |

### branches

List GitHub branches under `refs/heads` before choosing a value for `--ref` on cache/read commands.

```bash
wit branches -r ratatui/ratatui
```

The output includes branch name, default marker, tip SHA, tip commit author, tip commit time, ahead and behind counts, graph-merged status, created time, and created source. Ahead, behind, and merged are computed against the repository default branch; merged means the branch tip is reachable from the default branch, not PR or squash-merge state. Created time is inferred from the first unique commit on the branch when one exists. For the default branch and branches with no unique commits, created time falls back to the tip commit time and the source column says `tip commit fallback`.

### cache (alias: c)

Refill the local disk cache for a repository (or pin a memory snapshot with `--backend memory`). Pass the repository with `-r` / `--repo` (`owner/repo`). Repos are auto-cached on first use by other commands. The refill tries the [shared cloud cache](#shared-cloud-cache) for the branch commit first and clones from GitHub when that fails.

```bash
wit cache -r ratatui/ratatui                    # Force refresh of the default branch
wit cache -r ratatui/ratatui --ref main         # Force refresh a named branch
```

### Cache freshness

Repo-reading commands (`tree`, `ls`, `cat`, `rg`, `sed`, `head`, and `tail`) use a branch-keyed stale-while-revalidate cache by default: `wit` serves the cached selected branch immediately when it is present, then quietly checks the remote branch and refreshes the cache when the commit SHA changed. Concurrent freshness checks for the same repository and branch are coalesced, and their remote SHA lookup does not block other valid warm-cache reads. Without `--ref`, the selected branch is the repository's default branch. A cold cache still clones before the read can continue.

Run `wit branches -r owner/repo` to list available branch names with ahead/behind, graph-merged, author, tip, and created-time metadata before passing one to `--ref`.

Use `--ref REF` on `cache`, `tree`, `ls`, `cat`, `rg`, `sed`, `head`, `tail`, or `ast` to read a branch, a tag, or a full 40-character commit SHA instead of the repository default branch. `--branch` is an alias, so existing scripts keep working:

```bash
wit cache -r ratatui/ratatui --ref main
wit cat --ref main -r ratatui/ratatui README.md
wit rg --ref v0.29.0 'impl Widget' -r ratatui/ratatui
wit sed -n --ref 0123456789abcdef0123456789abcdef01234567 -r ratatui/ratatui '40,80p' src/lib.rs
```

A branch uses the stale-while-revalidate cache above. A tag or commit SHA is fetched once at depth 1 into an immutable per-commit entry (`WIT_CACHE_DIR/<owner>/<repo>/commits/<sha>/`) and later reads use it with no network call; a tag name is still resolved with `git ls-remote` on each read. An unknown ref fails and names the accepted forms.

Every disk read prints the ref and the exact commit it served on stderr, in the same shape as the memory backend:

```text
snapshot: backend=disk repo=ratatui/ratatui ref=refs/heads/main commit=<sha> cache=branch
```

`cache=pinned` marks a tag or commit read. Because branch reads revalidate in the background, two reads of a branch can come from different commits; pass `--ref <sha>` from the first read to keep a multi-step investigation on one commit.

Use `--refresh-cache` on a repo-reading command when that specific read must wait for a fresh cache for the selected branch:

```bash
wit tree --refresh-cache -r ratatui/ratatui src
wit rg --ref main --refresh-cache 'impl Widget' -r ratatui/ratatui
```

`wit cache -r owner/repo` is also a force-refresh command for the default branch; add `--ref BRANCH` to refresh that named branch. Internally, cache entries are stored per repository and branch under `WIT_CACHE_DIR`, with metadata recording the branch name and current SHA. No public `--max-age` or TTL option exists.

### Shared cloud cache

A disk read tries the local cache, then the shared cloud pack cache, then a GitHub clone. When the local cache is cold (or the branch moved, or `--refresh-cache` / `wit cache` forces a refill), `wit` first asks a shared, read-only, no-login pack cache for the commit it just resolved with `git ls-remote`, and only clones from GitHub when that fails. Release builds use the hosted instance (`https://wit-cache.rodat-human-ada.workers.dev`, source in [`services/wit-cache`](services/wit-cache)); debug builds leave it off (`cargo run`, `cargo test`). Setting `WIT_CACHE_URL` to a valid URL turns it on in any build, and packagers can bake another default with `WIT_DEFAULT_CACHE_URL` at build time. The memory backend never uses it.

- The cache stores one depth-1 git pack per public `owner/repo` + commit. A miss answers `404` right away and queues an anonymous fill, so the first reader clones from GitHub as before and later readers download the pack.
- The pack is untrusted: `wit` rebuilds the bare cache itself (own `shallow`, refs, HEAD, and config) and accepts it only after `git index-pack --strict`, a connectivity walk, and a HEAD check against the commit GitHub reported. A miss, corrupt or truncated pack, wrong commit, oversize pack, timeout, or any HTTP error falls back to the normal GitHub clone.
- Requests carry no credentials (no `GITHUB_TOKEN`, no Authorization header), and the service stores only what an anonymous clone can fetch, so private repositories never enter it.
- `metadata.json` in each cache entry records `"fill_source": "cloud"` or `"github"`.

| Variable | Default | Meaning |
|---|---|---|
| `WIT_CACHE_URL` | hosted instance (release builds), off (debug builds) | Cache base URL. Set to `off`, empty, `0`, `false`, `no`, `none`, or `disabled` (any case) to disable. Must be `https://` (or `http://` on loopback) without embedded credentials, query, or fragment; anything else also disables it. |
| `WIT_CACHE_TIMEOUT_MS` | `60000` | Total time allowed for the pack download before falling back (connect timeout is 3 s). |
| `WIT_CACHE_MAX_BYTES` | `536870912` (512 MiB) | Largest pack the client will download. |

```bash
WIT_CACHE_URL=off wit tree -r openai/codex                          # always clone from GitHub
WIT_CACHE_URL=http://127.0.0.1:8787 wit tree -r openai/codex        # local `wrangler dev`
curl -s https://wit-cache.rodat-human-ada.workers.dev/v1/stats       # storage and budget counters
```

Hosted limits: 30-day retention, 512 MiB per pack, 3 GB total (oldest evicted first), 300 fills per day, and per-IP rate limits. See [ADR 0009](docs/adr/0009-shared-cloud-pack-cache.md) for the design and cost reasoning. Its invariants (single-flight, daily budgets, the storage cap, takedowns, content integrity, and the free-tier arithmetic at the deployed limits) are proved in Lean under `formal/` and checked against the code by `scripts/check_formal.sh` ([ADR 0010](docs/adr/0010-formal-proofs.md)). So are the claims `wit cache --help` makes about this section and the next (default backend, read order, release and debug defaults, disable values): `formal/Wit/CacheSource.lean` proves them against values extracted from both the help text and the code.

### Snapshot backends (disk vs memory)

Repo commands (`cache`, `branches`, `tree`, `ls`, `cat`, `rg`, `sed`, `head`, `tail`, `ast`) default to the **disk** backend: the local bare-repo cache above, filled from the shared cloud cache or a GitHub clone. Pass `--backend memory` (or set `WIT_SNAPSHOT_BACKEND=memory`; the flag wins over the variable) to load a **public** repository over the GitHub API into RAM with **zero** `WIT_CACHE_DIR` writes and no shared cloud cache. The CLI prints the repository, commit and backend on stderr.

On GitHub.com, when a token or local `gh` login is available, native CLI
file reads can fetch up to eight explicit paths from one commit in one
GraphQL request. Searches can batch up to 32 selected files at a time.
For a single directory, Wit can read the subtree directly even when GitHub
truncates the repository-wide tree. Pass the directory as a positional
path for this optimization. Missing or incomplete batches fall back to REST.
Anonymous and enterprise reads use REST. Broad CLI memory scans skip
binary files and files over 1 MiB. Use `--show-skipped` to locate gaps.

If you know the file, name it directly. For example, these commands
find and read the [SQLite version bundled with Node.js](https://github.com/nodejs/node/blob/191b8584e245a1badb02842c258e7c86a099cfe0/deps/sqlite/sqlite3.c#L470)
without cloning Node.js.

```bash
rev=191b8584e245a1badb02842c258e7c86a099cfe0
wit rg --backend memory --ref "$rev" -m 1 '^#define SQLITE_VERSION ' nodejs/node deps/sqlite/sqlite3.c
wit cat --backend memory --ref "$rev" -n --lines 470 nodejs/node deps/sqlite/sqlite3.c
```

In memory mode, `rg` with one file, `cat --lines`, `cat --ranges`,
`cat --full`, `head` and `tail` accept text files up to 16 MiB each.
The same applies in `wit session`. Plain `cat`, `sed`, syntax searches,
`--pair-tests` and broader CLI searches keep their previous limits.
Finite line reads can stop after the requested line. A search or tail
can transfer the full file. Only complete blobs that fit the 8 MiB
cache can be reused. A later read may fetch the same file again.

Memory covers `tree` / `ls` / `cat` / `rg` / `sed` / `head` / `tail` / `ast` (including `--ref`, `--ignore`, `-l`, and `-n` where those flags apply). `wit cache --backend memory` resolves the commit to reuse via `--ref` instead of cloning. `wit branches --backend memory` lists branches via the GitHub API. `wit search` always uses the GitHub REST API and never needs the disk cache.

Pass the repository as a positional `owner/repo` or with `-r/--repo` (if both are given they must match):

```bash
wit tree octocat/Hello-World
wit tree octocat/Hello-World --backend memory
wit ls   octocat/Hello-World
wit cat  octocat/Hello-World README
wit rg 'Hello' octocat/Hello-World --backend memory
wit head -n 5 octocat/Hello-World README --backend memory
wit cache octocat/Hello-World --backend memory
wit branches octocat/Hello-World --backend memory
```

See `docs/nofS-snapshot.md` and `bash scripts/nofS_demo.sh` for the no-FS demo.

### tree (alias: t)

Show the file tree of a repository (or subtree). Pass the repository with `-r` / `--repo` (`owner/repo`). Use `-l` for line counts and token estimates. A tree longer than 300 lines prints only its top levels, with the file count of each deeper directory, and a note with the next command; `--full` prints every file, and `WIT_TREE_MAX_LINES` sets the limit (0 turns it off).

```bash
wit tree ratatui/ratatui                # Full repo tree
wit tree ratatui/ratatui src/widgets    # Only the widgets subtree
wit tree -l -r ratatui/ratatui src      # With line counts and token estimates
wit tree octocat/Hello-World --backend memory
```

### ls

List immediate children. Pass the repository with `-r` / `--repo` (`owner/repo`). Use `-l` for file sizes.

```bash
wit ls -r ratatui/ratatui                    # List repo root
wit ls -r ratatui/ratatui src/widgets        # List a subdirectory
wit ls -l -r ratatui/ratatui src             # With line counts and token estimates
```

For a large public repository, start with `wit ls --backend memory torvalds/linux`.
The native CLI requests a single level, so GitHub's recursive tree limit
doesn't block browsing. For a nested path it can fetch the directory directly
with a GitHub.com login, or follow the parent directories over REST. A
submodule is labelled and never followed. An incomplete directory produces
an error. For MCP use `wit_list` with `depth: 1` and `format: "paths"`.
Follow `next_cursor` while `has_more` is true. A later search uses its own
scope at the same commit.

### cat

To investigate a Python failure, pipe a traceback or issue report into
`cat --traceback`. For [Click issue 2742](https://github.com/pallets/click/issues/2742)
this reads the call on line 869 and its caller on line 83.

```bash
gh issue view 2742 -R pallets/click --json body --jq .body | \
  wit cat --traceback -n --backend memory pallets/click
```

Wit uses an explicit `--ref` or an unambiguous numeric tag reported for the
repository name, such as `click: 8.1.7` or `click==8.1.7`. Supply the tag
yourself when package and repository names differ or the tag needs a `v`.
Wit never silently uses the default branch. It matches installed package
paths against the repository, checks quoted source, and reads at most two
files in the last matching stack. Missing echoes are marked unverified.
An ambiguous, blank or contradictory crash location produces an error.
If only the caller is uncertain, the crash excerpt says so.

Input is limited to 64 KiB and 128 Python frames. Use only the relevant
stack when passing reports that might contain unrelated private data.
The mapper reads indexed repository files, never local paths from the stack.

After a search, pass the relevant locations to `cat --ranges` together.
Wit resolves the commit once, reads each distinct file once and prints
`path:start-end` headers in the requested order. Use `-n` for individual
source line numbers. For example, compare two defaults with the code
and test that use them.

```bash
wit cat --backend memory --ranges pallets/flask \
  --ref 49943b5a94413a530761350f04e896f76e8d620e \
  src/flask/app.py:228-229 src/flask/sansio/app.py:911-927 \
  src/flask/app.py:901-907 tests/test_basic.py:1089-1097
```

Ranges are one-based and inclusive. Use `path:N` for one line and `path:N-`
through the end. An end past EOF clips to the last line. If a file is
unreadable or a range starts past EOF, the batch fails without printing
partial source. The default 500-line budget covers the whole batch,
including repeated lines. Narrow it, pass `--full` or set
`WIT_CAT_MAX_LINES` (0 disables the limit). This controls output.
Authenticated GitHub.com reads group up to eight paths at a time and
pin subsequent groups to the same commit. For a large file Wit can stop
at the last requested line across the group. See the [range benchmark](benchmarks/navigation/README.md#follow-up-reading-several-locations-at-once).

For one file, use `cat -n --lines START-END` or omit `--lines` for the file
itself. Single-file reads preserve line endings, including a missing final
newline. The same applies to `head` and `tail`, where `-n 0` prints nothing.
Single-file reads print a continuation hint when truncated.
Without `--ranges`, filenames containing colons remain literal.

```bash
wit cat -r ratatui/ratatui Cargo.toml             # Print file
wit cat ratatui/ratatui/Cargo.toml                # Repo and path in one argument
wit cat --full -r ratatui/ratatui src/lib.rs      # Whole file past the 500-line limit
wit cat -n -r ratatui/ratatui src/lib.rs           # With line numbers
wit cat -b -r ratatui/ratatui README.md            # Number non-blank lines only
```

| Flag | Long | Description |
|------|------|-------------|
| `-r` | `--repo` | GitHub repository (`owner/repo`) |
|      | `--ref` | Branch, tag, or full commit SHA to read instead of the default branch (alias `--branch`) |
| `-L` | `--lines` | Select one range in one file |
| | `--ranges` | Read one or more `path:start-end` excerpts together |
| | `--traceback` | Locate a Python crash and its caller from stdin at the reported revision |
| `-n` | `--number` | Number all output lines |
| `-b` | `--number-nonblank` | Number non-blank lines only (overrides -n) |
| `-s` | `--squeeze-blank` | Suppress repeated empty lines |
| `-E` | `--show-ends` | Show `$` at end of each line |
| `-T` | `--show-tabs` | Show TAB as `^I` |
| `-A` | `--show-all` | Equivalent to `-ET` |
|      | `--full` | Disable the output line limit (default 500) |

### ast symbols

`wit ast symbols --name REGEX --source owner/repo [PATH ...]` prints the
matching definition lines under `path:start-end` headers. The range is
one-based and inclusive. Use an anchored name like `'^parse$'` for exact
matches. Multiple files or directories share a single snapshot. Nested and
overlapping lines appear once. Output stops at 64 KiB with a diagnostic on
stderr. Narrow the paths or use `cat --lines` if a definition is too long.
Omit `--source` for an outline or add `--json` to the outline for metadata.
The supported languages are Rust, Python, JavaScript, TypeScript, TSX, Go,
Java and C. Use `rg` for other languages and for references.

When several types define the same method, use `--member` with the type
and method together. For example, Click has several declarations of
`invoke`. This reads just [Group's implementation](https://github.com/pallets/click/blob/656c391b60c93f2cb052967f7e9c66a8d678900d/src/click/core.py#L2429-L2493).

```bash
wit ast symbols --member Group.invoke --source pallets/click src/click/core.py \
  --ref 656c391b60c93f2cb052967f7e9c66a8d678900d --backend memory
```

Use `Type.method` or `Type::method` with two case-sensitive identifiers.
Wit checks the immediate declaring class or interface, a Go receiver
(`response.Write`), or a Rust trait or implementation target (`IterMut::next`).
Use the short type name without generic arguments or module paths.
All matching declarations remain visible, including overloads and
same-named types in different files. Narrow by path when needed.
The lookup covers declared methods in the supported languages except C.
It does not follow inheritance, resolve runtime dispatch or find calls.
Use `--name` for a regex on the unqualified name. The same options work
in `wit session`.

If you only know a name, try an exact lookup with no path.

```bash
wit ast symbols --backend memory --name '^tcp_sendmsg_locked$' torvalds/linux \
  --ref 64d0b2eb8742862beb59c400a33fafcf924f1165
```

This finds `net/ipv4/tcp.c:1122-1467`. On large repositories the authenticated
memory backend can ask GitHub code search for candidate paths. Wit parses
those files at the requested commit. GitHub indexes the default branch, so
older definitions, renamed files or unindexed code can be missing. Check
stderr before claiming absence. Pass a file or directory for a scoped scan.
See the [pinned replay](benchmarks/navigation/README.md#finding-and-citing-evidence-on-21-december-2026).

For a Python public API, pass one entry module and an exact name. For example,
this command follows Flask's public binding to its helper at the same commit.

```bash
wit ast symbols --export redirect pallets/flask src/flask/__init__.py \
  --ref 49943b5a94413a530761350f04e896f76e8d620e --backend memory
```

The first citation is `src/flask/__init__.py:18`. The implementation is
`src/flask/helpers.py:254-278`. Add `--json` for the ordered chain.
Wit follows explicit `from … import …` statements and aliases to top-level
definitions, including relative imports and same-package imports in root or
`src/` layouts. It reads up to 12 files, or fewer with `--max-files`.
Dynamic bindings, ambiguous targets, exclusions and cycles are unresolved.
No Python code is executed.

#### Selecting a Go target

Pass `--go-target OS[/ARCH]` to `ast symbols`, `ast query` or `rg`. At
this commit, the same symbol has separate Unix, Windows and Plan 9 bodies.

```bash
wit ast symbols --go-target linux/amd64 --name '^openFileNolog$' \
  golang/go src/os --backend memory \
  --ref 203c30e5a71d9c7be4c271af79364a1120c6c541
```

This selects production `.go` files using filename suffixes and
`//go:build` or legacy `// +build` headers. Go's `unix` tag and OS aliases
apply. `_test.go` files and known mismatches are excluded. An unresolved
condition, such as an unspecified CPU, `cgo`, a toolchain version or a
custom tag, is a reported gap. Use `--show-skipped` to see paths and
inspect them directly if needed. Wit does not run a compiler, resolve
the package graph or check whether the OS and CPU pair can be built.

### rg

Wit shows long lines around the first match and marks cuts with `[…]`.
The default excerpt uses about 240 bytes of source. If a match alone is
longer, Wit shows both ends. Add `--full-lines` for byte-for-byte comparison
with the original search output. Counts and line numbers stay the same.

```bash
wit rg --backend memory -m 1 -- '--bs-backdrop-zindex:' twbs/bootstrap dist/css/bootstrap.min.css
wit rg --backend memory 'hack/make-rules/test[.]sh' kubernetes/kubernetes Makefile
```

The second command follows `Makefile` to `build/root/Makefile`. Across
reads, listings and searches, explicit paths follow relative Git links
within the same commit. Cite the destination. `ls` marks links with
`[symlink]`. Broad searches scan each ordinary path once and skip link
text. Explicit aliases, intermediate links and destinations respect
exclusions. For a linked directory, filter its descendants by their
destination paths. Broken links, cycles and links outside the repository
fail explicitly.

To check a rule against a test, use `--pair-tests` with **one exact,
case-sensitive identifier**. A single lookup shows Flask's disabled
default, the condition that enables trapping, and the test that sets
the flag and expects `NotFound` after a 404.

```bash
wit rg --pair-tests TRAP_HTTP_EXCEPTIONS pallets/flask src tests \
  --backend memory --ref 49943b5a94413a530761350f04e896f76e8d620e
```

Wit searches the languages supported by `ast` and keeps up to one
assignment, one production use and one test. It favors conditions and
tests with visible checks. A setting in a pytest parameter list can lead
directly to the test body. Test excerpts show up to 24 lines and mark
cuts in a known function. Wit skips comments and prose in docstrings.
Check the excerpts before inferring runtime behavior. Wit never runs the
test. A missing side is reported when only production or only test code
matches. Use the usual path, glob and ignore filters to narrow the search.

`wit grep` is an alias for `wit rg`. Both recurse by default. Add `--heading`
to print each path once, with `N:` for matches and `N-` for context. `-m` counts matches
across the repository in path order. Overlapping context appears once and
`-A` still includes lines after the last permitted match.

Use `-W` to see why a message appears. This search returns Cobra's
`findSuggestions` method, including the earlier `DisableSuggestions` check.

```bash
wit rg -W 'Did you mean this' spf13/cobra command.go \
  --ref 27be41434d8149d6d08273b751ec070ad9bf6479 --backend memory
```

For languages supported by `ast`, Wit includes up to 60 lines of the innermost
function or method per hit. A truncated excerpt keeps the hit and identifies
the full range. Other hits retain ordinary line context.

`rg` and `ast` warn on stderr when a scan skips oversized or non-text files,
including when stdout is empty. Add `--show-skipped` for the paths and reasons.
Paths removed by filters do not count. An empty partial scan cannot establish
that a setting is absent. Network and API failures still fail the command.

Search file contents (ripgrep-style). Pass the repository with `-r` / `--repo` (`owner/repo`). Use `-l` to find files, `-g` to filter by type.

```bash
wit rg --files -g '*.rs' ratatui/ratatui src          # List paths without fetching file bodies
wit rg 'impl Widget' -r ratatui/ratatui              # Find implementations
wit rg -l 'struct.*Frame' -r ratatui/ratatui          # List files containing pattern
wit rg -g '*.rs' -i 'todo' -r ratatui/ratatui         # Case-insensitive in .rs files
wit rg -C 3 'fn render' -r ratatui/ratatui             # 3 lines of context
wit rg -l --long 'Widget' -r ratatui/ratatui           # File list with line counts
wit rg -n 'fn render' ratatui/ratatui src/widgets      # Only under these paths (like ripgrep)
```

Paths after the repository limit the search to those files or directories.
A missing path fails with suggestions when available. The CLI now compiles
globs once per scan for `rg` and `ast`. A slash-free glob matches the
basename. Use `src/*.rs` for direct children, `src/**/*.rs` for descendants
and `!*.rs` to exclude Rust files. Invalid patterns report an error.

| Flag | Long | Description |
|------|------|-------------|
| `-r` | `--repo` | GitHub repository (`owner/repo`) |
|      | `--ref` | Branch, tag, or full commit SHA to search instead of the default branch (alias `--branch`) |
| `-i` | `--ignore-case` | Case insensitive search |
| `-S` | `--smart-case` | Case-insensitive if pattern is all lowercase |
| `-w` | `--word-regexp` | Match whole words only |
| `-v` | `--invert-match` | Show non-matching lines |
| `-m` | `--max-count` | Maximum matches to show; omit for unlimited, use `0` for no matches |
| `-W` | `--function-context` | Show the enclosing function or method with its line range |
|      | `--full-lines` | Show whole lines, including long matches and context |
|      | `--pair-tests` | Pair one identifier with production and test excerpts |
|      | `--go-target OS[/ARCH]` | Search production Go files for the target |
|      | `--show-skipped` | List skipped files and reasons on stderr |
| `-C` | `--context` | Lines of context before and after matches |
| `-B` | `--before-context` | Lines of context before matches |
| `-A` | `--after-context` | Lines of context after matches |
| `-g` | `--glob` | Glob pattern to filter files (e.g., `*.rs`) |
| `-t` | `--type` | File type like ripgrep (`rust`, `go`, `py`, `ts`, ...); an alternative to `-g` |
|      | `--files` | List matching paths without reading file contents. Accepts paths, `-g`, `-t`, `--ignore` and `-m` |
| `-l` | `--files-with-matches` | Only show file names with matches |
| `-c` | `--count` | Only show count of matches per file |
|      | `--long` | Show file sizes alongside names (useful with `-l`) |

### sed

Extract or transform file content using sed scripts (POSIX-style, Rust regex). Pass the repository with `-r` / `--repo` (`owner/repo`).

```bash
wit sed -n -r modal-labs/modal-client '320,460p' modal/image.py    # Print line range
wit sed -n -r ratatui/ratatui '/TODO/p' src/lib.rs                 # Lines matching pattern
wit sed -r ratatui/ratatui 's/Widget/Component/g' src/lib.rs       # Substitute text
wit sed -n -r ratatui/ratatui '/^pub fn/p' src/lib.rs              # Extract function signatures
```

**Notes:**
- Pass the repository with `-r` / `--repo` (`owner/repo`). Positional arguments are the sed script and the file path, or only the path when the script comes from `-e` / `-f`.
- Regex uses Rust syntax (not POSIX BRE).
- `sed` operates on a single repo file (no stdin or in-place edits).
- Supports addresses, substitution, hold space, branching, and most POSIX commands.

### head

Print the first N lines of a file (default: 10). Pass the repository with `-r` / `--repo` (`owner/repo`). Use to preview a file before deciding whether to read it fully.

```bash
wit head -r ratatui/ratatui src/lib.rs            # First 10 lines
wit head -n 50 -r ratatui/ratatui Cargo.toml      # First 50 lines
wit head -N -r ratatui/ratatui README.md           # With line numbers
```

### tail

Print the last N lines of a file, or from line N onward. Pass the repository with `-r` / `--repo` (`owner/repo`). Use `-p` to read from a specific line to end-of-file.

```bash
wit tail -r ratatui/ratatui src/lib.rs              # Last 10 lines
wit tail -n 20 -r ratatui/ratatui Cargo.toml        # Last 20 lines
wit tail -p 100 -r ratatui/ratatui src/lib.rs       # From line 100 to end
```

## Packaging & Release

- Every push to `main` triggers `.github/workflows/auto-tag.yml`, which increments the patch version in `Cargo.toml`, creates a new `vX.Y.Z` tag, and pushes it.
- Push a semver tag (for example `v0.2.0`) to trigger `.github/workflows/release.yml`.
- `.github/workflows/release.yml` can also be triggered manually with `workflow_dispatch` (select a `vX.Y.Z` tag ref).
- `.github/workflows/release.yml` validates the tag ref (and that it equals the `crates/wit/Cargo.toml` version), builds Linux/macOS/Windows artifacts on GitHub-hosted runners, checks that the natively smoked binaries' `wit --version` prints the tag version, refuses to publish unless every archive listed in `npm/targets.json` was built (a release missing a platform would become "latest" and break `install.sh` and npm there), uploads `wit-<platform>-<arch>` archives plus `wit-checksums.txt`, and then invokes `.github/workflows/publish-npm.yml`.
- `.github/workflows/publish-npm.yml` publishes `@nothumanwork/wit` from the attached GitHub release assets (the npm version is the tag version), checks that the installed `wit --version` prints it, and can be re-run manually for an existing release tag without rebuilding Rust binaries.
- `install.sh` downloads the matching archive and verifies it against the checksum manifest when available.

## Architecture

```
crates/wit/src/
├── cli.rs           # CLI entry point
├── quick_help.rs    # Short examples for -h
├── session.rs       # Reuse a pinned public snapshot across stdin commands
├── evidence.rs      # Paired production and test excerpts
├── traceback.rs     # Python stack frame matching
├── go_target.rs     # Go filename and header constraints
├── bin/wit-mcp.rs   # stdio MCP server entry point
├── lib.rs           # Library exports (gitops, MCP, sed, search, search_run)
├── mcp.rs           # Agent-native MCP v2 snapshots, tools, cursors, and budgets
├── search.rs        # GitHub repository search, query assembly, limit-aware pagination
├── search_run.rs    # `wit search`: GitHub-only orchestration
├── sed.rs
└── gitops/          # Bare-repo cache, tree, ls, cat, rg, head, tail
    └── cloud.rs     # Shared cloud pack cache fill source (ADR 0009)

crates/wit-contracts/ # Rust command semantics verified with Verus
crates/wits/         # grep.app client + `wits` binary; shared result printing
services/wit-cache/  # Cloudflare Worker behind WIT_CACHE_URL (R2 packs, lazy fills)
formal/              # Lean 4 proofs of ADR 0002/0009 invariants (ADR 0010)
```

### Command contracts

The CLI and MCP server share [executable Verus contracts](crates/wit-contracts/README.md).
Run `bash scripts/check_verus.sh` to verify their postconditions and check that
each rejects an intentionally incorrect implementation. The coverage table
lists the decisions proved for each command and the external components
covered by integration tests. Normal Cargo builds do not require Verus.

## Dependencies

- `clap` - CLI argument parsing
- `shell-words` - Quoted session arguments
- `gix` (gitoxide) - Bare clone + tree traversal + blob reading
- `octocrab` - GitHub REST API (`wit search`)
- `reqwest` - HTTP client (grep.app in `wits`; other HTTP in wit)
- `scraper` - HTML parsing for grep.app snippets (`wits`)
- `grep-regex` / `grep-searcher` / `grep-matcher` - Ripgrep-style search on blobs
- `ptree` - Tree display
- `colored` - Terminal output formatting
- `tokio` - Async runtime
- `serde` - JSON serialization

## GitHub hosts and local authentication

`wit --hostname git.example.com tree owner/repo` selects a GitHub Enterprise
Server. Host precedence is `--hostname` > nonempty `GH_HOST` > nonempty
`GITHUB_HOST` > `github.com`. `GITHUB_HOST` is a wit alias; it is not a documented
GitHub CLI variable. Hosts are DNS names, without a scheme, port or path.
The same flag works on `wit-mcp` and `wit mcp`.

Credentials follow [GitHub CLI environment precedence](https://cli.github.com/manual/gh_help_environment):

| Selected host | Credential precedence |
| --- | --- |
| github.com or a subdomain of ghe.com | `GH_TOKEN`, `GITHUB_TOKEN`, local gh login |
| GitHub Enterprise Server | `GH_ENTERPRISE_TOKEN`, `GITHUB_ENTERPRISE_TOKEN`, local gh login |

Empty token variables are skipped. Enterprise variables never fall back to
public-host variables. These variables select credentials for the chosen host;
use separate local gh logins when working with multiple enterprise hosts.
With no credential, wit attempts anonymous access. When GitHub rejects the
credential for a repository (an expired token, or one scoped to other
repositories), disk-backend reads retry without it and print a note on stderr,
so public repositories stay readable.

To save a login **on your own machine**, run `gh auth login --hostname HOST`.
wit reads it using `gh auth token --hostname HOST`; it never writes credentials.
Remove a saved login with `gh auth logout --hostname HOST` (environment credentials
still take precedence). GitHub CLI uses the system credential store, with a local
plaintext-file fallback when unavailable; see [gh auth login](https://cli.github.com/manual/gh_auth_login).
`GH_CONFIG_DIR` is honored by gh. No login or logout occurs automatically. A running local MCP parent keeps its selected
credentials in memory; restart it after login/logout or changing token variables.
The local gh lookup has a two-second deadline.

```sh
# Public GitHub, anonymous or an existing local login
wit search -q 'language:Rust' --limit 5
# Enterprise repository, using its existing local login or enterprise env token
wit --hostname git.example.com tree owner/repo
GH_HOST=git.example.com wit cat owner/repo README.md --backend memory
wit-mcp --hostname git.example.com --mode direct
```

REST routing uses `https://api.github.com`, `https://api.HOST` for `*.ghe.com`,
and `https://HOST/api/v3` for Enterprise Server, including paginated requests.
Redirects are disabled and API destinations are restricted to the selected origin
and prefix. A nonempty legacy `WIT_GITHUB_API_URL` now fails with migration
instructions before authentication or network access; it is never silently ignored.
Unset it and select a standard GitHub host with `--hostname`, `GH_HOST`, or
`GITHUB_HOST`. This previously undocumented production override also allowed
custom proxies/ports/API paths; there is no equivalent CLI configuration for
those endpoints. Rust embedding applications and tests can explicitly inject a
client base URL with `ReqwestGitHubClient::new`. DNS-only host selection cannot
represent a custom port or API path.
Disk caches for enterprise hosts live under `hosts/HOST` beneath `WIT_CACHE_DIR`.
Git authentication is passed in child-process environment configuration, never in
remote URLs, command-line arguments, or persisted git configuration. Authenticated
requests skip the shared cloud pack cache. If Git reports a missing repository
or rejects Wit's authentication header, Wit retries that read once without
the header. Later requests still use the configured credential, including
when an MCP session moves from a public repository to a private one.

The CLI and local stdio MCP Rust parent hold credentials only in process memory.
Generated Code Mode workers still have no environment, network, or credential
access. Hosted URL API and cache Workers do not gain local-login access or a
credential store. This change supports GitHub hosts, not other git providers.

Hosted URL API credential handling is separate from the local CLI login. Explicit
caller credentials are used only in the request, with request-owned redaction and
no shared/KV cache access for sensitive requests. Existing operator Worker secrets
remain unchanged. See the [hosted authentication and logging limits](showcase/url-api/README.md#credentials-and-hosted-request-isolation), including the limits of application-level protection for external URL/access logs.
