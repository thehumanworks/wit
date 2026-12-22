---
name: wit
description: >
  Explore GitHub repositories without cloning using the `wit` CLI. Use when you
  need to discover repositories, browse file trees, read files, search code, or
  extract content from GitHub repos. Supports: finding repos with `wit search`,
  viewing repo structure with `wit tree`/`wit ls`, reading files with `wit cat`/
  `wit head`/`wit tail`/`wit sed`, and searching code with `wit rg`. Install
  with `npm install -g @nothumanwork/wit`.
---

# wit — GitHub Repository Explorer

`wit` caches GitHub repos as shallow bare clones under `$TMPDIR/.wit/cache` (override with `WIT_CACHE_DIR`) and exposes Unix-style commands to explore them without a full clone.

For public repositories without a clone, set `WIT_SNAPSHOT_BACKEND=memory` or pass `--backend memory`. On huge repos, start with `wit ls --backend memory owner/repo` or `wit_list` with depth 1. Narrow searches to the folder you need. Supply known paths together. Pin later calls with `--ref SHA` from stderr. Use `wit COMMAND -h` for one example and `--help` for all flags.

For repeated reads, pipe one quoted command per line into `wit session owner/repo [--ref REF] [--scope DIR]`. Omit the repository on each line. Paths stay repo-relative. The session shares files in RAM until EOF or an error. Read the commit from stderr.

- Compare a setting with its test using `wit rg --pair-tests TRAP_HTTP_EXCEPTIONS pallets/flask src tests`. Inspect candidates before inferring behavior.
- Pipe a Python stack to `wit cat --traceback --ref 8.1.7 pallets/click`. Check the release and any uncertainty before citing the line.
- Add `--go-target linux/amd64` to `rg` or `ast` for production Go files. Check unresolved build conditions with `--show-skipped`.

For an external import, try `wit dep crossterm openai/codex --from codex-rs/Cargo.lock -- rg -n enable_raw_mode src/terminal.rs`. With Cargo or npm, use `--from` and an importing file to resolve competing versions. Without a trailing read, stdout is `owner/repo@SHA`. Cite the lockfile location on stderr alongside the upstream source.

For an error string, use `wit rg -W 'message' owner/repo src` to include the enclosing function. Check for cuts and read missing lines with `wit cat --lines`. For a Python public name, use `wit ast symbols --export redirect pallets/flask src/flask/__init__.py`. Cite the binding and definition together. If Wit says unresolved, avoid guessing from same-name methods. Check stderr before reporting no matches. Use `--show-skipped` on `rg` or `ast` to see skipped paths.

If you only know the name, try `wit ast symbols --backend memory --name '^tcp_sendmsg_locked$' torvalds/linux`. On large repos an authenticated lookup may check only GitHub candidates. Matches come from the pinned commit. A miss is inconclusive. Narrow by path when you need exhaustive coverage.

When you know the files, start with `wit ast symbols --source --name '^(foo|bar)$' owner/repo src/a.py src/b.py`. A directory also works. Cite the `path:start-end` headers. If the 64 KiB limit is reached, narrow the filter or use `cat --lines`. For references, use `wit rg --heading -C 2 PATTERN owner/repo src` to avoid repeating the path on each line.

For a method, use `wit ast symbols --member Group.invoke --source pallets/click src/click/core.py` or pass `member: "Group.invoke"` to `wit_ast` or `codemode.wit.ast`. Check for overloads. A miss does not rule out an inherited method.

If a broad search skips a large file, retry `wit rg -m 1 PATTERN owner/repo exact/path` or read `wit cat -n --lines START-END owner/repo exact/path`. A single named file can be up to 16 MiB. In MCP use the exact file in `path_prefix` on `wit_search_code` or `path` on `wit_read`. Check coverage before claiming absence.

A search line containing `[…]` is an excerpt. For exact text use `wit rg --full-lines` or `wit cat --lines`. When a path follows a Git link, cite the destination path and line.

## Typical Workflow

1. Discover repos: `wit search`
2. Orient yourself with `wit tree` or `wit ls`. For paths only, use `wit rg --files -g '*.rs' owner/repo src`. On large repos, pass a directory or file to avoid a truncated root tree when signed in to GitHub.com.
3. Find code: `wit rg -n PATTERN owner/repo` (prints `path:line:text`; add paths to narrow it, like ripgrep: `wit rg -n PATTERN owner/repo src tests/x.rs`)
4. Read multiple locations with `wit cat --ranges owner/repo src/a.rs:4-12 tests/b.rs:20-26 src/a.rs:75`. Cite the printed headers. For a single match, use `wit cat -n --lines START-END owner/repo PATH` (cite the numbers it prints), or `wit sed -n 'START,ENDp'`, `wit head`, `wit tail`
5. Read a whole file with `wit cat` only when you are sure you need all of it. `cat` prints at most 500 lines and then the next `wit sed` command; pass `--full` for the rest.

Outside a session, most read commands take the repository as a positional `owner/repo`, with `-r/--repo`, or joined with the path as `owner/repo/PATH` (if both a positional and `-r` are given they must match).
A wrong path fails with the closest real paths (`File not found: src/x.rs. Did you mean: crate/src/x.rs?`), so retry with a suggested path instead of listing directories.
When the user asks for a non-default branch, run `wit branches owner/repo` first to list available branch names and metadata before choosing `--ref BRANCH`.

### Pin the commit you cite

Every disk read prints one provenance line on stderr:

```text
snapshot: backend=disk repo=ratatui/ratatui ref=refs/heads/main commit=0f3c…e91 cache=branch
```

- Cite `commit` with any path and line range you report.
- Branch reads are revalidated in the background, so two reads can come from different commits. For a multi-step investigation, copy `commit` from the first read and pass `--ref <commit>` to every later read; the line numbers from `rg` then match what `sed`/`cat` print.
- To read a dependency at the version a project uses, pass its tag: `wit cat --ref v0.29.0 ratatui/ratatui Cargo.toml`.
- `--ref` takes a branch, a tag, or a full 40-character commit SHA and defaults to the repository default branch. A tag or commit is fetched once into an immutable cache; a commit read needs no network after that, and a tag name is re-resolved on each read. `--branch` is an alias.

## MCP Server

When an MCP client is available, use `wit mcp --transport stdio` as the stdio server instead of shelling out. The standalone `wit-mcp` binary exposes the same surface. Both default to direct mode; use `wit mcp --transport stdio --mode code` or `wit-mcp --mode code` only to opt into experimental Code Mode.

Choose direct mode for a simple open, list, search, read, or other one-operation task. It is the default and current recommendation. Choose Code Mode only when bounded JavaScript composition can gather, filter, or compare several pieces of evidence before returning one focused result. Code Mode exposes one normal MCP `code` tool and is not required by MCP.

Use the snapshot-first workflow:

1. Call `wit_find_repositories` only when `owner/repo` is unknown.
2. Call `wit_refs` if branch or tag discovery matters.
3. Call `wit_open` (optionally with `dependency` and `from` for a Cargo or npm import), then reuse its immutable `snapshot_id` for every read in the task. Use `freshness: "require_fresh"` only when a branch must be refreshed before pinning.
4. Call `wit_list` for bounded structural orientation, `wit_search_code` for one or more known regex queries, and `wit_read` for explicit one-based inclusive line ranges. Send separate expressions for each part of a question. First hits precede repeats. Check `coverage.query_status` in input order and `coverage.complete` before concluding absence. Pass `show_skipped: true` for missing paths or `function_context: true` for an enclosing method.
5. Call `wit_context` when one deterministic operation should rank and merge bounded evidence across files. Use `pair_tests: true` with one identifier or send a Python `traceback` without queries. Check `ranking_reasons`. For Go, pass `go_target: "linux/amd64"` to `wit_search_code` or `wit_ast` and check `coverage.unknown_build`.
6. Try `wit_ast` with `name: "^identifier$"` without a path to locate a definition. Check `coverage.candidates_only` and `coverage.complete` before concluding absence. For Python exports pass an entry file in `path` and the exact name in `export` to `wit_ast`. Check `unresolved` on the last item. Call `wit_ast` when structure matters: `mode: "symbols"` (default) returns every definition under `path` with exact line ranges, nesting, and signatures (then `wit_read` exactly that range); `mode: "query"` with `language` runs a raw tree-sitter query. Languages: rust, python, javascript, typescript, tsx, go, java, c.
7. When `has_more` is true, pass `next_cursor` back with otherwise unchanged arguments. Cursors are bound to the tool, snapshot, and normalized query.

Evidence items carry repository, commit SHA, path, blob identity, and line provenance. Collection responses are structured and use a 64 KiB whole-response budget. Fetch `wit://skill/SKILL.md`, `wit://guide/workflow`, or `wit://guide/tools` for reusable guidance.

### Experimental Code Mode workflow

The `code` input is an async JavaScript function body. Start with `codemode.wit.help()` for all signatures and examples or `codemode.wit.help("read")` for one method. Use `await` and the generated `codemode.wit.findRepositories`, `codemode.wit.refs`, `codemode.wit.open`, `codemode.wit.list`, `codemode.wit.searchCode`, `codemode.wit.read`, `codemode.wit.ast` and `codemode.wit.context` methods. Pass a symbol’s `path`, `start_line` and `end_line` from `ast` to `read` for its source. TypeScript syntax and module imports are unavailable. Unknown method errors suggest the nearest method. Open once, reuse the parent-server-lifetime `snapshot_id`, and follow explicit `next_cursor` values with otherwise unchanged arguments. Return one focused JSON-serializable value, retaining `repo`, `commit_sha`, `snapshot_id`, `path`, `blob_sha`, and exact line ranges for evidence.

```js
const opened = await codemode.wit.open({ repo: "owner/repo" });
const found = await codemode.wit.searchCode({
  snapshot_id: opened.snapshot_id,
  queries: ["TargetSymbol"],
  path_prefix: "src",
  glob: "**/*.rs",
  exclude: ["**/tests/**"],
  max_results: 4,
  max_bytes: 16_384
});
const hit = found.items[0];
if (!hit) return { snapshot_id: opened.snapshot_id, items: [] };
return await codemode.wit.read({
  snapshot_id: opened.snapshot_id,
  path: hit.path,
  start_line: hit.start_line,
  end_line: hit.end_line,
  max_bytes: 16_384
});
```

If `owner/repo` is unknown, use `await codemode.wit.findRepositories({ pattern: "ratatuizilla", max_items: 5 })` before `open`. Code Mode `read` defaults to compact `format: "text"` with provenance once at the top level; use `format: "lines"` for numbered line pairs or `format: "structured"` for full per-line objects. Use `list({ ..., format: "paths" })` for paths only. Direct MCP retains structured defaults.

The fixed defaults bound source, wall time, host calls/concurrency, pages, snapshots, host-result bytes, cumulative bytes, and final JSON. Page budgets expose serialized and remaining bytes plus a near-limit warning; oversized final results fail with guidance to return fewer fields or use compact read/list formats. The sandbox has no filesystem, network, environment, process, subprocess, shell, or module-loader capability; credentials, snapshots, cache access, and privileged operations remain in the Rust parent. Host errors are catchable with stable `code`, `operation`, and redacted `message` fields. Cancellation, timeout, resource exhaustion, invalid final JSON, worker exit, and protocol errors fail explicitly. A failed worker is killed and reaped, and the next invocation starts fresh.

Generated source is not persisted or logged. Worker diagnostic content is drained but neither returned nor logged; only capped byte counts and a truncation flag are retained. Never put secrets in source or results. Snapshots do not survive a parent server restart, so call `open` again after reconnecting.

The checked-in external model evaluation is unrun, so Code Mode remains experimental and direct mode remains the fail-closed recommendation. Do not claim token, outer-call, or latency improvements unless a complete checked-in benchmark report passes every predeclared correctness, provenance, efficiency, latency, startup, and invalid-call gate.

## Hosted URL API (no install)

When the CLI is not installed, the same explorer answers plain `GET`s at
`https://wit.thehuman.sh/api` (guide: `https://wit.thehuman.sh/api/llms.txt`).
Verbs take `/{verb}/{owner}/{repo}` with the file path in `?path=`; add
`?format=json` for JSON. Every response carries `x-wit-commit` (the pinned
commit), and `?ref=` accepts a branch, tag, or SHA.

Recommended order, cheapest first:

1. `stats` — files, bytes, ~tokens, per-directory/language breakdown (no blob reads).
2. `rg?q=PATTERN&l=1` — which files match (add `path=`/`glob=` to narrow).
3. `outline?path=FILE` — symbols with line ranges.
4. `cat?path=FILE&lines=A-B&n=1` — exactly the lines you need.

`rg` is bounded (`max`, `max_files`) and reports truncation in a trailing
`# truncated:` line — narrow the query rather than assuming no matches. A
429 means the GitHub quota behind the host is exhausted; send your own
`Authorization: Bearer <token>` to use yours.

## Cache Behavior

Repo-reading commands (`tree`, `ls`, `cat`, `rg`, `sed`, `head`, and `tail`) use a branch-keyed stale-while-revalidate cache by default. When a selected-branch cache exists, `wit` serves it immediately, then checks the remote branch in the background and refreshes the cache if the commit SHA changed. Concurrent checks for the same repository and branch are coalesced, so a remote SHA lookup does not hold up other valid warm-cache reads. Without `--ref`, the selected branch is the repository's default branch.

Use `wit branches -r owner/repo` to list branch names under `refs/heads` before passing one to `--ref`. The table shows the default marker, tip SHA, tip commit author, tip commit time, ahead and behind counts, graph-merged status against the repository default branch, created time, and created source. `merged` means the branch tip is reachable from the default branch, not PR or squash-merge state. Created time is inferred from the first unique commit when one exists; otherwise the created source is `tip commit fallback` and the value is the branch tip commit time.

Use `--ref REF` on `cache`, `tree`, `ls`, `cat`, `rg`, `sed`, `head`, `tail`, or `ast` to read a branch, tag, or full commit SHA instead of the repository default branch (`--branch` is an alias):

```bash
wit cache -r ratatui/ratatui --ref main
wit cat --ref main -r ratatui/ratatui README.md
wit rg --ref v0.29.0 'impl Widget' -r ratatui/ratatui
wit sed -n --ref 0123456789abcdef0123456789abcdef01234567 -r ratatui/ratatui '40,80p' src/lib.rs
```

Use `--refresh-cache` on a repo-reading command when the read must wait for a fresh cache for the selected branch:

```bash
wit tree --refresh-cache -r ratatui/ratatui src
wit rg --ref main --refresh-cache 'impl Widget' -r ratatui/ratatui
```

`wit cache -r owner/repo` is also a force-refresh command for the default branch; add `--ref BRANCH` to refresh that named branch. Internally, cache entries are stored per repository and branch, with metadata recording the branch name and current SHA. No public `--max-age` or TTL option exists.

## Commands

### search (alias: s)

Find GitHub repositories via the GitHub REST API. Results ordered by stars. Set `GITHUB_TOKEN` for higher rate limits.

```bash
wit search -p 'ratatui' -l 'Rust' --limit 20
wit search -q 'stars:>1000 topic:tui archived:false'
wit search -p 'auth' -q 'user:ory language:Go pushed:>2025-01-01'
```

| Flag | Description |
|------|-------------|
| `-p/--pattern` | Repository name filter (literal, not regex) |
| `-l/--lang` | GitHub `language:` qualifier |
| `-q/--query` | Raw GitHub search qualifiers passed through unchanged |
| `-n/--limit` | Max repositories to return (default 10, max 1000) |

### branches

List branch names and default-branch comparison metadata before choosing `--ref`:

```bash
wit branches -r ratatui/ratatui
```

Columns include branch name, default marker, tip SHA, tip author/time, ahead, behind, merged, created, and created source. Ahead, behind, and merged compare each branch to the repository default branch. Created uses the first unique commit when available; default or no-unique branches use a tip commit fallback.

### cache (alias: c)

Force-refresh a disk cache. In memory mode this only reports a pin for use with `--ref SHA`. For file reuse within one process, use `wit session`.

```bash
wit cache -r ratatui/ratatui
```

### tree (alias: t)

Show recursive file tree. Use `-l` for line counts and token estimates to decide what to read. A tree longer than 300 lines prints only its top levels, with the file count of each deeper directory, and a note with the next command; `--full` prints every file, and `WIT_TREE_MAX_LINES` sets the limit (0 turns it off).

```bash
wit tree -r ratatui/ratatui
wit tree -r ratatui/ratatui src/widgets
wit tree -l -r ratatui/ratatui src
```

### ls

List one directory level (non-recursive). Use `-l` for sizes.

```bash
wit ls -r ratatui/ratatui
wit ls -r ratatui/ratatui src/widgets
wit ls -l -r ratatui/ratatui src
```

### cat

For several locations, use `wit cat --ranges owner/repo path:N-M path:N ...` to read them at one commit. Output has a `path:start-end` header for each excerpt in request order. The 500-line limit covers the whole batch. If a range fails or the batch exceeds the limit, narrow the request before retrying.

Print file contents. Use it when you need the whole file; to answer a question about part of a file, `rg -n` then `sed -n` is cheaper. `-n --lines START-END` prints one range with the file's own line numbers. Files longer than 500 lines print their first 500 lines and a note with the next command (`--full` prints everything; `WIT_CAT_MAX_LINES` sets the limit, 0 turns it off).

```bash
wit cat ratatui/ratatui/Cargo.toml              # repo and path in one argument
wit cat --full -r ratatui/ratatui src/lib.rs    # whole file, past the 500-line limit
wit cat -r ratatui/ratatui Cargo.toml
wit cat -n -r ratatui/ratatui src/lib.rs        # numbered lines
wit cat -b -r ratatui/ratatui README.md         # number non-blank only
```

| Flag | Description |
|------|-------------|
| `-r/--repo` | Repository in `owner/repo` format (or pass `owner/repo` positionally) |
| `-n/--number` | Number all output lines |
| `-b/--number-nonblank` | Number non-blank lines only (overrides `-n`) |
| `-s/--squeeze-blank` | Suppress repeated empty lines |
| `-E/--show-ends` | Show `$` at end of each line |
| `-T/--show-tabs` | Show TAB as `^I` |
| `-A/--show-all` | Equivalent to `-ET` |
| `--full` | Print the whole file even past the 500-line limit |

### rg

Ripgrep-style regex search. Use `-l` to list files containing a pattern (cheaper than full match output).

```bash
wit rg 'impl Widget' -r ratatui/ratatui
wit rg -l 'struct.*Frame' -r ratatui/ratatui        # files only
wit rg -g '*.rs' -i 'todo' -r ratatui/ratatui       # case-insensitive in .rs files
wit rg -C 3 'fn render' -r ratatui/ratatui           # 3 lines of context
wit rg -l --long 'Widget' -r ratatui/ratatui         # files with line counts
```

| Flag | Description |
|------|-------------|
| `-r/--repo` | Repository in `owner/repo` format (or pass `owner/repo` positionally) |
| `-i/--ignore-case` | Case insensitive |
| `-S/--smart-case` | Case-insensitive when pattern is all lowercase |
| `-w/--word-regexp` | Match whole words only |
| `-v/--invert-match` | Show non-matching lines |
| `-m/--max-count` | Max matches to show; omit for unlimited, use `0` for no matches |
| `-C/-B/-A` | Context lines around matches |
| `-g/--glob` | Filter files by glob (e.g. `*.rs`) |
| `-t/--type` | Filter by file type like ripgrep (`rust`, `go`, `py`, `ts`, ...) |
| `-l/--files-with-matches` | Show only file names |
| `-c/--count` | Show match count per file |
| `--long` | Show file sizes alongside names (with `-l`) |

### sed

POSIX-style sed on a single repo file. Regex uses Rust syntax (not POSIX BRE).

```bash
wit sed -n -r modal-labs/modal-client '320,460p' modal/image.py   # line range
wit sed -n -r ratatui/ratatui '/TODO/p' src/lib.rs                # matching lines
wit sed -r ratatui/ratatui 's/Widget/Component/g' src/lib.rs      # substitution
wit sed -n -r ratatui/ratatui '/^pub fn/p' src/lib.rs             # function sigs
```

| Flag | Description |
|------|-------------|
| `-r/--repo` | Repository in `owner/repo` format (or pass `owner/repo` positionally) |
| `-n/--quiet` | Suppress automatic printing of pattern space |
| `-e/--expression` | Add script expression (repeatable) |
| `-f/--file` | Add script from file (repeatable) |

### ast

Structural search with tree-sitter (Rust, Python, JavaScript, TypeScript/TSX, Go, Java, C). Prefer it over `rg` when you need definition boundaries or a question regex cannot express.

```bash
wit ast symbols ratatui/ratatui src/widgets/block.rs             # every definition with exact line ranges
wit ast symbols ratatui/ratatui src/widgets --kind fn --name '^render'
wit ast symbols -r ratatui/ratatui --glob '*.rs' --json           # machine-readable, includes parent/depth/signature
wit ast query '(call_expression function: (identifier) @callee (#eq? @callee "render"))' ratatui/ratatui src --lang rust
wit ast query '(function_definition name: (identifier) @name)' owner/repo app.py   # single file infers the language
```

| Flag | Description |
|------|-------------|
| `-k/--kind` | Keep only these kind labels (`fn`, `struct`, `class`, `method`, …); repeatable |
| `--name` | Keep only names matching a regex |
| `--member` | Select the exact declaring type and method, e.g. `Group.invoke` or `IterMut::next` |
| `-g/--glob` | Filter files by glob |
| `--lang` | Restrict to one language (required for `query` unless PATH is one file) |
| `--max-files` | Parse at most N files (default 500) |
| `--json` | Structured output |

Symbol output is `START-END  kind name`, indented by nesting; use the range with `sed -n 'START,ENDp'` or MCP `wit_read`.

### head

Print first N lines (default 10). Use to preview before deciding whether to read fully.

```bash
wit head -r ratatui/ratatui src/lib.rs
wit head -n 50 -r ratatui/ratatui Cargo.toml
wit head -N -r ratatui/ratatui README.md           # with line numbers
```

### tail

Print last N lines or from line N onward.

```bash
wit tail -r ratatui/ratatui src/lib.rs
wit tail -n 20 -r ratatui/ratatui Cargo.toml
wit tail -p 100 -r ratatui/ratatui src/lib.rs      # from line 100 to EOF
```

## Global Options

`--ignore <PATH|GLOB>` excludes files/dirs from file operations (repeatable; not applied to `search`).

```bash
wit tree -r ratatui/ratatui --ignore '.github' --ignore 'assets/**'
wit rg 'TODO' -r ratatui/ratatui --ignore '*.lock'
```

## GitHub host selection

Use `wit --hostname HOST ...` or `wit-mcp --hostname HOST` for GitHub Enterprise.
Precedence: flag, `GH_HOST`, `GITHUB_HOST`, then `github.com`. GitHub.com and
`*.ghe.com` use `GH_TOKEN` then `GITHUB_TOKEN`; Enterprise Server uses
`GH_ENTERPRISE_TOKEN` then `GITHUB_ENTERPRISE_TOKEN`. An existing local
`gh auth login --hostname HOST` is the fallback. Credentials stay in the local
Rust parent; never place them in generated code. Login/logout is managed locally
by gh. Hosted Workers do not store these credentials.
