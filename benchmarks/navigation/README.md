# Is Wit worth using for agent navigation?

**Yes for finding and reading related code across files.** Start with the CLI.
A single named-definition lookup gives an agent source it can cite. A scoped
directory read can succeed when the repository tree itself is too large for
GitHub to return. For one known file and a simple filter, `gh api` with a
local pipeline is competitive. A warm clone is still useful for repeated
wide scans, building and running tests.

The evaluation covered public GitHub.com repositories, authenticated access
and the native CLI in memory mode. It did not measure MCP, the hosted service,
private repositories, or unauthenticated latency.

## What a model actually did

Six independent GPT‑6.2 Sol agents tried two tasks, one fresh agent per tool
and task. Three of the same agents then tried Linux using their assigned
tool. They received a pinned commit, a question, a tool restriction and no
solution commands. They could use local shell filters. Wit agents set
`WIT_SNAPSHOT_BACKEND=memory`. No checkout or local repository source was
allowed. The baseline binary came from `02a97420`. Agent trials used debug
builds during development. The separate replay below uses release binaries.

| Task | Tool | Repository commands | Evidence tokens | Help tokens | Outcome |
|---|---|---:|---:|---:|---|
| Requests | gh | 3 | 618 | 0 | Correct |
| | Original Wit | 1 | 1,188 | 1,436 | Correct, 26 extra lines |
| | Patched Wit | 1 | 493 | 503 | Correct, exact ranges |
| Click | gh | 2 | 665 | 0 | Correct within 750 tokens |
| | Original Wit | 3 | 1,052 | 685 | Correct after a retry, over budget |
| | Patched Wit | 1 | 632 | 920 | Correct within 750 tokens |
| Linux | gh | 2 | 334 | 0 | Correct |
| | Original Wit | 1 | 46 | 0 | Failed on truncated tree |
| | Patched Wit | 2 | 419 | 528 | Correct |

These are the agents' reported shell output counts, including any diagnostics,
timing or version text returned alongside evidence. They exclude prompts,
generated commands and model reasoning. Separate help counts matter. The
agents already knew gh, while the Requests agents using Wit were told to
read help. **With help included, gh returned fewer tokens in each successful
comparison.** A short worked example in an agent's tools guide is worth more
than asking it to load the entire manual each time.

- **Requests** began at [src/requests](https://github.com/psf/requests/tree/76dfda3dbbe33933fa68700320ad889a3b97aa6a/src/requests).
  The agents had to retrieve two complete definitions, cite ranges and explain
  redirects and missing credentials. All found `sessions.py:154-184` and
  `utils.py:1070-1084`. The original agent used `rg -A 35` (7.82 s). The
  patched agent used `ast symbols --source` (1.09 s). The gh agent listed
  the directory and correctly guessed two files, reading them in parallel.
- **Click** supplied two files and required complete evidence in at most 750
  output tokens, excluding help. The original agent's awk filter stopped at
  `return decorator` in a docstring. It read the file again. The patched
  agent took 0.77 s and retrieved [make_pass_decorator](https://github.com/pallets/click/blob/656c391b60c93f2cb052967f7e9c66a8d678900d/src/click/decorators.py#L47-L93)
  and [find_object and ensure_object](https://github.com/pallets/click/blob/656c391b60c93f2cb052967f7e9c66a8d678900d/src/click/core.py#L755-L774).
  All three correctly explained nearest-parent lookup, assignment on the
  current context, and the failure path.
- **Linux** asked for the kernel crate description and every Rust path under
  [rust/kernel/sync](https://github.com/torvalds/linux/tree/01501348095533e86c662735e2b45e32950f77a6/rust/kernel/sync)
  in two remote commands. Original Wit requested the entire repository tree
  even for a subtree and failed in 5.28 s. Patched Wit used `cat -n --lines 1-20`
  and `rg --files -g '*.rs'` in 0.96 s combined. The gh agent wrote a GraphQL
  query and a recursive tree request in 1.27 s combined. Both returned all
  21 paths. [large.sh](large.sh) verifies the paths and header independently.

The sample is too small to infer a general accuracy rate. The improvement in these
trials was **three of three tasks meeting the evidence requirements, up from
one of three with the original tool**. The gh agents also met all three.
The tasks favor definition lookup and include a known stress case for trees.

## A separate Go task with short usage notes

Three fresh GPT‑6.2 Sol agents tried [Cobra](https://github.com/spf13/cobra/blob/27be41434d8149d6d08273b751ec070ad9bf6479/command.go#L757-L817)
on release binaries. The two Wit agents got version-appropriate examples.
The gh agent needed no primer. No one called help. All retrieved both
complete methods (`Find` 757–779 and `findNext` 798–817), distinguished
an exact alias from an ambiguous prefix and explained the root-only
legacy validation rule. Their follow-up reads differed.

| Tool | Remote commands | Output tokens | Sum of reported command times |
|---|---:|---:|---:|
| gh | 2 | 444 | 0.51 s |
| Original Wit | 3 | 908 | 4.33 s |
| Patched Wit | 2 | 639 | 1.48 s |

This comparison excludes the usage notes and a 21-token local binary check
by the original agent. The patched agent retrieved four helpers while the
gh agent looked up only `legacyArgs`. Compact syntax did not prevent that
extra read. This is a good example of when a short awk pipeline on a known
file can win. It is separate from the controlled timing table.

The patched agent received this 72-token usage note (o200k_base).

```text
Set WIT_SNAPSHOT_BACKEND=memory. Use wit ast symbols --source --name '^(foo|bar)$' owner/repo src for definitions, wit rg --files -g '*.rs' owner/repo for paths, wit rg --heading -C 2 PATTERN owner/repo src for references. Reuse --ref SHA from stderr.
```

## Controlled replays

Each cell gives **command plus output tokens / median milliseconds**.
The total weights each task once and adds its median. [Raw measurements](results.json)
include all seven runs for each tool and task.

| Task | gh | Original Wit | Patched Wit |
|---|---:|---:|---:|
| Requests | 693 / 867 | 1,317 / 7,371 | 503 / 1,060 |
| Click | 723 / 603 | 1,917 / 1,701 | 658 / 449 |
| Chi | 422 / 358 | 585 / 1,333 | 445 / 392 |
| ripgrep | 283 / 1,226 | 211 / 2,624 | 211 / 788 |
| **Sum** | **2,121 / 3,054** | **4,030 / 13,029** | **1,817 / 2,689** |

| Token cost per four tasks | gh | Original Wit | Patched Wit |
|---|---:|---:|---:|
| Commands | 619 | 227 | 215 |
| stdout and stderr | 1,502 | 3,803 | 1,602 |

On these tasks the patch cut combined tokens by **55%** and summed median
time by **79%** versus the original. Against gh, the corresponding reductions
were **14%** and **12%**. The largest speed advantage over gh came from
searching across an unfamiliar directory in ripgrep. The Requests and Chi
pipelines were faster with gh. On Chi the pipeline was also cheaper.

The crossover depends on how the agent uses the tool. In this mix Wit
saved 404 command tokens over gh while returning 100 more output tokens.
A 528-token first help call costs more than that net saving of 304 tokens.
An agent that already knows gh benefits sooner if it has a short Wit usage
example available. An agent with reusable gh scripts may see little benefit.
A workflow that pays only for stdout and stderr would favor gh here.

Counts use `js-tiktoken` with `o200k_base` on the actual command strings
and stdout and stderr separately. This is a reproducible proxy for context
cost. It excludes help, setup, tool envelopes, prompts, model reasoning and
answer generation. The run used GH CLI 2.46.0, Node 24, Rust 1.100.1 and
release builds on Linux x86-64. A subsequent fix holds the disk branch
lock while reading. The replay uses only the memory backend.

[run.cjs](run.cjs) times fresh processes against pinned public sources. It
rotates tool order, checks the commit and verifies an empty Wit cache after
each run. The Python cases compare every required line to independent raw
file reads. The Go case checks each match and context line. The Rust case
asserts all five paths, line numbers and signatures. A failed or incomplete
run aborts the benchmark. The GitHub proxy and upstream caches may be warm.
Network timings are observations from one Linux host, not service guarantees.

| Workload | gh pipeline | Original Wit | Patched Wit |
|---|---|---|---|
| Requests | Directory listing, then the two correct files in parallel with Python AST extraction | `rg -A 35` across the directory | `ast symbols --source` across the directory |
| Click | Same parallel AST pipeline on supplied paths | `rg -A 46` on both paths | `ast symbols --source` on both paths |
| Chi | Raw `mux.go` piped to `rg -n -C 3` | `rg -C 3` | Same with `--heading` |
| ripgrep | List Rust files in a directory, then four parallel workers with GNU grep | `rg -t rust` | Same command, batched transport |

The replay measures a practiced workflow. It uses different commands from
the unscripted agent trials. In particular, the original Click query gets a
known sufficient context window and gh gets the exact Requests filenames
after listing. Wit scans that directory for all matching definitions.
The gh Python pipeline emits the same compact source format as Wit.
For Chi and ripgrep, gh does not echo the pinned commit. Wit reports
provenance on stderr and pays for it in the output counts.

## Follow-up: reading several locations at once

Once an agent has search hits, `wit cat --ranges` can read the relevant
sections of a file, its configuration and a test in one invocation. This
is a separate comparison against the **already improved** CLI above.

```bash
wit cat --backend memory --ranges pallets/flask \
  --ref 49943b5a94413a530761350f04e896f76e8d620e \
  src/flask/app.py:228-229 src/flask/sansio/app.py:911-927 \
  src/flask/app.py:901-907 tests/test_basic.py:1089-1097
```

The four excerpts contain 35 source lines from three files. The benchmark
compares four `cat --lines` invocations with one `cat --ranges` invocation.
It checks every line against raw GitHub contents, verifies order and commit
identity, and checks that the cache stays empty. It counts command strings
and both output streams with o200k_base. It excludes help, shell setup,
scheduling code and the independent grading reads.

| Workflow | Command tokens | Output tokens | Combined | Median time |
|---|---:|---:|---:|---:|
| Four serial reads | 168 | 386 | 554 | 1,723 ms |
| Four parallel reads | 168 | 386 | 554 | 477 ms |
| One batch | 72 | 313 | 385 | 422 ms |

The batch saved **31% of combined tokens**. It took 76% less time than the
serial reads and 12% less than the parallel reads. These are seven
order-rotated rounds on one authenticated Linux host with release binaries.
The 55 ms difference from parallel reads is small relative to network
variation. The batch also resolves a moving branch once, emits one commit
and labels every excerpt. Supplying all the separate calls with the same
full SHA here gave them the same consistency guarantee.

### Agent check

Three GPT‑6.2 Sol agents received the same locations and question about
Flask's HTTP exception handling. All three correctly described the defaults,
debug-mode behavior and the expected test exception. Both Wit agents were
asked to consult `cat --help`. The earlier Wit agent chained four commands,
used line numbers and redirected stderr. The updated agent used one
`--ranges` call with path and line headers. The gh agent chose a serial
loop with awk. These are observed choices from one trial per tool.

| Tool | Evidence tokens | Help tokens | Evidence time |
|---|---:|---:|---:|
| Earlier Wit | 334 | 644 | 2.00 s |
| Wit with ranges | 318 | 536 | 0.60 s |
| gh | 486 | 0 | 3.16 s |

The single trial does not establish an advantage over every gh workflow.
In particular, gh paid no discovery cost. In separate verification, ten
excerpts from nine Linux files matched GitHub exactly across the eight-file
batch boundary. A test double checks that a later batch uses the first
resolved commit even if the branch moves. The Flask output also matched
with GitHub credentials removed, using REST.

[Raw timing data](ranges.json) and [replay script](ranges.cjs). To rerun
with the setup below, set `WIT_AFTER` to the new binary. Use the same binary
for the individual reads or set `WIT_BEFORE` to the preceding version.

```bash
NODE_PATH="$work/node_modules" WIT_BEFORE="$WIT_AFTER" node benchmarks/navigation/ranges.cjs
```

## Reproduce

Use a Git checkout containing the baseline, Rust with Cargo, a signed-in
GitHub CLI, Node 22+, Python 3, Bash, ripgrep, GNU grep, jq and xargs.
This runs live GitHub reads and consumes API quota. Only the benchmark
builds need a local source tree. None of the target repositories are cloned.

```bash
set -e
work=$(mktemp -d)
mkdir "$work/base"
git archive 02a97420 | tar -x -C "$work/base"
export CARGO_TARGET_DIR="$work/build"
cargo build --release --locked --manifest-path "$work/base/Cargo.toml" -p wit --bin wit
cp "$work/build/release/wit" "$work/before"
cargo build --release --locked -p wit --bin wit
export WIT_BEFORE="$work/before" WIT_AFTER="$work/build/release/wit"
npm install --prefix "$work" --ignore-scripts --no-audit --no-fund js-tiktoken@1.0.21
NODE_PATH="$work/node_modules" node benchmarks/navigation/run.cjs 7
bash benchmarks/navigation/large.sh
```

## Pinned investigations on 20 December 2026

[The replay](investigations.cjs) checks real public files against the CLI
at [54c6ce2](https://github.com/thehumanworks/wit/commit/54c6ce2ad27bbd6199c5f55855b20bff812afeeb).
It uses memory mode and checks that the cache directory stays empty.
These are scripted lookups with known answers. They measure retrieval
and do not estimate a model's success rate or latency.

| Task | Previous tokens | New tokens | Check |
| --- | ---: | ---: | --- |
| Root `-h` output | 532 | 59 | One example and the command for full help |
| Root `--help` output | 532 | 297 | All command names retained |
| `-h` then a Flask search | 636 | 163 | Correct file, line 229 and disabled setting, zero retries |
| `--help` then the same search | 636 | 401 | Same answer, zero retries |
| Flask rule and override | 422 | 207 | Default, guard, override, 404 and expected exception |
| Four reads of one Flask file | 406 | 266 | Identical stdout in a session |
| Linux file opener | 160 | 142 | Unix implementation at line 246, with unresolved files flagged |
| Windows file opener | 160 | 141 | Windows implementation at line 154, with unresolved files flagged |

Counts use `o200k_base`. Task totals include command text, stdout and
stderr. The session includes the input lines, without shell redirection
syntax. The replay excludes setup and tool envelopes. For the rule, even
the baseline has the advantage of knowing that `rg --heading -A 7` reaches
[the last test line](https://github.com/pallets/flask/blob/49943b5a94413a530761350f04e896f76e8d620e/tests/test_basic.py#L1089-L1097).
The Go baseline returns all three implementations, including Plan 9.
Only one remains for each specified target. The Click replay uses the
[reported stack](https://github.com/pallets/click/issues/2742) and verifies
lines 869 and 83 at tag `8.1.7`. On the mismatching pinned revision the
same input returns an error and no citation.

The [session HTTP test](../../crates/wit/src/session.rs) counts requests
for search, read, range read and symbol lookup over a 28-byte fixture.
Four cold indexes made 16 requests and fetched 112 source bytes. The
shared index made four requests and fetched 28 source bytes. This counts
decoded file contents. Metadata, headers and compression affect wire size.
Real results depend on cache eviction and authenticated batching.

Use the prerequisites above and a signed-in GitHub CLI. Build both
executables with the same profile, then run the replay.

```bash
set -e
work=$(mktemp -d)
mkdir "$work/base"
git archive 54c6ce2 | tar -x -C "$work/base"
export CARGO_TARGET_DIR="$work/build"
cargo build --locked --manifest-path "$work/base/Cargo.toml" -p wit --bin wit
cp "$work/build/debug/wit" "$work/before"
cargo build --locked -p wit --bin wit
npm install --prefix "$work" --ignore-scripts --no-audit --no-fund js-tiktoken@1.0.21
WIT_BEFORE="$work/before" WIT_AFTER="$work/build/debug/wit" \
  NODE_PATH="$work/node_modules" node benchmarks/navigation/investigations.cjs
cargo test --locked -p wit --bin wit scoped_commands_read_one_tree
```

## Locked source and large repositories on 20 December 2026

The [live replay](pins.cjs) asks for the definition of `enable_raw_mode`
in the [Crossterm fork pinned by Codex](https://github.com/openai/codex/blob/ad29dc197acc3e38c27f01969b6826214825e188/codex-rs/Cargo.lock#L6704).
It checks the source at [lines 122–124](https://github.com/openai-oss-forks/crossterm/blob/dba8a0c326f197ff20ad2653cbecd736eb8374d0/src/terminal.rs#L122-L124).
Each approach starts with the consumer commit, lockfile path, package,
symbol and source path. Both baselines get an exact pattern and enough
context to finish without retries.

| Approach | Commands | Output tokens | Tokens including commands |
| --- | ---: | ---: | ---: |
| Wit v0.1.81, `rg` then `ast` | 2 | 225 | 328 |
| `gh api` piped to `rg` twice | 2 | 116 | 261 |
| `wit dep` with `ast` | 1 | 111 | 170 |

These are `o200k_base` counts for shell commands, stdout and stderr.
The replay also checks that three locked versions of `rand` cause an
ambiguity error, that selecting Codex's terminal package yields 0.9.3,
and that the npm pin for Axios leads to `follow-redirects` at line 522.

A second check compares all root names and directory markers with GitHub's
nonrecursive trees at the same six commits. Wit v0.1.81 listed Kubernetes,
VS Code and React correctly. Its recursive tree was truncated on Linux,
LLVM and Rust. The new memory backend matched all six, including every
one of the 42, 41 and 38 entries on the three previously failing roots.
The replay checks that the disk cache stays empty.

Run with Node, `js-tiktoken` and a signed-in GitHub CLI as above, plus
`rg`. Supply the previous and current Wit executable paths.

```bash
WIT_BEFORE=/path/to/v0.1.81 WIT_AFTER=/path/to/wit \
  NODE_PATH="$work/node_modules" node benchmarks/navigation/pins.cjs
```

## Finding and citing evidence on 21 December 2026

Three independent GPT-6.3 Astra agents at medium reasoning effort used
one CLI each. All six answers had to include a path and line or range at
the specified commit. Each agent had up to three calls per question, a
1,200-token terminal view per call and permission to filter stdout locally.
The Wit agents used the public memory backend. No agent cloned a repository.

| Tool | Correct on first call | Correct within budget | CLI calls |
| --- | ---: | ---: | ---: |
| GitHub CLI | 3/6 | 6/6 | 12 |
| Wit v0.1.82 | 4/6 | 6/6 | 9 |
| Updated Wit | 6/6 | 6/6 | 6 |

The questions asked for two function ranges, the Kubernetes unit test
invocation, Git's release note title, Bootstrap's backdrop layer and the
Select2 module name and dependencies. The two links accounted for all
three saved Wit calls. Both Wit agents guessed the two function paths.
These are observations from one run per tool. The tasks were chosen to
exercise known failure cases, so the first-call rates do not predict
performance on arbitrary repositories.

The [fixed replay](evidence.cjs) tests the missing-path case explicitly.
With only a name and commit, v0.1.82 hit GitHub's recursive tree limit on
both repositories. Updated Wit returned [Linux's `tcp_sendmsg_locked`](https://github.com/torvalds/linux/blob/64d0b2eb8742862beb59c400a33fafcf924f1165/net/ipv4/tcp.c#L1122-L1467)
and [Rust's `parse_fn_params`](https://github.com/rust-lang/rust/blob/47a8f579a69d8698076118bb70e11452ce91d6b3/compiler/rustc_parse/src/parser/function.rs#L687-L730)
in one call each. Both ranges matched a separate file-scoped lookup.
The two results took 175 output tokens combined, including warnings that
coverage was partial. `gh search code` followed by a scoped v0.1.82 lookup
took 228 tokens and was faster in this run. The search index can change.

For [Kubernetes](https://github.com/kubernetes/kubernetes/blob/5a0d3e2fd9a437f38c0243f8f8c0dc8c726d3086/build/root/Makefile#L192),
[Git](https://github.com/git/git/blob/be38539fbd77a80afb21fa2096ac8d85c762a077/Documentation/RelNotes/2.98.0.adoc#L1)
and [Node.js](https://github.com/nodejs/node/blob/eedb6cb1f821b44853d102f4a759d494b4fa1afc/deps/v8/third_party/ittapi/CMakeLists.txt#L7),
the old CLI returned an empty result for the requested link and direct
MCP reported complete coverage with no hits. Updated Wit found all three
lines and cited their destinations. A raw `gh api` read piped to `rg`
returned the line faster but omitted the destination path.

For each minified file the replay asks for one matching line. Bytes count
stdout. Tokens count stdout and stderr with `o200k_base` before any terminal
clipping. The `gh` pipeline uses `rg -o` with up to 100 surrounding characters
on each side of each match. It omits the path and commit from the output.

| File | v0.1.82 bytes | New bytes | v0.1.82 tokens | New tokens | `gh` pipeline tokens |
| --- | ---: | ---: | ---: | ---: | ---: |
| [Bootstrap CSS](https://github.com/twbs/bootstrap/blob/6e1f75f420f68e1d52733b8e407fc7c3766c9dba/dist/css/bootstrap.min.css#L5) | 232,596 | 280 | 67,718 | 142 | 75 |
| [Select2 JS](https://github.com/select2/select2/blob/45f2b83ceed5231afa7b3d5b12b58ad335edd82e/dist/js/select2.min.js#L2) | 70,835 | 276 | 21,762 | 120 | 365 |

`--full-lines` reproduced both previous outputs byte for byte. Separate
`wit_search_code` calls with zero context lines and one result failed the
default 65,536-byte budget on v0.1.82. The new structured pages were 845
and 849 bytes respectively in direct MCP and Code Mode. The excerpt still
showed Bootstrap's `1050` value and Select2's module name.

To rerun the CLI comparisons, use Node, `js-tiktoken`, `rg` and GitHub CLI
with access to GitHub code search. All Wit calls use memory mode.

```bash
WIT_BEFORE=/path/to/v0.1.82 WIT_AFTER=/path/to/wit \
  NODE_PATH="$work/node_modules" node benchmarks/navigation/evidence.cjs
```

## Reading large files at a known path on 21 December 2026

The [live replay](large-files.cjs) checks two independent operations
per file. Read a specified line. Find that line with a text search.
Each request supplies the file and commit. One call has to return the
correct line. MCP must also return the pinned path, commit and Git blob
ID. The script checks an empty Wit cache directory throughout.

| Native memory mode | v0.1.83 | Updated |
| --- | ---: | ---: |
| CLI | 0/8 | 8/8 |
| Direct MCP | 3/8 | 8/8 |
| Code Mode | 3/8 | 8/8 |

| Public source | Bytes | Expected evidence |
| --- | ---: | --- |
| [Node.js SQLite](https://github.com/nodejs/node/blob/191b8584e245a1badb02842c258e7c86a099cfe0/deps/sqlite/sqlite3.c#L470) | 9,796,105 | SQLite version 3.55.0 on line 470 |
| [GitHub REST description](https://github.com/github/rest-api-description/blob/d839062202969f0d38fbf465c8bf96ce4dfb4ae7/descriptions/api.github.com/api.github.com.json#L80754) | 14,693,882 | Get repository content on line 80,754 |
| [TypeScript checker](https://github.com/microsoft/TypeScript/blob/c63de15a992d37f0d6cec03ac7631872838602cb/src/compiler/checker.ts#L37714) | 3,121,747 | `checkCallExpression` on line 37,714 |
| [Kubernetes API](https://github.com/kubernetes/kubernetes/blob/6554a3ac262b52ce0a369cb8174d03077ce36c17/api/openapi-spec/swagger.json#L10848) | 4,381,083 | PodSpec definition on line 10,848 |

The control resolves each path with `gh api`, fetches the raw Git blob,
checks its object ID with `git hash-object` and verifies the line and
local `rg` hit. It answers all eight questions. Wit can now answer them
without leaving the pinned workflow. CLI `cat` preserves the original
line terminator. Search and MCP return line content.

These cases deliberately cross the old scan and cache limits. They
measure retrieval at known paths, not general accuracy or latency.
File sizes are source bytes, not network measurements. A text search
can transfer the whole file. A finite range can finish earlier, as
[the local HTTP test](../../crates/wit-snapshot/tests/large_files.rs)
checks by withholding the rest of the response.

Run with Node, Git, a signed-in GitHub CLI and ripgrep. Use the two
executable paths to compare with the previous release.

```bash
WIT_BEFORE=/path/to/v0.1.83 WIT_AFTER=/path/to/wit \
  node benchmarks/navigation/large-files.cjs
```

## Finding a declared method on 22 December 2026

An agent knows the type, method and file. It needs the right range and
source at a specific commit. The [live replay](members.cjs) compares
v0.1.84 with `ast symbols --member Type.method --source` on the same
seven files in native memory mode. Each result must match the pinned
Git lines, including the path and inclusive range.

| Declaration | Lines | `--name` stdout tokens | `--member` stdout tokens |
| --- | ---: | ---: | ---: |
| [Click Group.invoke](https://github.com/pallets/click/blob/656c391b60c93f2cb052967f7e9c66a8d678900d/src/click/core.py#L2429-L2493) | 2429–2493 | 1,247 | 563 |
| [Django URLField.to_python](https://github.com/django/django/blob/75c356457b9c742933124e6dc2eb7422135c5c30/django/forms/fields.py#L785-L804) | 785–804 | 2,391 | 171 |
| [Rust IterMut::next](https://github.com/rust-lang/rust/blob/47a8f579a69d8698076118bb70e11452ce91d6b3/library/alloc/src/collections/btree/map.rs#L1837-L1845) | 1837–1845 | 1,328 | 86 |
| [Go response.Write](https://github.com/golang/go/blob/3901409b5d0fb7c85a3e6730a59943cc93b2835c/src/net/http/server.go#L1664-L1666) | 1664–1666 | 602 | 41 |
| [OpenJDK KeySet.remove](https://github.com/openjdk/jdk/blob/9ad2e63f176364b96a827af80055e7db4b61fc9a/src/java.base/share/classes/java/util/HashMap.java#L994-L996) | 994–996 | 334 | 45 |
| [CPython Semaphore.acquire](https://github.com/python/cpython/blob/ebf955df7a89ed0c7968f79faec1de49f61ed7cb/Lib/asyncio/locks.py#L386-L426) | 386–426 | 618 | 337 |
| [VS Code Emitter.dispose](https://github.com/microsoft/vscode/blob/ac4cbdf48759c7d8c3eb91ffe6bb04316e263c57/src/vs/base/common/event.ts#L1039-L1070) | 1039–1070 | 594 | 340 |
| **Total** | | **7,114** | **1,583** |

Passing the qualified spelling to the old `--name` regex returned no
source in all seven cases. Anchoring the method name alone returned all
seven targets among 61 definitions. The table compares this successful
one-call approach with the new one, counting stdout with `o200k_base`.
The replay also checks that the old regex results are unchanged.
Filtering `--json` locally by parent or signature and calling `cat --lines`
worked in 14 Wit calls. The new selector needed seven. A `gh api` download
and a language parser can also solve the task. Python's `ast` independently
confirmed the ranges for the three Python examples.

Direct MCP and Code Mode each returned 61 items in 31,866 bytes with the
anchored method names and seven items in 5,110 bytes with `member`.
Counts cover compact JSON for the structured pages, including provenance.
Code Mode can already filter before returning to the model. This replay
measures the operation itself. It excludes transport, setup and latency.

With the file omitted, the intended range appeared among the results for
one of five large repositories before and three after. Django worked in
both runs. The extra type hint recovered Rust and OpenJDK. Go and VS Code
still missed the expected file. Different types can share a short name.
GitHub's index can change, so the separate unscoped run reports observed
hits and does not require a fixed ranking. Check the coverage warning.

Run with Node, Python 3, Git, a signed-in GitHub CLI and `js-tiktoken`.

```bash
work=$(mktemp -d)
npm install --prefix "$work" --ignore-scripts --no-audit --no-fund js-tiktoken@1.0.21
export NODE_PATH="$work/node_modules" WIT_BEFORE=/path/to/v0.1.84 WIT_AFTER=/path/to/wit
node benchmarks/navigation/members.cjs
node benchmarks/navigation/members.cjs --unscoped
```

## What to pursue next

Keep the small set of familiar commands. Prioritize scoped reads and compact
evidence over adding more command families. Measure a held-out set of
unfamiliar repositories and include discovery help, generated commands,
network bytes and API quotas before deciding to change the default backend.
The public-only memory mode can transfer whole files for text searches
and loses its index when the process exits. Use `wit session` to keep it for follow-up reads.
