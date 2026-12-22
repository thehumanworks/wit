# No-filesystem repository snapshots

Status: shipped for the repo-reading CLI parity slice (tree/ls/cat/rg/sed/head/tail +
cache pin + branches API) and MCP open/list/read/search/context on memory.

## What changed

`wit` still defaults to the disk cache (`gix` bare clones under `WIT_CACHE_DIR`,
serialized with `fs2`). That path cannot move onto Cloudflare Workers / WASM as-is.

This slice adds a second backend:

| Backend | Mechanism | Disk cache writes | Surfaces |
|---------|-----------|-------------------|----------|
| `disk` (default) | existing bare-repo cache | yes | all CLI reads; MCP open/list/read/search/context |
| `memory` | GitHub REST and native GraphQL batches in RAM | **none** | CLI `tree`/`ls`/`cat`/`rg`/`ast`/`sed`/`head`/`tail`; `cache` pin/prefetch; `branches` via API; MCP `wit_open`/`wit_list`/`wit_read`/`wit_search_code`/`wit_context` |

Shared contract: `wit_snapshot::{SnapshotBackend, RepoSnapshot}` with provenance
(`repo`, resolved ref, `commit_sha`, `tree_sha`, backend label, cache state).

## Pinned browsing

The native `ls` command, unscoped sessions and MCP can resolve a public
commit before building an index. A one-level listing uses the requested
directory, following parent tree IDs over REST when needed. Listings share
bounded directory and blob caches. A recursive search uses a separate
index for its scope and fails if GitHub truncates that tree.

### Finding definitions in large repositories

For `ast symbols` and `wit_ast`, an unscoped ASCII identifier such as
`^parse_fn_params$` or `parse_fn_params` can supply a GitHub code search
term. The original regex still controls matches. With authentication, Wit
can request up to 16 hints when the index is too large or the selected
files exceed the parse limit. A reported repository size of at least
512 MiB lets Wit try this before requesting the recursive tree. A complete
scoped session stays within its own index.

For a direct method lookup, Wit can include the type and method in
the same request. Both identifiers must independently pass the ASCII
hint check. A different type gets a different candidate set. The pinned
syntax tree determines the owner even if a hit only mentions the type
in a comment or at a call site. C files do not consume the method scan
budget.

At most eight eligible paths from the same repository are looked up at
the pinned commit, subject to `max_files`. Tree-sitter checks the source
there. The CLI warns on stderr. MCP sets `coverage.candidates_only` and
clears `coverage.complete`. No search hit can establish that other
definitions are absent. A path restricts the scan to pinned files. An
unavailable search falls back to the ordinary scan where possible.

### Git links

An explicit path can contain relative symbolic links. Resolve at most
40 hops inside one Git tree and reject absolute paths, invalid targets,
submodules and escapes. A link to an ordinary file can use a second
`Commit.file` batch pinned to the first response's commit and root tree.
Directory links and chains use the tree walker. Reads and matches cite
the destination path and blob. An unscoped search visits regular files
only, so links neither duplicate evidence nor turn link text into code.

## Scoped native CLI reads

An authenticated GitHub.com CLI can resolve a public commit and fetch up to
eight explicit files with `Commit.file`. `open_index` omits file text, so
`rg --files` only needs metadata and any explicitly selected link targets. For a single nested directory the CLI
requests its recursive subtree and restores the path prefix. Its provenance
keeps the original commit and root tree IDs. A scoped index guarantees
coverage only for the requested paths.

Memory scans apply glob, ignore, size and language filters before preparing
batches of up to 32 files. A missing, truncated or mismatched batch item
is fetched by its pinned blob ID over REST. The REST fallback runs at most
four concurrent reads in deterministic path order. A failed read such as a
rate limit aborts the search. Binary and oversized files are skipped.

### Large text files

A native memory search can scan a single named file up to 16 MiB. The
path must resolve to a regular file at the selected commit. Symlinks use
their destination. Broader CLI searches keep the 1 MiB scan limit and
MCP text scans keep 4 MiB, even when a glob leaves just one file.
Syntax operations retain their parser limits.

For indexed blobs over 1 MiB within the caller’s limit, the native client
requests [raw Git blob bytes](https://docs.github.com/en/rest/git/blobs#get-a-blob)
by object ID. It checks the response type and pinned size, with a ceiling
of 16 MiB per raw body. A full search needs the whole file. Named CLI
ranges and MCP read pages can stop once their last required LF arrives,
including a page’s lookahead. A line without a final LF needs EOF.
Only the consumed prefix is checked for UTF-8 and NUL bytes on early
return. Early termination does not guarantee a particular network saving.

The 8 MiB cache budget applies to retained data. A read can use a
larger temporary buffer. Prefixes and blobs above the cache budget
never replace cache entries. The WebAssembly host does not need a new
transport.

Anonymous and enterprise clients use REST. WASM retains the recursive open. A CLI `cache` invocation prints a commit pin for subsequent
`--ref` calls. Nothing persists between memory-mode CLI processes.

See [agent navigation benchmarks](../benchmarks/navigation/README.md).

## Why full CLI WASM is still impossible

Evidence from the disk path in `crates/wit/src/gitops/ops.rs`:

- `cache_github_repo` writes bare clones under `WIT_CACHE_DIR` / `.wit/cache`
- `fs2::FileExt` advisory locks (`.cache.lock`) require a real filesystem
- `gix` repository handles are filesystem-backed object stores
- Disk MCP snapshots still use `tempfile::TempDir` + `git clone --bare` when `WIT_SNAPSHOT_BACKEND` is unset/`disk`

Lifting that stack into Workers/WASM would fake a filesystem, not remove the dependency.
The memory backend is the honest no-FS path for repo reads; it does not replace disk.

## MCP memory path (SLT ship gate)

Set `WIT_SNAPSHOT_BACKEND=memory` before starting `wit mcp` (or `wit-mcp`). Then:

- `wit_open` resolves the commit with `MemoryBackend`. Optional `dependency` and `from` inputs open the upstream commit and return the lockfile evidence.
- `wit_list` / `wit_read` / `wit_search_code` / `wit_context` serve that in-memory snapshot
- `cache.state` in the open response is **`memory`** (Architect lock)
- No `PathBuf` / `TempDir` / `gix` / git CLI / `fs2` / `WIT_CACHE_DIR` on that path

Disk remains the default for ordinary opens. `wit dep` and dependency
opens always use public repositories in memory. Official registry requests
are anonymous. See [supported sources and bounds](../README.md#dep).

```bash
WIT_SNAPSHOT_BACKEND=memory wit mcp --transport stdio --mode direct
```

## How to run the no-FS demo

```bash
# 1) Dedicated demo binary (asserts zero cache writes)
bash scripts/nofS_demo.sh live

# 2) Fixture-only (no GitHub; same memory list/read logic)
bash scripts/nofS_demo.sh fixture

# 3) Real CLI flags against a public repo, still zero cache files
bash scripts/nofS_demo.sh cli-memory

# Equivalent manual commands:
cargo run -p wit --bin wit -- tree -r octocat/Hello-World --backend memory
cargo run -p wit --bin wit -- ls  -r octocat/Hello-World --backend memory
cargo run -p wit --bin wit -- cat -r octocat/Hello-World README --backend memory
cargo run -p wit --bin wit -- rg 'Hello' -r octocat/Hello-World --backend memory
cargo run -p wit --bin wit -- head -n 5 -r octocat/Hello-World README --backend memory
cargo run -p wit --bin wit -- tail -n 5 -r octocat/Hello-World README --backend memory
cargo run -p wit --bin wit -- sed -e 's/Hello/Hi/' --backend memory -r octocat/Hello-World README
cargo run -p wit --bin wit -- cache -r octocat/Hello-World --backend memory
cargo run -p wit --bin wit -- branches -r octocat/Hello-World --backend memory
# or: WIT_SNAPSHOT_BACKEND=memory wit tree -r octocat/Hello-World
```

A wasmtime **networked** WASI build of the full CLI is not shipped. The memory
backend + `wit-nofS-demo` are the honest no-FS surface; a future Worker/wasi-http
binding can call the same `MemoryBackend` without inventing a disk.

## Failure handling

The memory backend returns typed errors for:

- GitHub rate limits (`403`/`429` with rate-limit body)
- Private / inaccessible repos (`401`/`403`/`404`, or `private: true`)
- Oversized recursive trees (`truncated: true` or entry cap)
- Oversized blobs (default 1 MiB)
- Missing paths / directory-vs-file misuse
- Binary blobs (NUL bytes)
- Memory budget pressure on the in-process blob cache

Unit/integration coverage lives in `crates/wit-snapshot/tests/memory_backend.rs`
(wiremock + in-memory HTTP doubles; no live GitHub flakiness),
`operations::tests` memory MCP paths, and `crates/wit/tests/memory_cli_integration.rs`.
