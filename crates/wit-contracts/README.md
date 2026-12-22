# Executable command contracts

Wit calls these Rust functions in production. Cargo erases their specifications
and proofs. Verus checks the same function bodies, including arithmetic safety,
indexing, loop invariants and termination. Each public function accepts every
value of its input types. Invalid input must be handled in the function.

The [pre-commit hook and CI](../../docs/verification.md) run this check for
changes to the Rust workspace. To run it in isolation, use
`nix build --no-link -L .#checks.x86_64-linux.verus` with your system name,
or `bash scripts/check_verus.sh` from the repository root.

Outside the Nix shell, the bootstrap script needs Rustup,
Node.js, curl and unzip. It installs Rust 1.100.1 if missing and uses Verus
`0.2026.12.13.c2ee748` from `VERUS_BIN` or PATH. If neither is set, it downloads
and checksum-checks the pinned release into a temporary directory on Linux or
macOS. Ordinary builds need only Cargo and the dependencies in `Cargo.lock`.

## What each command promises

The table names the proved decisions used by each command. Aliases `s`, `c`,
`t` and `grep` use the same handlers. The Code Mode methods dispatch to the
same eight MCP operations. The worker catalog and TypeScript declarations are generated from the Rust operation registry. All paged operations use the shared cursor and
envelope rules in `mcp.rs`.

For explicit Git links, `paths::follow_link` admits a single-line relative
target of at most 4,096 bytes for each of the first 40 hops.
`paths::parent` prevents a parent step above the repository root.
`ast::hint_identifier` admits bounded ASCII identifiers for code search
and `ast::exhaustive` rules out claiming complete coverage from candidates.
`rg::excerpt` keeps a match that fits inside the source byte budget and
splits a larger match between its two ends. Tests cover the Git lookups,
parsing, UTF-8 boundaries and the rendered omission markers.

A named text search gets the larger file budget only for one explicit
file. Each raw chunk fits both the indexed size and the hard limit.
Only an LF consumes a requested line while streaming. Only whole blobs
that fit the cache may be admitted. Transport and encoding checks are
covered by tests.

| Command or tool | Verified functions | Expected behavior |
| --- | --- | --- |
| `wit -h` | `navigation::example` | Select only the first example for the requested canonical command, or none if absent. |
| `wit session` | `navigation::session_read`, `cache::admit_blob`, `refs::same_commit`, `paths::follow_link`, `paths::parent`, `cache::fits_chunk`, `cache::cache_whole`, `cache::text_limit`, `lines::chunk`, `ast::member` | Bind reads to the session repository and full commit. Reuse resident blobs within the memory budget. A member needs the exact declaring type and method. Missing owners never match. |
| `wit dep` | `navigation::locked_row`, `navigation::release_matches`, `navigation::dependency_pin`, `refs::full_sha`, `navigation::session_read` | Follow exactly one matching dependency row. Match the locked package, version and integrity for registry releases. Require an exact source revision, reject dirty sources, and bind any follow-up command to that repository and commit. |
| `wit search` | `search::query`, `search::plan`, `search::page` | Keep normalized name, language and raw qualifiers in order. Bound requests to 100 results per page and 1,000 total. Keep a prefix in API order, stop without progress and retain incomplete status. |
| `wit branches` | `refs::lookup`, `refs::compare`, `refs::same_commit` | The default tip compares equal to itself. Merged means no unique commits. Use the first unique commit for creation time when available. Reject missing or inconsistent counts. |
| `wit cache` | `refs::lookup`, `cache::admit_blob`, `refs::reuse`, `refs::full_sha`, `refs::same_commit`, `refs::choose` | A forced refresh bypasses reuse. An allowed stale hit still requires matching identity and a published commit equal to local HEAD. Verify fetched pins before publication. Bound memory admission and compute the exact eviction deficit. |
| `wit tree` | `paths::relative`, `paths::tree_depth`, `paths::follow_link`, `paths::parent` | Select complete path components. Given cumulative line counts, choose the deepest level that fits, clipping the root level if necessary. Zero disables the cap. |
| `wit ls` | `navigation::complete_tree`, `navigation::descend`, `paths::child`, `paths::follow_link`, `paths::parent` | Extract only the immediate child of a directory, excluding the directory itself and siblings with a shared name prefix. Never label an incomplete tree as complete. |
| `wit cat` | `navigation::frame`, `lines::offsets`, `lines::range`, `lines::excerpt`, `lines::advance`, `lines::batch`, `lines::charge`, `lines::cat_action`, `paths::follow_link`, `paths::parent`, `cache::fits_chunk`, `cache::cache_whole`, `lines::chunk` | Exact one-based inclusive intervals, clipped at EOF. Each file's intervals retain operand order and charge repeats. Reject invalid or over-budget batches. Squeeze adjacent blanks and give -b priority over -n. Traceback windows require a unique path and a valid line consistent with the supplied evidence. Follow only relative links with a bounded hop count. Each parent step shortens the path and cannot pass the repository root. |
| `wit rg` | `navigation::combine`, `navigation::evidence`, `paths::relative`, `rg::windows`, `lines::around`, `rg::complete`, `ast::function_window`, `paths::follow_link`, `paths::parent`, `rg::excerpt`, `cache::fits_chunk`, `cache::cache_whole`, `cache::text_limit` | For increasing match indices, emit the exact union of requested context around the first permitted hits, once per source line, including context after the last hit. In function mode, keep the match within its enclosing callable and the line cap. Skips and early stops prevent an exhaustive result. Keep test overrides separate from production assignments. Prefer a test with a check. Keep a fitting hit whole in a bounded excerpt. For an oversized hit, keep both ends and mark the gap. |
| `wit sed` | `sed::select`, `sed::read`, `sed::replace`, `paths::follow_link`, `paths::parent` | Inclusive, stateful ranges account for skipped input lines and emit one change per closed range. A regex end starts on a later line. Both n and N consume one input and resume after the instruction. Honor nth and global substitutions. |
| `wit head` | `lines::preview`, `lines::head`, `lines::offsets`, `paths::follow_link`, `paths::parent`, `cache::fits_chunk`, `cache::cache_whole`, `lines::chunk` | Select exactly the first N lines, preserving the original byte boundaries. Zero returns no lines. |
| `wit tail` | `lines::preview`, `lines::tail`, `lines::offsets`, `paths::follow_link`, `paths::parent`, `cache::fits_chunk`, `cache::cache_whole` | Select the final N lines or start at a one-based address. Addresses beyond EOF select nothing. |
| `wit ast symbols` | `navigation::combine`, `ast::span`, `ast::encloses`, `ast::keep`, `ast::uncovered`, `ast::fits`, `ast::prefix`, `ast::follow_export`, `rg::complete`, `paths::follow_link`, `paths::parent`, `ast::hint_identifier`, `ast::exhaustive`, `ast::member` | Convert spans, check strict containment, combine kind and name filters, suppress covered source lines and count framing bytes within the source cap. Only follow a unique, in-scope Python module within the hop budget and stop at cycles. Bound identifier hints and never claim exhaustive results for an index-guided scan. A member needs the exact declaring type and method. Missing owners never match. |
| `wit ast query` | `navigation::combine`, `ast::span`, `ast::prefix`, `ast::fits`, `rg::complete`, `paths::follow_link`, `paths::parent` | Convert half-open captures to inclusive lines without adding a line at column zero. Truncate UTF-8 snippets within the byte cap including the ellipsis. Report partial scans. |
| `wit skill load` | `skill::load` | Preserve embedded bytes and append LF only if absent. |
| `wit skill install` | `skill::install` | Use the same canonical bytes and fixed suffix `wit-skill/SKILL.md` below the chosen root. |
| `wit mcp` | `mcp::surface`, `mcp::registry`, `mcp::provides` | Select exactly one surface. Code Mode requires opt-in and both the parent registry and worker catalog must contain the eight correct operation and JavaScript method pairs. |
| `wit-mcp` | `mcp::surface`, `mcp::registry`, `mcp::provides` | Use the same direct or Code Mode selection as the subcommand. |
| `wits` | `search::snippet_mode`, `search::gap`, `search::show_line` | Breaks separate non-contiguous lines. Compact snippets require snippet output and contain matching lines only. |
| `wit_find_repositories` | `search::query`, `search::plan`, `search::page`, `lines::advance` | Keep the search prefix and bound page lookahead at GitHub's result cap. |
| `wit_refs` | `refs::lookup`, `refs::choose`, `refs::full_sha` | Retry a rejected authenticated Git read once without the configured header and use the retry only on success. Qualified names cannot change namespace. Prefer a branch to a tag for ambiguous unqualified names. Only 40 hexadecimal digits qualify as a full commit ID. |
| `wit_open` | `navigation::locked_row`, `navigation::release_matches`, `navigation::dependency_pin`, `refs::lookup`, `refs::snapshot_id`, `refs::same_commit`, `refs::reuse`, `refs::choose` | The session ID pairs the repository with its commit. A requested immutable pin and the returned commit must agree. Hexadecimal case is immaterial. A dependency also requires a unique row and clean source pin. |
| `wit_list` | `navigation::complete_tree`, `navigation::descend`, `paths::depth`, `mcp::allowed`, `mcp::resume`, `paths::follow_link`, `paths::parent` | Select descendants within the requested depth. Stop expansion at the depth or page boundary and reject truncated directories. Resume only a compatible operation, snapshot, version and argument set. |
| `wit_search_code` | `navigation::combine`, `paths::relative`, `lines::around`, `mcp::allowed`, `mcp::repeat_in_window`, `ast::function_window`, `rg::complete`, `paths::follow_link`, `paths::parent`, `rg::excerpt`, `cache::fits_chunk`, `cache::cache_whole`, `cache::text_limit` | Scope paths at component boundaries and clip symmetric context to the file, including zero context. Keep the repeats that can fall on this page after the first hit per query. Preserve the hit when clipping a function and report partial coverage. Keep a fitting hit whole in a bounded excerpt. For an oversized hit, keep both ends and mark the gap. |
| `wit_read` | `cache::readable`, `lines::read_page`, `mcp::continuation`, `mcp::budget`, `mcp::page`, `paths::follow_link`, `paths::parent`, `cache::fits_chunk`, `cache::cache_whole`, `lines::chunk` | Return the requested page without repeats or gaps. Enforce the measured envelope cap, require forward progress and never wrap an offset. Follow only relative links with a bounded hop count. Each parent step shortens the path and cannot pass the repository root. |
| `wit_ast` | `navigation::combine`, `ast::span`, `ast::prefix`, `ast::keep`, `ast::fits`, `ast::follow_export`, `rg::complete`, `paths::follow_link`, `paths::parent`, `ast::hint_identifier`, `ast::exhaustive`, `ast::member` | Apply the shared AST coordinates, snippet bounds, selection and file limits. Use the same export and scan limits as the CLI. Bound identifier hints and never claim exhaustive results for an index-guided scan. A member needs the exact declaring type and method. Missing owners never match. |
| `wit_context` | `navigation::frame`, `navigation::evidence`, `mcp::merge`, `mcp::score`, `lines::around`, `rg::complete`, `rg::excerpt` | Merge only adjacent or overlapping evidence from one source. Preserve the exact union and keep the position bonus between 0 and 20. Expose gaps in the candidate scan. Rank settings, uses and tests separately and require unique traceback locations. Keep a fitting hit whole in a bounded excerpt. For an oversized hit, keep both ends and mark the gap. |
| `code` | `mcp::allowed`, `mcp::charge` | Enforce the source byte bound and charge exactly one unit per permitted operation reservation without overflow. |

When a Go target is selected, a false conjunct or true disjunct decides a
build expression even when another tag is unknown. Report undecidable files
as gaps. The trusted adapters parse build tags, classify source and tests,
resolve traceback paths and drive the in-memory session.

## Proof boundary

A contract describes the decision at the named function's interface. For
example, `rg::windows` takes line indices from the regex engine, and proves the
selected line set for any valid sequence of indices. It cannot tell whether
a regex matched the right strings. Likewise, `refs::compare` consumes graph
counts, `ast::member` takes a declaring type from the syntax adapter,
`mcp::merge` consumes a source-identity comparison, and `mcp::page`
consumes the byte count supplied by the serializer.

The trusted boundary includes the Rust adapters, clap, Git and GitHub responses,
tree-sitter, regex evaluation, the remaining sed interpreter, file and network
I/O, rendering, serialization, locks, atomics and worker execution. Verus,
its standard library, the solver and the Rust toolchain are trusted. The
contracts do not establish end-to-end correctness of those components.
Run `cargo test --workspace` to exercise the adapters, including local Git
remotes, mock HTTP, both MCP surfaces and the command inventory. The separate
Lean proofs under `formal/` cover the modeled cache and deployment invariants.

## Changing a command

1. Write the intended rule and its edge cases in the table and the function's
   `ensures` clause. Keep the executable implementation inside `verus!`.
2. Route the command through that function. Add independent examples or an
   exhaustive small-domain test, plus a regression at the adapter boundary.
3. Add a well-typed incorrect body to `scripts/check_verus.mjs`. The verifier
   must reject that body on its postcondition. A compilation error fails the check.
4. Run the Verus check and workspace tests. The check requires a whole-crate
   run with `--no-cheating` and checks the executable proof list against this
   table. The CLI tests compare the rows to public commands and the MCP registry.
