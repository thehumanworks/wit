mod cat;
mod dep;
mod quick_help;
mod session;
use session::Memory;

use clap::{ArgAction, ArgGroup, CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum};
use colored::Colorize;
use std::fs;
use std::path::PathBuf;

const SKILL_MD: &str = include_str!("skill/SKILL.md");
use wit::{
    ast::{self, AstLanguage, SymbolFilter},
    coverage::ScanReport,
    ensure_rustls_provider,
    evidence::{Pair, Snippet},
    gitops::ops::{
        BlobWalkOptions, BranchMetadata, CacheAcquisitionMode, CacheBranchSelection, CachedRead,
        GrepOptions, GrepResult, IgnoreMatcher, collect_tree, grep_repo_with_report,
        list_dir_with_ignore, list_remote_branches, open_github_ref, read_file,
        revalidate_github_repo, walk_text_blobs_with_report,
    },
    go_target::GoTarget,
    mcp::McpMode,
    search::{DEFAULT_GITHUB_REPO_LIMIT, MAX_GITHUB_REPOS},
    search_run, sed,
    snapshot::{
        CliSnapshotBackend, grep_memory_with_report, list_remote_branches_api, preview_text,
        read_memory_text, walk_memory_with_report,
    },
};
use wit_snapshot::{DirEntry, EntryKind, MemoryBackend, RepoSnapshot, SnapshotProvenance};

// `scripts/gen_formal_constants.mjs` extracts the claims in ROOT_AFTER_HELP and BACKEND_HELP
// (default backend, disk read order, cloud cache defaults and disable values) and
// `formal/Wit/CacheSource.lean` proves them against the code, so rewording a claimed sentence
// means updating the generator; `crates/wit/tests/cli_help.rs` snapshots the rendered help.
const ROOT_ABOUT: &str =
    "Read GitHub via disk cache (default) or WIT_SNAPSHOT_BACKEND=memory (public, no clone).";
const ROOT_QUICKSTART: &str = "wit rg --backend memory -n 'def get' psf/requests src/requests\nUse wit COMMAND -h for one example or --help for all options. Pin reads with --ref SHA.";

const CACHE_AFTER_HELP: &str = "Disk backend (default): force-refresh the bare-repo cache for the repository default branch, or the selected branch when --branch is set. The refill resolves the branch commit with git ls-remote, downloads that commit's pack from the shared cloud cache (WIT_CACHE_URL; on by default in release builds) and verifies it locally, and falls back to a depth-1 GitHub clone. Memory backend: open the repo over the GitHub API into RAM (prefetch tree; no WIT_CACHE_DIR writes, no shared cloud cache).\n\nPass the repository as a positional `owner/repo` or with -r/--repo. If both are given they must match.\n\nRepo-reading commands on disk normally serve cached content immediately and revalidate in the background. Pass --refresh-cache on tree, ls, cat, rg, sed, head, tail, or ast when a disk read must wait for a fresh cache.\n\nExamples:\n  wit cache ratatui/ratatui\n  wit cache -r ratatui/ratatui --ref main\n  wit cache ratatui/ratatui --ref v0.29.0\n  wit cache octocat/Hello-World --backend memory";

const ROOT_AFTER_HELP: &str = "\
Snapshot backends: repo commands (cache, branches, tree, ls, cat, rg, sed, head, tail, ast) default to the disk backend. Choose with --backend disk|memory or WIT_SNAPSHOT_BACKEND=disk|memory; --backend wins over WIT_SNAPSHOT_BACKEND. The memory backend loads a public repo over the GitHub API into RAM (REST and authenticated GraphQL batches), with no WIT_CACHE_DIR writes and no shared cloud cache; it maps cache to an in-memory pin/prefetch and lists branches via the GitHub API.

Disk cache: shallow bare repos in .wit/cache under the system temp directory (override with WIT_CACHE_DIR). Disk read order: local cache, then shared cloud pack cache, then GitHub clone. A cold cache, a moved branch, --refresh-cache, or wit cache resolves the branch commit with git ls-remote, downloads that commit's pack from the shared cloud cache, verifies it locally, and falls back to a depth-1 GitHub clone when the cloud cache is off, misses, or fails verification.

Cache freshness: disk reads use a branch-keyed stale-while-revalidate cache by default: a warm local cache is served at once and revalidated in the background. Pass --ref REF on cache, tree, ls, cat, rg, sed, head, tail, or ast to read a branch, tag, or full 40-character commit SHA instead of the repository default branch (--branch is an alias). A tag or commit is fetched once into an immutable per-commit cache and never revalidated. Every disk read prints `snapshot: backend=disk repo=OWNER/REPO ref=REF commit=SHA cache=branch|pinned` on stderr; pass --ref SHA to repeat a read at exactly that commit. Pass --refresh-cache on tree, ls, cat, rg, sed, head, tail, or ast to force refresh the selected branch before reading. Use wit cache owner/repo for an explicit cache refresh. No public TTL/max-age option is exposed.

Shared cloud cache: WIT_CACHE_URL sets its base URL (https://, or http:// on loopback); a valid URL turns it on in any build. Release builds default WIT_CACHE_URL to https://wit-cache.rodat-human-ada.workers.dev; debug builds (cargo run, cargo test) default to off. Packagers can bake another default with WIT_DEFAULT_CACHE_URL at build time. Disable it with WIT_CACHE_URL=off (also: empty, 0, false, no, none, disabled; any case). WIT_CACHE_TIMEOUT_MS (default 60000) bounds the pack download and WIT_CACHE_MAX_BYTES (default 536870912) caps its size. Requests to the cloud cache carry no credentials.

Branch discovery: run wit branches owner/repo (or -r owner/repo) to list available branch names with ahead/behind, merged, tip, author, and created-time metadata before choosing --ref REF.

search always uses the GitHub REST API (no disk cache). search and the memory backend send GITHUB_TOKEN when set, for higher GitHub rate limits. Repo-scoped commands accept owner/repo as a positional argument or via -r/--repo (if both are given they must match).";

const BACKEND_HELP: &str = "Snapshot backend: disk (default; local bare-repo cache filled from the shared cloud pack cache, else a GitHub clone) or memory (GitHub API into RAM, no disk writes). Overrides WIT_SNAPSHOT_BACKEND";

const BRANCHES_BACKEND_HELP: &str = "Snapshot backend: disk (default; git fetch from GitHub into a temporary directory) or memory (GitHub REST API). Overrides WIT_SNAPSHOT_BACKEND";

const REFRESH_CACHE_HELP: &str = "Refill the disk cache for the branch before reading (cloud pack, else GitHub clone); ignored with --backend memory";

#[derive(Parser)]
#[command(name = "wit", version)]
#[command(about = ROOT_ABOUT, long_about = None, after_help = ROOT_QUICKSTART)]
struct WitCli {
    /// GitHub host (overrides GH_HOST and GITHUB_HOST)
    #[arg(long, global = true)]
    hostname: Option<String>,
    /// Exclude paths or globs (repeatable)
    #[arg(
        long = "ignore",
        value_name = "PATH|GLOB",
        global = true,
        action = ArgAction::Append
    )]
    ignore: Vec<String>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    #[command(
        about = "Reuse a pinned snapshot in RAM",
        after_help = "One command per line, with shell-style quoting. Omit the repository inside the session. Use rg, cat, head, tail, tree, ls, ast or read-only sed. No shell expansion or local scripts. EOF releases the index and cached files. A failed command stops the session.\n\nExample:\n  printf '%s\\n' 'rg Flask src/flask/app.py' 'head src/flask/app.py' | wit session pallets/flask"
    )]
    Session(session::Options),
    #[command(
        about = "Follow a Cargo or npm dependency to its GitHub commit",
        after_help = "Reads public repositories in memory. Checks crates.io archives and npm release metadata against the lockfile. Prints owner/repo@SHA on stdout and lockfile evidence on stderr. With -- COMMAND, stdout contains only that read.\n\nExamples:\n  wit dep crossterm openai/codex --from codex-rs/Cargo.lock\n  wit dep rand openai/codex --from codex-rs/tui/src/tui.rs -- ls"
    )]
    Dep(dep::Options),
    #[command(
        name = "search",
        visible_alias = "s",
        about = "Find repositories",
        override_usage = "wit <search|s> [OPTIONS]",
        after_help = "Use -p/--pattern to restrict repository names and -q/--query to pass raw GitHub search terms and qualifiers through to the REST API. Common qualifiers include language:, user:, org:, stars:, forks:, size:, created:, pushed:, topic:, archived:, mirror:, template:, license:, help-wanted-issues:, and good-first-issues:.\n\nwit fetches only enough GitHub pages to satisfy --limit (default: 10, max: 1000). Results are ordered by stars. GitHub repository search does not support regex name matching; --pattern is treated as a literal name filter.\n\nSet GITHUB_TOKEN for higher GitHub rate limits.\n\nExamples:\n  wit search -p 'ratatui' -l 'Rust' --limit 20\n  wit search -q 'stars:>1000 topic:tui archived:false' --limit 25\n  wit search -p 'auth' -q 'user:ory language:Go pushed:>2025-01-01'"
    )]
    Search {
        /// Optional repository name filter. GitHub treats this as a literal name search, not regex.
        #[arg(short, long)]
        pattern: Option<String>,

        /// Optional GitHub language qualifier.
        #[arg(short, long)]
        lang: Option<String>,

        /// Additional raw GitHub search terms and qualifiers, passed through as-is.
        #[arg(short, long)]
        query: Option<String>,

        /// Maximum number of repositories to print (GitHub search caps at 1000).
        #[arg(
            short = 'n',
            long = "limit",
            default_value_t = DEFAULT_GITHUB_REPO_LIMIT,
            value_parser = parse_search_limit
        )]
        limit: usize,
    },
    #[command(
        name = "branches",
        about = "List remote branches with default-branch comparison metadata",
        override_usage = "wit branches [OPTIONS] [REPO]",
        group(ArgGroup::new("repo_input").args(["repo", "repo_positional"]).required(true).multiple(true)),
        after_help = "Lists GitHub branches under refs/heads so you can choose an existing value for --branch on cache/read commands. Ahead, behind, and merged are computed against the repository default branch. Created is inferred from the first commit unique to the branch when one exists; otherwise it falls back to the branch tip commit time.\n\nPass the repository as a positional `owner/repo` or with -r/--repo. If both are given they must match.\n\nWith the disk backend (default), branch listing fetches the branch graph from GitHub into a temporary directory; it neither reads nor writes the WIT_CACHE_DIR cache or the shared cloud cache. With --backend memory (or WIT_SNAPSHOT_BACKEND=memory), branch listing uses the GitHub REST API.\n\nExamples:\n  wit branches ratatui/ratatui\n  wit branches -r ratatui/ratatui\n  wit branches octocat/Hello-World --backend memory"
    )]
    Branches {
        /// Repository in "owner/repo" format
        #[arg(short = 'r', long = "repo")]
        repo: Option<String>,

        /// Repository in "owner/repo" format (alternative to -r/--repo)
        #[arg(value_name = "REPO")]
        repo_positional: Option<String>,

        #[arg(long = "backend", value_name = "disk|memory", help = BRANCHES_BACKEND_HELP)]
        backend: Option<String>,
    },
    #[command(
        name = "cache",
        visible_alias = "c",
        about = "Refresh or pin a snapshot",
        override_usage = "wit <cache|c> [OPTIONS] [REPO]",
        group(ArgGroup::new("repo_input").args(["repo", "repo_positional"]).required(true).multiple(true)),
        after_help = CACHE_AFTER_HELP
    )]
    Cache {
        /// Repository in "owner/repo" format
        #[arg(short = 'r', long = "repo")]
        repo: Option<String>,

        /// Repository in "owner/repo" format (alternative to -r/--repo)
        #[arg(value_name = "REPO")]
        repo_positional: Option<String>,

        /// Branch, tag, or full commit SHA to cache (default: the repository default branch)
        #[arg(long = "ref", visible_alias = "branch", value_name = "REF")]
        branch: Option<String>,

        #[arg(long = "backend", value_name = "disk|memory", help = BACKEND_HELP)]
        backend: Option<String>,
    },
    #[command(
        name = "tree",
        visible_alias = "t",
        about = "List paths recursively",
        override_usage = "wit <tree|t> [OPTIONS] [REPO] [PATH]",
        after_help = "Start here to understand a repo's structure. Narrow with a path to avoid noise on large repos. Use -l to see file sizes and decide whether to cat or head.\n\nA tree longer than 300 lines prints only its top levels, with the file count of each deeper directory, and a note with the next command. Pass --full for every file; WIT_TREE_MAX_LINES sets the limit (0 turns it off).\n\nPass the repository as a positional `owner/repo` or with -r/--repo. If both are given they must match.\n\nExamples:\n  wit tree ratatui/ratatui\n  wit tree ratatui/ratatui src/widgets\n  wit tree -r ratatui/ratatui src\n  wit tree -l ratatui/ratatui src\n  wit tree octocat/Hello-World --backend memory"
    )]
    Tree {
        /// Repository in "owner/repo" format
        #[arg(short = 'r', long = "repo")]
        repo: Option<String>,

        /// Branch, tag, or full commit SHA to read (default: the repository default branch)
        #[arg(long = "ref", visible_alias = "branch", value_name = "REF")]
        branch: Option<String>,

        #[arg(long = "refresh-cache", action = ArgAction::SetTrue, help = REFRESH_CACHE_HELP)]
        refresh_cache: bool,

        /// Repository and optional path: `owner/repo [path]`, or just `[path]` when using -r/--repo
        #[arg(value_name = "REPO|PATH")]
        args: Vec<String>,

        /// Show file sizes: lines and approximate token count
        #[arg(short = 'l', long = "long")]
        long: bool,

        /// Print every file even when the tree is longer than WIT_TREE_MAX_LINES (default 300)
        #[arg(long = "full")]
        full: bool,

        #[arg(long = "backend", value_name = "disk|memory", help = BACKEND_HELP)]
        backend: Option<String>,
    },
    #[command(
        name = "ls",
        about = "List a directory",
        override_usage = "wit ls [OPTIONS] [REPO] [PATH]",
        after_help = "Use to browse one directory level at a time. Unlike tree (recursive), ls shows only immediate children. Use -l to see line counts and token estimates before deciding what to read.\n\nPass the repository as a positional `owner/repo` or with -r/--repo. If both are given they must match.\n\nExamples:\n  wit ls ratatui/ratatui\n  wit ls ratatui/ratatui src/widgets\n  wit ls -r ratatui/ratatui src\n  wit ls -l ratatui/ratatui src\n  wit ls ratatui/ratatui --backend memory"
    )]
    Ls {
        /// Repository in "owner/repo" format
        #[arg(short = 'r', long = "repo")]
        repo: Option<String>,

        /// Branch, tag, or full commit SHA to read (default: the repository default branch)
        #[arg(long = "ref", visible_alias = "branch", value_name = "REF")]
        branch: Option<String>,

        #[arg(long = "refresh-cache", action = ArgAction::SetTrue, help = REFRESH_CACHE_HELP)]
        refresh_cache: bool,

        /// Repository and optional path: `owner/repo [path]`, or just `[path]` when using -r/--repo
        #[arg(value_name = "REPO|PATH")]
        args: Vec<String>,

        /// Show file sizes: lines and approximate token count
        #[arg(short = 'l', long = "long")]
        long: bool,

        #[arg(long = "backend", value_name = "disk|memory", help = BACKEND_HELP)]
        backend: Option<String>,
    },
    #[command(
        name = "cat",
        about = "Read files or line ranges",
        override_usage = "wit cat [OPTIONS] [REPO] <PATH>\n       wit cat --ranges [OPTIONS] [REPO] <PATH:START-END>...\n       wit cat --traceback [--ref TAG] REPO < report.txt",
        after_help = "Examples:\n  wit cat --traceback --ref 8.1.7 pallets/click < trace.txt\n  wit cat owner/repo/README.md\n  wit cat -n --lines 80-140 owner/repo src/main.rs\n  wit cat --ranges owner/repo src/main.rs:10-16 tests/cli.rs:42 src/main.rs:90-95\n\nRanges are inclusive. Use N for one line or N- through the end. --ranges prints path:start-end headers in argument order. The 500-line limit applies to the entire batch. Narrow it or use --full if it exceeds the limit. WIT_CAT_MAX_LINES sets the limit (0 disables it)."
    )]
    Cat {
        /// Repository in "owner/repo" format
        #[arg(short = 'r', long = "repo")]
        repo: Option<String>,

        /// Branch, tag, or full commit SHA to read (default: the repository default branch)
        #[arg(long = "ref", visible_alias = "branch", value_name = "REF")]
        branch: Option<String>,

        #[arg(long = "refresh-cache", action = ArgAction::SetTrue, help = REFRESH_CACHE_HELP)]
        refresh_cache: bool,

        /// owner/repo and a path, or PATH:START-END operands with --ranges
        #[arg(value_name = "REPO|PATH", required_unless_present = "traceback")]
        args: Vec<String>,

        /// Read a Python traceback from stdin. Uses --ref or an exact package version in the report.
        #[arg(long, conflicts_with_all = ["lines", "ranges"])]
        traceback: bool,

        /// Read several excerpts together, including repeated paths
        #[arg(long, conflicts_with = "lines")]
        ranges: bool,

        #[command(flatten)]
        format: cat::Format,

        /// Disable the output line limit (default 500)
        #[arg(long = "full")]
        full: bool,

        /// Read one inclusive range (also START,END or START-). Memory mode supports files up to 16 MiB
        #[arg(short = 'L', long = "lines", value_name = "START-END", value_parser = parse_line_range)]
        lines: Option<(usize, usize)>,

        #[arg(long = "backend", value_name = "disk|memory", help = BACKEND_HELP)]
        backend: Option<String>,
    },
    #[command(
        name = "rg",
        visible_alias = "grep",
        about = "Search file contents",
        override_usage = "wit rg [OPTIONS] <PATTERN> [REPO] [PATH]...\n       wit rg --files [OPTIONS] [REPO] [PATH]...",
        after_help = "Paths restrict the search to files or directories. In memory mode, pass one file to search up to 16 MiB. Broader scans skip files above 1 MiB. Use --files to list paths without reading file bodies or -l to list files containing a match. Line numbers are on by default.\n\nExamples:\n  wit rg --go-target linux/amd64 openFileNolog golang/go src/os\n  wit rg --pair-tests TRAP_HTTP_EXCEPTIONS pallets/flask src tests\n  wit rg --files -g '*.rs' owner/repo src\n  wit rg --heading -C 3 'fn render' owner/repo src tests\n  wit rg -l 'struct.*Frame' -r ratatui/ratatui\n  wit rg 'Hello' octocat/Hello-World --backend memory"
    )]
    Rg {
        /// Regex pattern to search for (omit with --files)
        #[arg(required_unless_present = "files")]
        pattern: Option<String>,

        /// List repository file paths without reading their contents
        #[arg(long, conflicts_with_all = ["files_with_matches", "count", "long_format", "heading", "context", "before_context", "after_context", "invert_match", "word_regexp", "smart_case", "ignore_case"])]
        files: bool,

        /// Repository in "owner/repo" format
        #[arg(short = 'r', long = "repo")]
        repo: Option<String>,

        /// Repository in "owner/repo" format (alternative to -r/--repo)
        #[arg(value_name = "REPO", required_unless_present_any = ["repo", "files"])]
        repo_positional: Option<String>,

        /// Files or directories to search, relative to the repository root (default: all)
        #[arg(value_name = "PATH")]
        paths: Vec<String>,

        /// Branch, tag, or full commit SHA to search (default: the repository default branch)
        #[arg(long = "ref", visible_alias = "branch", value_name = "REF")]
        branch: Option<String>,

        #[arg(long = "refresh-cache", action = ArgAction::SetTrue, help = REFRESH_CACHE_HELP)]
        refresh_cache: bool,

        /// Case insensitive search
        #[arg(short = 'i', long)]
        ignore_case: bool,

        /// Smart case: case-insensitive if pattern is all lowercase
        #[arg(short = 'S', long)]
        smart_case: bool,

        /// Match whole words only
        #[arg(short = 'w', long)]
        word_regexp: bool,

        /// Invert match (show non-matching lines)
        #[arg(short = 'v', long)]
        invert_match: bool,

        /// Maximum number of matches to show (-m 0 disables searching, like rg)
        #[arg(short = 'm', long)]
        max_count: Option<usize>,

        /// Show the enclosing function or method (up to 60 lines), marking cuts
        #[arg(short = 'W', long, conflicts_with_all = ["files", "count", "files_with_matches", "invert_match"])]
        function_context: bool,

        /// Show full source lines instead of match excerpts marked with […]
        #[arg(long, conflicts_with_all = ["files", "files_with_matches", "count"])]
        full_lines: bool,

        /// Pair an exact identifier's assignment and use with a test (AST languages)
        #[arg(long, conflicts_with_all = ["files", "files_with_matches", "count", "long_format", "heading", "context", "before_context", "after_context", "invert_match", "smart_case", "ignore_case", "function_context", "max_count"])]
        pair_tests: bool,

        /// Search production Go files for OS[/ARCH], reporting unresolved build conditions
        #[arg(long, value_name = "OS[/ARCH]", conflicts_with_all = ["files", "pair_tests"])]
        go_target: Option<GoTarget>,

        /// List skipped files and reasons on stderr alongside the coverage warning
        #[arg(long, conflicts_with = "files")]
        show_skipped: bool,

        /// Lines of context to show before and after matches
        #[arg(short = 'C', long, default_value_t = 0)]
        context: usize,

        /// Lines of context to show before matches
        #[arg(short = 'B', long, default_value_t = 0)]
        before_context: usize,

        /// Lines of context to show after matches
        #[arg(short = 'A', long, default_value_t = 0)]
        after_context: usize,

        /// Glob pattern to filter files (e.g., "*.rs", "src/**")
        #[arg(short = 'g', long)]
        glob: Option<String>,

        /// Only show file names with matches
        #[arg(short = 'l', long)]
        files_with_matches: bool,

        /// Only show count of matches per file
        #[arg(short = 'c', long)]
        count: bool,

        /// Show file sizes alongside file names (useful with -l)
        #[arg(long = "long")]
        long_format: bool,

        /// Only search files of this type, like ripgrep: rust, go, py, js, ts, java, c, cpp, md, toml, yaml, json, sh, rb, kt, swift, cs, php
        #[arg(short = 't', long = "type", value_name = "TYPE")]
        file_type: Option<String>,

        /// Show line numbers (already on)
        #[arg(short = 'n', long = "line-number")]
        _line_number: bool,

        /// Print the path once per file instead of on every result line
        #[arg(long, conflicts_with = "_no_heading")]
        heading: bool,

        /// Repeat paths on every result line (default)
        #[arg(long = "no-heading", hide = true)]
        _no_heading: bool,

        #[arg(long = "backend", value_name = "disk|memory", help = BACKEND_HELP)]
        backend: Option<String>,
    },
    #[command(
        name = "sed",
        about = "Transform text with sed",
        override_usage = "wit sed [OPTIONS] [<SCRIPT>] [REPO] <PATH>",
        after_help = "Use for precise line-range extraction or text transformation. Regex uses Rust syntax, not POSIX BRE. Supports addresses, substitution, hold space, branching, and most POSIX commands.\n\nPass the repository as a positional `owner/repo` or with -r/--repo. If both are given they must match. Trailing --backend/--repo after the script/path are accepted (same as tree/ls/cat).\n\nExamples:\n  wit sed -n '320,460p' modal-labs/modal-client modal/image.py\n  wit sed -n '1,5p' octocat/Hello-World README --backend memory\n  wit sed --backend memory -e 's/Hello/Hi/' octocat/Hello-World README\n  wit sed -r ratatui/ratatui 's/Widget/Component/g' src/lib.rs"
    )]
    Sed {
        /// Suppress automatic printing of pattern space
        #[arg(short = 'n', long = "quiet", alias = "silent")]
        quiet: bool,

        #[arg(long = "refresh-cache", action = ArgAction::SetTrue, help = REFRESH_CACHE_HELP)]
        refresh_cache: bool,

        /// Add script to the commands to be executed
        #[arg(short = 'e', long = "expression")]
        expressions: Vec<String>,

        /// Add script file to the commands to be executed
        #[arg(short = 'f', long = "file", value_name = "FILE")]
        files: Vec<String>,

        /// Repository in "owner/repo" format
        #[arg(short = 'r', long = "repo")]
        repo: Option<String>,

        /// Branch, tag, or full commit SHA to read (default: the repository default branch)
        #[arg(long = "ref", visible_alias = "branch", value_name = "REF")]
        branch: Option<String>,

        #[arg(long = "backend", value_name = "disk|memory", help = BACKEND_HELP)]
        backend: Option<String>,

        /// Positionals: with -r, `<SCRIPT> <PATH>` or `<PATH>` (-e/-f); without -r, `<SCRIPT> <REPO> <PATH>` or `<REPO> <PATH>` (-e/-f)
        #[arg(allow_hyphen_values = true)]
        args: Vec<String>,
    },
    #[command(
        name = "head",
        about = "Read the first lines",
        override_usage = "wit head [OPTIONS] [REPO] <PATH>",
        after_help = "Use to preview a file before deciding whether to read it fully. Pair with tail to read specific sections by position.\n\nPass the repository as a positional `owner/repo` or with -r/--repo. If both are given they must match.\n\nExamples:\n  wit head ratatui/ratatui src/lib.rs\n  wit head -n 50 -r ratatui/ratatui Cargo.toml\n  wit head -N ratatui/ratatui README.md\n  wit head -n 5 octocat/Hello-World README --backend memory"
    )]
    Head {
        /// Repository in "owner/repo" format
        #[arg(short = 'r', long = "repo")]
        repo: Option<String>,

        /// Branch, tag, or full commit SHA to read (default: the repository default branch)
        #[arg(long = "ref", visible_alias = "branch", value_name = "REF")]
        branch: Option<String>,

        #[arg(long = "refresh-cache", action = ArgAction::SetTrue, help = REFRESH_CACHE_HELP)]
        refresh_cache: bool,

        /// Repository and path: `owner/repo PATH`, or just `PATH` when using -r/--repo
        #[arg(value_name = "REPO|PATH", num_args = 1..=2)]
        args: Vec<String>,

        /// Number of lines to show (default: 10)
        #[arg(short = 'n', long = "lines", default_value_t = 10)]
        lines: usize,

        /// Number all output lines
        #[arg(short = 'N', long = "number")]
        number: bool,

        #[arg(long = "backend", value_name = "disk|memory", help = BACKEND_HELP)]
        backend: Option<String>,
    },
    #[command(
        name = "tail",
        about = "Read the last lines",
        override_usage = "wit tail [OPTIONS] [REPO] <PATH>",
        after_help = "Use -p to read from a specific line to end-of-file -- useful when you know a line number from rg output and want the surrounding code.\n\nPass the repository as a positional `owner/repo` or with -r/--repo. If both are given they must match.\n\nExamples:\n  wit tail ratatui/ratatui src/lib.rs\n  wit tail -n 20 -r ratatui/ratatui Cargo.toml\n  wit tail -p 100 ratatui/ratatui src/lib.rs\n  wit tail -n 5 octocat/Hello-World README --backend memory"
    )]
    Tail {
        /// Repository in "owner/repo" format
        #[arg(short = 'r', long = "repo")]
        repo: Option<String>,

        /// Branch, tag, or full commit SHA to read (default: the repository default branch)
        #[arg(long = "ref", visible_alias = "branch", value_name = "REF")]
        branch: Option<String>,

        #[arg(long = "refresh-cache", action = ArgAction::SetTrue, help = REFRESH_CACHE_HELP)]
        refresh_cache: bool,

        /// Repository and path: `owner/repo PATH`, or just `PATH` when using -r/--repo
        #[arg(value_name = "REPO|PATH", num_args = 1..=2)]
        args: Vec<String>,

        /// Number of lines to show (default: 10)
        #[arg(short = 'n', long = "lines", default_value_t = 10)]
        lines: usize,

        /// Start from line N (like tail -n +N)
        #[arg(short = 'p', long = "plus", value_name = "LINE")]
        from_line: Option<usize>,

        /// Number all output lines
        #[arg(short = 'N', long = "number")]
        number: bool,

        #[arg(long = "backend", value_name = "disk|memory", help = BACKEND_HELP)]
        backend: Option<String>,
    },
    #[command(
        name = "ast",
        about = "Find definitions or query syntax",
        after_help = "Structural search built on tree-sitter (rust, python, javascript, typescript, tsx, go, java, c). `symbols` indexes definitions with exact line ranges and nesting so you can read precisely the lines you need; `query` runs a raw tree-sitter S-expression query and prints every capture with its position.\n\nExamples:\n  wit ast symbols --source --name '^(foo|bar)$' owner/repo src/a.rs src/b.rs\n  wit ast symbols --member Group.invoke --source pallets/click src/click/core.py\n  wit ast symbols ratatui/ratatui src/widgets/block.rs\n  wit ast symbols ratatui/ratatui src/widgets --kind fn --name '^render'\n  wit ast symbols -r ratatui/ratatui --glob '*.rs' --json\n  wit ast query '(call_expression function: (identifier) @callee (#eq? @callee \"render\"))' ratatui/ratatui src --lang rust\n  wit ast query '(function_definition name: (identifier) @name)' owner/repo app.py"
    )]
    Ast {
        #[command(subcommand)]
        command: AstCommands,
    },
    #[command(
        name = "skill",
        about = "Manage the agent skill",
        after_help = "Examples:\n  wit skill load                        # Print the skill to stdout\n  wit skill install --path ~/skills     # Install skill directory to ~/skills/wit-skill"
    )]
    Skill {
        #[command(subcommand)]
        command: SkillCommands,
    },
    #[command(
        name = "mcp",
        about = "Start wit MCP (direct by default; Code Mode experimental)",
        after_help = "Direct mode exposes eight typed snapshot-first tools, is the default, and is recommended for simple calls. Experimental Code Mode exposes one native JavaScript code tool. Both are structured, bounded, and resumable; neither requires an external JavaScript runtime.\n\nExamples:\n  wit mcp --transport stdio --mode direct   # Default eight-tool surface\n  wit mcp --transport stdio --mode code     # Experimental one-tool surface"
    )]
    Mcp {
        /// MCP transport to use
        #[arg(long, value_enum, default_value = "stdio")]
        transport: McpTransport,

        /// MCP tool surface to expose
        #[arg(long, value_enum, default_value = "direct")]
        mode: McpMode,
    },
    #[command(name = "__cache-revalidate", hide = true)]
    CacheRevalidate {
        /// Repository in "owner/repo" format
        #[arg(long = "repo")]
        repo: String,

        /// Branch to revalidate
        #[arg(long = "branch", hide = true)]
        branch: Option<String>,
    },
}

#[derive(Subcommand)]
enum SkillCommands {
    #[command(about = "Print the wit skill (SKILL.md) to stdout")]
    Load,
    #[command(about = "Install the wit skill as a directory at the given path")]
    Install {
        /// Directory in which to create the wit-skill folder
        #[arg(long, value_name = "DIR")]
        path: PathBuf,
    },
}

#[derive(Subcommand)]
enum AstCommands {
    #[command(
        about = "List definitions (functions, types, methods, ...) with exact line ranges",
        override_usage = "wit ast symbols [OPTIONS] [REPO] [PATH]..."
    )]
    Symbols {
        /// Repository in "owner/repo" format
        #[arg(short = 'r', long = "repo")]
        repo: Option<String>,

        /// Branch, tag, or full commit SHA to read (default: the repository default branch)
        #[arg(long = "ref", visible_alias = "branch", value_name = "REF")]
        branch: Option<String>,

        #[arg(long = "refresh-cache", action = ArgAction::SetTrue, help = REFRESH_CACHE_HELP)]
        refresh_cache: bool,

        /// Repository and optional files or directories: owner/repo [path ...]
        #[arg(value_name = "REPO|PATH")]
        args: Vec<String>,

        /// Print matching definition lines with path:start-end headers (64 KiB total)
        #[arg(long, requires = "symbol_selector", conflicts_with = "json")]
        source: bool,

        /// Keep only these kind labels (fn, struct, class, method, ...); repeatable
        #[arg(short = 'k', long = "kind", value_name = "KIND", action = ArgAction::Append)]
        kind: Vec<String>,

        /// Trace one exact Python export from a module to its definition (up to 12 files)
        #[arg(long, value_name = "NAME", conflicts_with_all = ["name", "member", "kind", "source", "glob"])]
        export: Option<String>,

        /// Match definition names by regex. Try ^name$ without PATH for a pinned lookup in large repos (authenticated memory mode, partial coverage)
        #[arg(long = "name", value_name = "REGEX", group = "symbol_selector")]
        name: Option<String>,

        /// Exact declared method (Group.invoke or IterMut::next). Keeps overloads. No inheritance lookup
        #[arg(long, value_name = "TYPE.METHOD", group = "symbol_selector")]
        member: Option<ast::Member>,

        /// Glob pattern to filter files (e.g., "*.rs", "src/**")
        #[arg(short = 'g', long = "glob")]
        glob: Option<String>,

        /// Restrict to one language (rust, python, javascript, typescript, tsx, go, java, c)
        #[arg(long = "lang", value_name = "LANG")]
        lang: Option<String>,

        /// Select production Go files for OS[/ARCH], reporting unresolved build conditions
        #[arg(long, value_name = "OS[/ARCH]")]
        go_target: Option<GoTarget>,

        /// List skipped files and reasons on stderr alongside the coverage warning
        #[arg(long)]
        show_skipped: bool,

        /// Maximum files to parse (default: 500)
        #[arg(long = "max-files", default_value_t = 500)]
        max_files: usize,

        /// Emit JSON instead of plaintext
        #[arg(long = "json")]
        json: bool,

        #[arg(long = "backend", value_name = "disk|memory", help = BACKEND_HELP)]
        backend: Option<String>,
    },
    #[command(
        about = "Run a tree-sitter S-expression query and print every capture",
        override_usage = "wit ast query [OPTIONS] <QUERY> [REPO] [PATH]"
    )]
    Query {
        /// tree-sitter query, e.g. '(function_item name: (identifier) @name)'
        query: String,

        /// Repository in "owner/repo" format
        #[arg(short = 'r', long = "repo")]
        repo: Option<String>,

        /// Branch, tag, or full commit SHA to read (default: the repository default branch)
        #[arg(long = "ref", visible_alias = "branch", value_name = "REF")]
        branch: Option<String>,

        #[arg(long = "refresh-cache", action = ArgAction::SetTrue, help = REFRESH_CACHE_HELP)]
        refresh_cache: bool,

        /// Repository and optional file or directory: `owner/repo [path]`, or just `[path]` when using -r/--repo
        #[arg(value_name = "REPO|PATH")]
        args: Vec<String>,

        /// Language the query is written for (required unless PATH is a single source file)
        #[arg(long = "lang", value_name = "LANG")]
        lang: Option<String>,

        /// Select production Go files for OS[/ARCH], reporting unresolved build conditions
        #[arg(long, value_name = "OS[/ARCH]")]
        go_target: Option<GoTarget>,

        /// Glob pattern to filter files (e.g., "*.rs", "src/**")
        #[arg(short = 'g', long = "glob")]
        glob: Option<String>,

        /// List skipped files and reasons on stderr alongside the coverage warning
        #[arg(long)]
        show_skipped: bool,

        /// Maximum files to parse (default: 500)
        #[arg(long = "max-files", default_value_t = 500)]
        max_files: usize,

        /// Emit JSON instead of plaintext
        #[arg(long = "json")]
        json: bool,

        #[arg(long = "backend", value_name = "disk|memory", help = BACKEND_HELP)]
        backend: Option<String>,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
enum McpTransport {
    Stdio,
}

fn parse_search_limit(value: &str) -> Result<usize, String> {
    let limit = value
        .parse::<usize>()
        .map_err(|_| format!("`{value}` is not a valid positive integer"))?;

    if !(1..=MAX_GITHUB_REPOS).contains(&limit) {
        return Err(format!("limit must be between 1 and {MAX_GITHUB_REPOS}"));
    }

    Ok(limit)
}

fn repo_cache_mode(refresh_cache: bool) -> CacheAcquisitionMode {
    if refresh_cache {
        CacheAcquisitionMode::ForceInvalidate
    } else {
        CacheAcquisitionMode::ServeStaleAndRevalidate
    }
}

fn cache_branch_selection(branch: Option<String>) -> CacheBranchSelection {
    branch.map_or(CacheBranchSelection::Default, CacheBranchSelection::named)
}

/// Open the disk cache for `--ref` (a branch, tag, or full commit SHA; the default branch when
/// absent) and report the exact commit on stderr, so every disk read can be cited and repeated
/// with `--ref <commit>`.
async fn open_disk_repo(
    repo: &str,
    reference: Option<&str>,
    mode: CacheAcquisitionMode,
) -> anyhow::Result<CachedRead> {
    let (repository, provenance) = open_github_ref(repo, reference, mode).await?;
    eprintln!("{}", provenance.render());
    Ok(repository)
}

/// Mirror memory-mode citations without mixing a symlink's blob with
/// the line numbers and text of its destination.
fn disk_path(
    repository: &gix::Repository,
    path: &str,
    ignore: &IgnoreMatcher,
    directory: bool,
) -> anyhow::Result<String> {
    let resolved = wit::gitops::links::resolve_path(repository, path, ignore, directory)?;
    if resolved != wit_snapshot::normalize_repo_path(path) {
        let target = if resolved.is_empty() { "." } else { &resolved };
        eprintln!("symlink: {path} -> {target}");
    }
    Ok(resolved)
}

fn disk_file(
    repository: &gix::Repository,
    path: &str,
    patterns: &[String],
) -> anyhow::Result<String> {
    let file = wit::gitops::links::read_file_at(repository, path, &IgnoreMatcher::new(patterns)?)?;
    if file.path != wit_snapshot::normalize_repo_path(path) {
        eprintln!("symlink: {path} -> {}", file.path);
    }
    Ok(file.text)
}

/// Resolve repository from optional `-r/--repo` and optional positional `owner/repo`.
///
/// If both are present they must match; if neither is present, return an error.
fn resolve_repo(flag: Option<String>, positional: Option<String>) -> anyhow::Result<String> {
    match (flag, positional) {
        (None, None) => anyhow::bail!(
            "missing repository: pass owner/repo as a positional argument or with -r/--repo"
        ),
        (Some(repo), None) | (None, Some(repo)) => Ok(repo),
        (Some(flag_repo), Some(positional_repo)) if flag_repo == positional_repo => Ok(flag_repo),
        (Some(flag_repo), Some(positional_repo)) => anyhow::bail!(
            "conflicting repository arguments: -r/--repo '{flag_repo}' vs positional '{positional_repo}'"
        ),
    }
}

/// True when a non-flag positional appears before `-r`/`--repo` for the subcommand.
///
/// Distinguishes `wit tree other/repo -r owner/repo` (positional repo) from
/// `wit tree -r owner/repo src/widgets` (path after `-r`).
fn nonflag_positional_before_repo_flag(argv: &[impl AsRef<str>]) -> bool {
    let argv: Vec<&str> = argv.iter().map(AsRef::as_ref).collect();
    let mut after_subcommand = false;
    let mut i = 1usize; // skip binary name
    while i < argv.len() {
        let a = argv[i];
        if !after_subcommand {
            if a == "--ignore" {
                i += 2;
                continue;
            }
            if a.starts_with("--ignore=") {
                i += 1;
                continue;
            }
            if a.starts_with('-') {
                i += 1;
                continue;
            }
            after_subcommand = true;
            i += 1;
            continue;
        }

        if a == "-r" || a == "--repo" || a.starts_with("--repo=") {
            return false;
        }
        if a == "--branch" || a == "--backend" {
            i += 2;
            continue;
        }
        if a.starts_with("--branch=") || a.starts_with("--backend=") {
            i += 1;
            continue;
        }
        if matches!(
            a,
            "--refresh-cache" | "--long" | "-l" | "-h" | "--help" | "-n" | "--number" | "-N"
        ) {
            i += 1;
            continue;
        }
        if a.starts_with('-') {
            i += 1;
            continue;
        }
        return true;
    }
    false
}

/// The clap command with `wit cache --help` extended by the backend and cache details.
fn cli_command() -> clap::Command {
    WitCli::command().mut_subcommand("cache", |cache| {
        cache.after_help(format!("{CACHE_AFTER_HELP}\n\n{ROOT_AFTER_HELP}"))
    })
}

/// The glob for a ripgrep-style `-t/--type` name (one extension per type; wit globs have no braces).
fn rg_type_glob(name: &str) -> anyhow::Result<&'static str> {
    Ok(match name.to_ascii_lowercase().as_str() {
        "rust" | "rs" => "*.rs",
        "go" => "*.go",
        "py" | "python" => "*.py",
        "js" | "javascript" => "*.js",
        "ts" | "typescript" => "*.ts",
        "tsx" => "*.tsx",
        "java" => "*.java",
        "kotlin" | "kt" => "*.kt",
        "c" => "*.c",
        "h" => "*.h",
        "cpp" | "c++" | "cc" => "*.cpp",
        "cs" | "csharp" => "*.cs",
        "rb" | "ruby" => "*.rb",
        "php" => "*.php",
        "swift" => "*.swift",
        "sh" | "bash" | "shell" => "*.sh",
        "md" | "markdown" => "*.md",
        "toml" => "*.toml",
        "yaml" | "yml" => "*.yaml",
        "json" => "*.json",
        "proto" | "protobuf" => "*.proto",
        "lua" => "*.lua",
        "zig" => "*.zig",
        "scala" => "*.scala",
        "ex" | "elixir" => "*.ex",
        "html" => "*.html",
        "css" => "*.css",
        "sql" => "*.sql",
        other => anyhow::bail!(
            "unknown --type '{other}'; use one of rust, go, py, js, ts, tsx, java, kt, c, h, cpp, cs, rb, php, swift, sh, md, toml, yaml, json, proto, lua, zig, scala, ex, html, css, sql, or pass -g '*.EXT'"
        ),
    })
}

/// Rewrite argument shapes agents commonly try before clap sees them.
///
/// - `wit --ref REF CMD ...` (or `--branch`, or `--ref=REF`) moves the flag after the
///   subcommand, where it is defined.
fn normalize_agent_argv(mut args: Vec<std::ffi::OsString>) -> Vec<std::ffi::OsString> {
    let count = match args.get(1).and_then(|a| a.to_str()) {
        Some("--ref" | "--branch") if args.len() >= 4 => 2,
        Some(flag)
            if (flag.starts_with("--ref=") || flag.starts_with("--branch=")) && args.len() >= 3 =>
        {
            1
        }
        _ => 0,
    };
    if count != 0 {
        let flag: Vec<_> = args.drain(1..=count).collect();
        let index = if args.get(1).is_some_and(|a| a == "ast") && args.len() > 2 {
            3
        } else {
            2
        };
        args.splice(index..index, flag);
    }
    // rg already searches recursively. Accept grep's common -rn spelling
    // without interpreting "n" as the argument to wit's -r/--repo.
    if args.get(1).is_some_and(|a| a == "grep")
        && args.get(2).is_some_and(|a| a == "-rn" || a == "-nr")
    {
        args[2] = "-n".into();
    }
    args
}

/// Default `wit cat` line limit. Above it, cat prints the first lines and a note.
const DEFAULT_CAT_MAX_LINES: usize = 500;
const DEFAULT_TREE_MAX_LINES: usize = 300;

fn tree_max_lines() -> usize {
    std::env::var("WIT_TREE_MAX_LINES")
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(DEFAULT_TREE_MAX_LINES)
}

/// The note after a depth-limited `wit tree`, with the commands to go deeper.
fn tree_overview_note(
    repo: &str,
    path: Option<&str>,
    reference: Option<&str>,
    overview: &wit::gitops::ops::TreeOverview,
    limit: usize,
) -> String {
    let ref_arg = reference.map(|r| format!(" --ref {r}")).unwrap_or_default();
    let dir = path
        .map(|p| format!("{}/", p.trim_matches('/')))
        .unwrap_or_default();
    let shown = if overview.clipped {
        format!("the first {limit} entries")
    } else {
        format!("depth {}", overview.depth)
    };
    format!(
        "[wit tree: {files} files, more than {limit} lines; showing {shown}, with file counts for deeper directories. List one with `wit tree {repo} {dir}DIR{ref_arg}`, find files with `wit rg -l PATTERN {repo}{ref_arg}`, or pass --full.]",
        files = overview.files
    )
}

/// Line limit for `wit cat` from WIT_CAT_MAX_LINES (0 turns the limit off).
fn cat_max_lines() -> usize {
    std::env::var("WIT_CAT_MAX_LINES")
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(DEFAULT_CAT_MAX_LINES)
}

/// The note `wit cat` prints after a truncated file, with the exact next command.
fn cat_truncation_note(
    repo: &str,
    path: &str,
    reference: Option<&str>,
    (first, shown_end): (usize, usize),
    last: usize,
    total: usize,
) -> String {
    let start = shown_end + 1;
    let next_end = wit_contracts::lines::advance(shown_end, start - first, last);
    let ref_arg = reference.map(|r| format!(" --ref {r}")).unwrap_or_default();
    format!(
        "[wit cat: printed lines {first}-{shown_end} of {total}. Read more with `wit cat -n --lines {start}-{next_end} {repo} {path}{ref_arg}`, search with `wit rg -n PATTERN {repo} {path}{ref_arg}`, or pass --full for the whole file.]"
    )
}

/// Parse `--lines` as `START-END`, `START,END`, `START:END`, `START-`, or `N`.
fn parse_line_range(value: &str) -> Result<(usize, usize), String> {
    let value = value.trim();
    let (start, end) = match value.find(['-', ',', ':']) {
        Some(index) => (&value[..index], Some(value[index + 1..].trim())),
        None => (value, None),
    };
    let number = |text: &str| {
        text.trim()
            .parse::<usize>()
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(|| format!("expected line numbers like 80-140, got '{value}'"))
    };
    let start = number(start)?;
    let end = match end {
        None => start,
        Some("") => usize::MAX,
        Some(end) => number(end)?,
    };
    if end < start {
        return Err(format!("the range '{value}' ends before it starts"));
    }
    Ok((start, end))
}

/// Split `owner/repo/path/to/file` into (`owner/repo`, `path/to/file`).
///
/// Agents often pass the repository and path as one argument. Only plain
/// `owner/repo/...` is accepted, so a GitHub URL with `blob/REF` is not
/// silently misread as a path.
fn split_repo_and_path(arg: &str) -> Option<(String, String)> {
    let mut parts = arg.splitn(3, '/');
    let owner = parts.next()?;
    let repo = parts.next()?;
    let path = parts.next()?.trim_matches('/');
    if owner.is_empty() || repo.is_empty() || path.is_empty() || owner.contains(':') {
        return None;
    }
    Some((format!("{owner}/{repo}"), path.to_string()))
}

/// `-r owner/repo owner/repo/path` names the same repository twice; keep the path.
fn strip_repo_prefix(repo: &str, arg: &str) -> Option<String> {
    arg.strip_prefix(repo)
        .and_then(|rest| rest.strip_prefix('/'))
        .map(|rest| rest.trim_matches('/'))
        .filter(|rest| !rest.is_empty())
        .map(str::to_string)
}

/// Tree/ls style: `wit tree owner/repo [path]` or `wit tree -r owner/repo [path]`.
///
/// `argv` is the original process argv (including binary name) used to detect
/// `wit tree other/repo -r owner/repo` as a conflicting positional repo, while
/// still treating `wit tree -r owner/repo src/widgets` as a path.
fn resolve_repo_and_optional_path(
    flag: Option<String>,
    args: Vec<String>,
    argv: &[impl AsRef<str>],
) -> anyhow::Result<(String, Option<String>)> {
    match flag {
        None => match args.len() {
            0 => Err(anyhow::anyhow!(
                "missing repository: pass owner/repo as a positional argument or with -r/--repo"
            )),
            1 => Ok(split_repo_and_path(&args[0])
                .map(|(repo, path)| (repo, Some(path)))
                .unwrap_or_else(|| (args[0].clone(), None))),
            2 => Ok((args[0].clone(), Some(args[1].clone()))),
            _ => Err(anyhow::anyhow!(
                "too many arguments: expected owner/repo [path]"
            )),
        },
        Some(flag_repo) => match args.len() {
            0 => Ok((flag_repo, None)),
            1 if args[0] == flag_repo => Ok((flag_repo, None)),
            1 if strip_repo_prefix(&flag_repo, &args[0]).is_some() => {
                let path = strip_repo_prefix(&flag_repo, &args[0]);
                Ok((flag_repo, path))
            }
            1 if nonflag_positional_before_repo_flag(argv) => {
                // Positional appeared before -r/--repo → treat as repo, not path.
                let repo = resolve_repo(Some(flag_repo), Some(args[0].clone()))?;
                Ok((repo, None))
            }
            1 => Ok((flag_repo, Some(args[0].clone()))),
            2 => {
                let repo = resolve_repo(Some(flag_repo), Some(args[0].clone()))?;
                Ok((repo, Some(args[1].clone())))
            }
            _ => Err(anyhow::anyhow!(
                "too many arguments: expected [-r owner/repo] [owner/repo] [path]"
            )),
        },
    }
}

/// Cat/head/tail style: `wit cat owner/repo PATH` or `wit cat -r owner/repo PATH`.
fn resolve_repo_and_required_path(
    flag: Option<String>,
    args: Vec<String>,
) -> anyhow::Result<(String, String)> {
    match flag {
        None => match args.len() {
            2 => Ok((args[0].clone(), args[1].clone())),
            1 => split_repo_and_path(&args[0]).ok_or_else(|| {
                anyhow::anyhow!(
                    "missing arguments: expected owner/repo PATH, owner/repo/PATH, or -r owner/repo PATH"
                )
            }),
            0 => Err(anyhow::anyhow!(
                "missing arguments: expected owner/repo PATH, owner/repo/PATH, or -r owner/repo PATH"
            )),
            _ => Err(anyhow::anyhow!(
                "too many arguments: expected owner/repo PATH"
            )),
        },
        Some(flag_repo) => match args.len() {
            1 => {
                let path = strip_repo_prefix(&flag_repo, &args[0]).unwrap_or_else(|| args[0].clone());
                Ok((flag_repo, path))
            }
            2 => {
                let repo = resolve_repo(Some(flag_repo), Some(args[0].clone()))?;
                Ok((repo, args[1].clone()))
            }
            0 => Err(anyhow::anyhow!(
                "missing path: expected PATH after repository"
            )),
            _ => Err(anyhow::anyhow!(
                "too many arguments: expected [-r owner/repo] [owner/repo] PATH"
            )),
        },
    }
}

/// Rg style: pattern is separate; repo via `-r` and/or trailing positional.
fn resolve_repo_only(flag: Option<String>, positional: Option<String>) -> anyhow::Result<String> {
    resolve_repo(flag, positional)
}

/// Record the failing command line so a not-found error can print it again with
/// the suggested path in place (`Run: wit cat -n owner/repo real/path.rs`).
///
/// The path is the one argv token equal to `path`, or `repo/path` when the
/// repository and path were passed as one argument.
fn remember_retry_command(argv: &[String], repo: &str, path: &str) {
    let path = path.trim_matches('/');
    let combined = format!("{repo}/{path}");
    let mut found = false;
    let words: Vec<String> = argv
        .iter()
        .enumerate()
        .map(|(index, word)| {
            let trimmed = word.trim_matches('/');
            if index == 0 {
                "wit".to_string()
            } else if !found && trimmed == path {
                found = true;
                "{path}".to_string()
            } else if !found && trimmed == combined {
                found = true;
                format!("{repo}/{{path}}")
            } else {
                shell_quote(word)
            }
        })
        .collect();
    if found {
        wit::gitops::ops::set_retry_template(path, words.join(" "));
    }
}

fn shell_quote(word: &str) -> String {
    if !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./=:,@+%".contains(c))
    {
        word.to_string()
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

/// Resolve `wit rg` positionals into the repository and the paths to search.
///
/// Accepts the shapes agents carry over from ripgrep and from the other wit
/// commands: `PATTERN owner/repo [PATH]...`, `PATTERN owner/repo/PATH [PATH]...`,
/// `PATTERN -r owner/repo [PATH]...`, and paths written as `owner/repo/PATH`.
fn rg_repo_and_paths(
    flag: Option<String>,
    positional: Option<String>,
    mut paths: Vec<String>,
) -> anyhow::Result<(String, Vec<String>)> {
    let positional = match (flag.as_deref(), positional) {
        // With -r/--repo, `wit rg PAT -r owner/repo src/` puts the first path in
        // the repo slot; only the repo itself is kept there.
        (Some(flag_repo), Some(first)) if first != flag_repo => {
            paths.insert(0, first);
            None
        }
        (_, Some(first)) => match split_repo_and_path(&first) {
            Some((repo, path)) => {
                paths.insert(0, path);
                Some(repo)
            }
            None => Some(first),
        },
        (_, None) => None,
    };
    let repo = resolve_repo_only(flag, positional)?;
    let paths = paths
        .into_iter()
        .map(|path| {
            strip_repo_prefix(&repo, &path)
                .unwrap_or_else(|| path.trim_start_matches("./").trim_matches('/').to_string())
        })
        .filter(|path| !path.is_empty() && path != ".")
        .collect();
    Ok((repo, paths))
}

async fn open_memory_snapshot(
    repo: &str,
    branch: Option<&str>,
) -> anyhow::Result<wit_snapshot::MemoryPin<wit_snapshot::ReqwestGitHubClient>> {
    Ok(MemoryBackend::from_env()?.pin(repo, branch).await?)
}

async fn memory_path(
    snapshot: &session::Snapshot,
    path: &str,
    ignore: &IgnoreMatcher,
) -> anyhow::Result<String> {
    let resolved = match snapshot
        .resolve_path_filtered(path, |p| !ignore.is_ignored(p))
        .await
    {
        Err(wit_snapshot::SnapshotError::MissingPath(_)) => {
            wit::snapshot::ensure_memory_paths_exist(snapshot, &[path.to_owned()])?;
            anyhow::bail!("Path not found: {path}")
        }
        result => result?,
    };
    if resolved != wit_snapshot::normalize_repo_path(path) {
        let target = if resolved.is_empty() { "." } else { &resolved };
        eprintln!("symlink: {path} -> {target}");
    }
    Ok(resolved)
}

#[allow(clippy::large_enum_variant)]
enum ScanSource {
    Disk(CachedRead),
    Memory(session::Snapshot),
}

impl ScanSource {
    /// Resolve before selecting files or inferring a grammar. An alias may
    /// have a different extension from the source it names, or none at all.
    async fn resolve_paths(&self, paths: &mut [String], patterns: &[String]) -> anyhow::Result<()> {
        let ignore = IgnoreMatcher::new(patterns)?;
        for path in paths {
            *path = match self {
                Self::Disk(repo) => disk_path(repo, path, &ignore, false)?,
                Self::Memory(snap) => memory_path(snap, path, &ignore).await?,
            };
        }
        Ok(())
    }
}

async fn memory_file(
    memory: &Memory,
    repo: &str,
    reference: Option<&str>,
    path: &str,
    ignore: &[String],
    through: Option<usize>,
) -> anyhow::Result<String> {
    let ignore = IgnoreMatcher::new(ignore)?;
    if ignore.is_ignored(&wit_snapshot::normalize_repo_path(path)) {
        anyhow::bail!("File '{path}' is excluded by --ignore");
    }
    let snap = memory
        .open(repo, reference, &[path.to_owned()], false)
        .await?;
    let path = memory_path(&snap, path, &ignore).await?;
    match through {
        Some(line) => Ok(snap.source_for_lines(&path, line).await?),
        None => read_memory_text(&snap, &path, &[]).await,
    }
}

fn print_snippets(items: Vec<Snippet>, full_lines: bool) {
    for item in items {
        println!(
            "{}:{}-{}  [{}]",
            item.path,
            item.start,
            item.end(),
            item.label
        );
        for line in item.display_lines(full_lines) {
            println!("{line}");
        }
    }
}

fn print_memory_provenance(provenance: &SnapshotProvenance) {
    eprintln!(
        "snapshot: backend={} repo={} commit={} cache={}",
        provenance.backend, provenance.repo, provenance.commit_sha, provenance.cache_state
    );
}

fn print_ls_entries(entries: &[wit::gitops::ops::FileMetadata], long: bool) {
    if entries.is_empty() {
        println!("{}", "Directory is empty or does not exist.".yellow());
        return;
    }
    if long {
        let max_lines = entries.iter().filter_map(|e| e.lines).max().unwrap_or(0);
        let lines_width = max_lines.to_string().len().max(1);
        for entry in entries {
            if entry.is_dir {
                println!(
                    "{:>width$}  {}/",
                    "",
                    entry.name,
                    width = lines_width + 3 + 3
                );
            } else if entry.is_symlink {
                println!(
                    "{:>width$}  {} [symlink]",
                    "",
                    entry.name,
                    width = lines_width + 6
                );
            } else if entry.is_binary {
                println!(
                    "{:>width$}   {}",
                    "[bin]",
                    entry.name,
                    width = lines_width + 3 + 2
                );
            } else if let Some(lines) = entry.lines {
                let tokens = lines * 5;
                println!(
                    "{:>width$} ln  {:<30} (~{} tok)",
                    lines,
                    entry.name,
                    tokens,
                    width = lines_width
                );
            }
        }
    } else {
        for entry in entries {
            if entry.is_dir {
                println!("{}/", entry.name);
            } else if entry.is_symlink {
                println!("{} [symlink]", entry.name);
            } else {
                println!("{}", entry.name);
            }
        }
    }
}

/// Rough token estimate from a byte size (~4 bytes per token). The memory
/// backend only knows sizes without fetching blobs, so this is the budgeting
/// hint the disk backend's `lines * 5` provides once content is available.
/// The URL API (`showcase/url-api`) prints the same figure.
fn estimate_tokens_from_bytes(bytes: u64) -> u64 {
    bytes.div_ceil(4)
}

fn print_snapshot_ls(entries: &[DirEntry], long: bool) {
    if long {
        for entry in entries {
            match entry.kind {
                EntryKind::Dir => println!("            {}/", entry.name),
                EntryKind::Symlink => println!("            {} [symlink]", entry.name),
                EntryKind::Submodule => println!("            {} [submodule]", entry.name),
                EntryKind::File => {
                    if let Some(size) = entry.size_bytes {
                        println!(
                            "{:>8} B  {}  (~{} tok)",
                            size,
                            entry.name,
                            estimate_tokens_from_bytes(size)
                        );
                    } else {
                        println!("            {}", entry.name);
                    }
                }
            }
        }
    } else {
        for entry in entries {
            match entry.kind {
                EntryKind::Dir => println!("{}/", entry.name),
                EntryKind::Symlink => println!("{} [symlink]", entry.name),
                EntryKind::Submodule => println!("{} [submodule]", entry.name),
                EntryKind::File => println!("{}", entry.name),
            }
        }
    }
}

fn print_snapshot_tree<S: RepoSnapshot>(
    snap: &S,
    path: Option<&str>,
    long: bool,
    ignore_patterns: &[String],
    limit: usize,
) -> anyhow::Result<()> {
    let view = snap.tree(path).map_err(|err| anyhow::anyhow!(err))?;
    let ignore = IgnoreMatcher::new(ignore_patterns)?;
    let filtered = view
        .entries
        .iter()
        .filter(|entry| !ignore.is_ignored(&entry.path));
    if let Some(overview) = wit::gitops::ops::tree_overview_from_paths(
        filtered.clone().map(|entry| entry.path.as_str()),
        path,
        limit,
    ) {
        let provenance = snap.provenance();
        println!("{}", overview.text);
        eprintln!(
            "{}",
            tree_overview_note(
                &provenance.repo,
                path,
                Some(&provenance.commit_sha),
                &overview,
                limit
            )
        );
        return Ok(());
    }
    println!("{}", view.root);

    for entry in filtered {
        let Some(start) =
            wit_contracts::paths::relative(entry.path.as_bytes(), path.unwrap_or("").as_bytes())
        else {
            continue;
        };
        let relative = &entry.path[start..];
        if relative.is_empty() {
            continue;
        }
        let label = if entry.kind == EntryKind::Symlink {
            format!("{relative} [symlink]")
        } else if long {
            if let Some(size) = entry.size_bytes {
                format!(
                    "{relative} ({size} B, ~{} tok)",
                    estimate_tokens_from_bytes(size)
                )
            } else {
                relative.to_string()
            }
        } else {
            relative.to_string()
        };
        println!("  {label}");
    }

    Ok(())
}

/// Bounded whole-line excerpts in lexical order. A nested match already
/// covered by its parent costs no extra output tokens.
#[derive(Default)]
struct SourceOutput {
    text: String,
    omitted: Option<String>,
}

impl SourceOutput {
    fn push(&mut self, path: &str, text: &str, symbols: &[ast::AstSymbol]) {
        const LIMIT: usize = 64 * 1024;
        let mut lines = text.lines().enumerate().peekable();
        let mut covered = 0;
        for symbol in symbols {
            let Some(start) =
                wit_contracts::ast::uncovered(symbol.start_line, symbol.end_line, covered)
            else {
                continue;
            };
            let header = format!("{path}:{start}-{}\n", symbol.end_line);
            let checkpoint = self.text.len();
            if !wit_contracts::ast::fits(checkpoint, header.len(), 0, LIMIT) {
                self.omitted = Some(header);
                return;
            }
            self.text.push_str(&header);
            while let Some(&(index, line)) = lines.peek() {
                if index >= symbol.end_line {
                    break;
                }
                lines.next();
                if index + 1 < start {
                    continue;
                }
                if !wit_contracts::ast::fits(self.text.len(), line.len(), 1, LIMIT) {
                    self.text.truncate(checkpoint);
                    self.omitted = Some(header);
                    return;
                }
                self.text.push_str(line);
                self.text.push('\n');
            }
            covered = symbol.end_line;
        }
    }
}

/// What `wit ast` does with each visited file.
enum AstJob {
    Symbols(SymbolFilter, bool),
    Query {
        language: AstLanguage,
        query: String,
    },
}

#[derive(serde::Serialize)]
struct AstFileReport {
    path: String,
    language: &'static str,
    total_lines: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    symbols: Vec<ast::AstSymbol>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    captures: Vec<ast::AstCapture>,
}

/// Shared `wit ast symbols|query` driver over disk or memory snapshots.
async fn run_ast(
    memory: &Memory,
    command: AstCommands,
    ignore_patterns: &[String],
    argv: &[String],
) -> anyhow::Result<()> {
    let (
        repo,
        branch,
        refresh_cache,
        args,
        glob,
        lang,
        go_target,
        max_files,
        show_skipped,
        json,
        backend,
        export,
        job,
    ) = match command {
        AstCommands::Symbols {
            repo,
            branch,
            refresh_cache,
            args,
            kind,
            source,
            export,
            name,
            member,
            glob,
            lang,
            go_target,
            max_files,
            show_skipped,
            json,
            backend,
        } => {
            let filter = SymbolFilter {
                kinds: kind,
                member,
                name: match name {
                    Some(pattern) => Some(
                        regex::Regex::new(&pattern)
                            .map_err(|err| anyhow::anyhow!("invalid --name regex: {err}"))?,
                    ),
                    None => None,
                },
            };
            (
                repo,
                branch,
                refresh_cache,
                args,
                glob,
                lang,
                go_target,
                max_files,
                show_skipped,
                json,
                backend,
                export,
                AstJob::Symbols(filter, source),
            )
        }
        AstCommands::Query {
            query,
            repo,
            branch,
            refresh_cache,
            args,
            lang,
            go_target,
            glob,
            max_files,
            show_skipped,
            json,
            backend,
        } => (
            repo,
            branch,
            refresh_cache,
            args,
            glob,
            lang,
            go_target,
            max_files,
            show_skipped,
            json,
            backend,
            None,
            // The language is resolved below once the path is known.
            AstJob::Query {
                language: AstLanguage::Rust,
                query,
            },
        ),
    };
    let (repo, mut paths) = if matches!(job, AstJob::Symbols(..)) {
        let mut args = args.into_iter();
        rg_repo_and_paths(repo, args.next(), args.collect())?
    } else {
        let (repo, path) = resolve_repo_and_optional_path(repo, args, argv)?;
        (repo, path.into_iter().collect())
    };
    if let Some(path) = paths.first() {
        remember_retry_command(argv, &repo, path);
    }
    let mut language_filter = match lang.as_deref() {
        Some(name) => Some(AstLanguage::from_name(name).ok_or_else(|| {
            anyhow::anyhow!(
                "unknown --lang '{name}'; supported: {}",
                ast::supported_languages_summary()
            )
        })?),
        None => None,
    };
    if go_target.is_some() {
        if export.is_some() || language_filter.is_some_and(|l| l != AstLanguage::Go) {
            anyhow::bail!("--go-target requires Go, omit --export and other languages");
        }
        language_filter = Some(AstLanguage::Go);
    }
    if let Some(name) = export {
        let [entry] = paths.as_slice() else {
            anyhow::bail!("--export requires exactly one Python file");
        };
        if language_filter.is_some_and(|lang| lang != AstLanguage::Python) {
            anyhow::bail!("--export requires a Python module ending in .py");
        }
        let ignore = IgnoreMatcher::new(ignore_patterns)?;
        let allowed = |p: &str| !ignore.is_ignored(p);
        let sites = match CliSnapshotBackend::from_env_or_flag(backend.as_deref())
            .map_err(anyhow::Error::msg)?
        {
            CliSnapshotBackend::Disk => {
                let repository =
                    open_disk_repo(&repo, branch.as_deref(), repo_cache_mode(refresh_cache))
                        .await?;
                let entry = disk_path(&repository, entry, &ignore, false)?;
                let paths = wit::gitops::ops::sorted_blob_paths(&repository)?;
                ast::trace_export(
                    &entry,
                    &name,
                    max_files,
                    |p| {
                        paths
                            .binary_search_by(|(file, _)| file.as_str().cmp(p))
                            .is_ok()
                    },
                    allowed,
                    |p| std::future::ready(read_file(&repository, &p).map_err(|e| e.to_string())),
                )
                .await
            }
            CliSnapshotBackend::Memory => {
                // The target can be outside the entry module's directory.
                let snap = memory.open(&repo, branch.as_deref(), &[], true).await?;
                let entry = memory_path(&snap, entry, &ignore).await?;
                let snap = &snap;
                ast::trace_export(
                    &entry,
                    &name,
                    max_files,
                    |p| snap.entry(p).is_some_and(|e| e.kind == EntryKind::File),
                    allowed,
                    |p| async move {
                        snap.read(&p)
                            .await
                            .map(|f| f.text)
                            .map_err(|e| e.to_string())
                    },
                )
                .await
            }
        }
        .map_err(anyhow::Error::msg)?;
        if json {
            println!("{}", serde_json::to_string_pretty(&sites)?);
        } else {
            for site in sites {
                let symbol = site.symbol;
                let lines = if symbol.start_line == symbol.end_line {
                    symbol.start_line.to_string()
                } else {
                    format!("{}-{}", symbol.start_line, symbol.end_line)
                };
                println!("{}:{lines}  {}", site.path, symbol.signature);
                if let Some(reason) = site.unresolved {
                    println!("  unresolved: {reason}");
                }
            }
        }
        return Ok(());
    }
    let walk = BlobWalkOptions {
        go_target,
        path_prefix: None,
        glob,
        ignore: ignore_patterns.to_vec(),
        max_bytes: ast::MAX_AST_SOURCE_BYTES,
    };

    if matches!(job, AstJob::Query { .. }) && paths.is_empty() && language_filter.is_none() {
        anyhow::bail!("wit ast query needs --lang LANG unless PATH is a single source file");
    }
    let mut scan = ScanReport::new(show_skipped);
    let source = match CliSnapshotBackend::from_env_or_flag(backend.as_deref())
        .map_err(anyhow::Error::msg)?
    {
        CliSnapshotBackend::Disk => {
            let repository =
                open_disk_repo(&repo, branch.as_deref(), repo_cache_mode(refresh_cache)).await?;
            ScanSource::Disk(repository)
        }
        CliSnapshotBackend::Memory => {
            let index_only = paths.len() > max_files
                || !ignore_patterns.is_empty()
                || walk.glob.is_some()
                || language_filter.is_some();
            let snap = if paths.is_empty()
                && let AstJob::Symbols(filter, _) = &job
                && let Some(name) = filter.hint_name()
            {
                let allowed = wit::snapshot::memory_path_filter(&walk)?;
                let pin = memory.browser(&repo, branch.as_deref(), "").await?;
                let index = pin
                    .symbol_index_with_owner(name, filter.hint_owner(), max_files, |p| {
                        allowed(p)
                            && AstLanguage::from_path(p)
                                .is_some_and(|lang| filter.accepts_language(lang, language_filter))
                    })
                    .await?;
                scan.candidates_only = index.candidates_only;
                index.snapshot
            } else {
                memory
                    .open(&repo, branch.as_deref(), &paths, index_only)
                    .await?
            };
            ScanSource::Memory(snap)
        }
    };
    source.resolve_paths(&mut paths, ignore_patterns).await?;
    let path = paths.first().map(String::as_str);
    let job = match job {
        AstJob::Query { query, .. } => {
            let language = language_filter
                .or_else(|| path.and_then(AstLanguage::from_path))
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "wit ast query needs --lang LANG unless PATH is a single source file (supported: {})",
                        ast::supported_languages_summary()
                    )
                })?;
            ast::validate_query(language, &query)?;
            AstJob::Query { language, query }
        }
        symbols => symbols,
    };
    let accepts = |file: &str| {
        (paths.is_empty()
            || paths
                .iter()
                .any(|prefix| wit::gitops::ops::path_under_prefix(file, prefix)))
            && AstLanguage::from_path(file).is_some_and(|lang| match &job {
                AstJob::Symbols(filter, _) => filter.accepts_language(lang, language_filter),
                AstJob::Query { language, .. } => *language == lang,
            })
    };
    let mut excerpts = SourceOutput::default();
    let mut reports: Vec<AstFileReport> = Vec::new();
    let mut parsed = 0usize;
    let mut truncated = false;
    let mut visit = |file_path: &str, text: &str| -> anyhow::Result<bool> {
        let Some(file_language) = AstLanguage::from_path(file_path) else {
            return Ok(true);
        };

        if !wit_contracts::ast::fits(parsed, 1, 0, max_files) {
            truncated = true;
            return Ok(false);
        }
        parsed += 1;
        let report = match &job {
            AstJob::Symbols(filter, source) => {
                let symbols = ast::symbols(file_language, text, filter)?;
                if *source {
                    excerpts.push(file_path, text, &symbols);
                    return Ok(excerpts.omitted.is_none());
                }
                AstFileReport {
                    path: file_path.to_string(),
                    language: file_language.name(),
                    total_lines: text.lines().count(),
                    symbols,
                    captures: Vec::new(),
                }
            }
            AstJob::Query { query, .. } => {
                let captures = ast::run_query(file_language, text, query)?;
                AstFileReport {
                    path: file_path.to_string(),
                    language: file_language.name(),
                    total_lines: text.lines().count(),
                    symbols: Vec::new(),
                    captures,
                }
            }
        };
        reports.push(report);
        Ok(true)
    };

    match &source {
        ScanSource::Disk(repository) => {
            walk_text_blobs_with_report(repository, &walk, accepts, &mut scan, &mut visit)?;
        }
        ScanSource::Memory(snap) => {
            truncated =
                walk_memory_with_report(snap, &walk, accepts, max_files, &mut scan, &mut visit)
                    .await?;
        }
    }

    scan.warn("--max-files");
    if let AstJob::Symbols(filter, _) = &job
        && filter.member.is_some()
    {
        reports.retain(|r| !r.symbols.is_empty());
        if reports.is_empty() && excerpts.text.is_empty() && excerpts.omitted.is_none() {
            eprintln!(
                "note: no direct declaration in the files checked. Inherited and dynamic methods are not resolved"
            );
        }
    }
    if scan.candidates_only
        && let AstJob::Symbols(filter, _) = &job
        && let Some(name) = filter.hint_name()
    {
        // Keep all regex matches, but surface an exact definition first.
        reports.retain(|r| !r.symbols.is_empty());
        for report in &mut reports {
            report.symbols.sort_by_key(|symbol| symbol.name != name);
        }
        reports.sort_by_key(|r| r.symbols[0].name != name);
    }
    if let Some(path) = path
        && reports.is_empty()
        && AstLanguage::from_path(path).is_none()
        && !path.contains('/')
        && parsed == 0
    {
        // A bare file name with no grammar: say so instead of printing nothing.
        eprintln!(
            "note: no parseable files under '{path}' (supported: {})",
            ast::supported_languages_summary()
        );
    }

    if matches!(job, AstJob::Symbols(_, true)) {
        print!("{}", excerpts.text);
        if let Some(header) = excerpts.omitted {
            eprintln!(
                "note: stopped before {} (64 KiB source limit). Narrow --name or PATH, or use cat --lines",
                header.trim_end()
            );
        }
    } else if json {
        println!("{}", serde_json::to_string_pretty(&reports)?);
    } else {
        let mut blocks = Vec::new();
        for report in &reports {
            match &job {
                AstJob::Symbols(..) => {
                    if report.symbols.is_empty() && path != Some(report.path.as_str()) {
                        continue;
                    }
                    let language =
                        AstLanguage::from_name(report.language).unwrap_or(AstLanguage::Rust);
                    blocks.push(ast::format_symbols(
                        &report.path,
                        language,
                        &report.symbols,
                        report.total_lines,
                    ));
                }
                AstJob::Query { .. } => {
                    if report.captures.is_empty() {
                        continue;
                    }
                    blocks.push(ast::format_captures(&report.path, &report.captures));
                }
            }
        }
        if !blocks.is_empty() {
            println!("{}", blocks.join("\n\n"));
        }
    }
    if truncated {
        eprintln!(
            "warning: incomplete search, stopped after {max_files} files (raise --max-files or narrow PATH/--glob)"
        );
    }
    Ok(())
}

/// Stack for the thread that runs the CLI. Windows gives the main thread
/// 1 MiB, and the clap derive for this many subcommands builds every argument
/// in one function whose debug-build frame alone exceeds that (observed as an
/// immediate stack overflow in `wit --help` on Windows CI).
const CLI_STACK_BYTES: usize = 32 * 1024 * 1024;

fn main() {
    exit_quietly_on_closed_stdout();
    let result = std::thread::Builder::new()
        .name("wit-main".to_string())
        .stack_size(CLI_STACK_BYTES)
        .spawn(|| {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?;
            runtime.block_on(async_main())
        })
        .map_err(anyhow::Error::from)
        .and_then(|worker| {
            worker
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        });
    if let Err(err) = result {
        eprint!("{}", render_cli_error(&err));
        std::process::exit(1);
    }
}

/// Let `wit cat ... | head` end quietly when the reader closes the pipe.
///
/// Rust ignores SIGPIPE, so a `println!` after `head` exits panics with
/// "failed printing to stdout: Broken pipe" and a backtrace on stderr, which
/// agents then read as a failure. Restoring the default SIGPIPE action is not
/// an option: it would also kill wit when a git child process closes its
/// stdin early. Instead, that one panic ends the process silently with the
/// status a shell reports for SIGPIPE (128 + 13).
fn exit_quietly_on_closed_stdout() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let message = info
            .payload()
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| info.payload().downcast_ref::<&str>().copied())
            .unwrap_or_default();
        if is_closed_stdout_panic(message) {
            std::process::exit(141);
        }
        default_hook(info);
    }));
}

fn is_closed_stdout_panic(message: &str) -> bool {
    message.starts_with("failed printing to stdout") && message.contains("Broken pipe")
}

/// Render an error the way `anyhow` does for `main`, minus the stack backtrace.
///
/// `RUST_BACKTRACE=1` is common in agent sandboxes, and a backtrace adds dozens
/// of lines of internal frames to every failed command an agent reads.
fn render_cli_error(err: &anyhow::Error) -> String {
    let mut out = format!("Error: {err}\n");
    let causes: Vec<String> = err.chain().skip(1).map(|cause| cause.to_string()).collect();
    if !causes.is_empty() {
        out.push_str("\nCaused by:\n");
        if causes.len() == 1 {
            out.push_str(&format!("    {}\n", causes[0]));
        } else {
            for (index, cause) in causes.iter().enumerate() {
                out.push_str(&format!("    {index}: {cause}\n"));
            }
        }
    }
    out
}

async fn async_main() -> anyhow::Result<()> {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("__codemode-worker")) {
        anyhow::ensure!(
            std::env::args_os().nth(2).is_none(),
            "__codemode-worker does not accept arguments"
        );
        wit_quickjs_spike::worker::run_worker_process().await;
    }

    ensure_rustls_provider();
    let argv: Vec<String> = std::env::args().collect();
    let root = cli_command();
    if let Some(brief) = quick_help::brief(&root, &argv[1..]) {
        if argv.len() == 1 {
            eprintln!("{brief}");
            std::process::exit(2);
        }
        println!("{brief}");
        return Ok(());
    }
    let cli = WitCli::from_arg_matches(
        &root.get_matches_from(normalize_agent_argv(std::env::args_os().collect())),
    )
    .unwrap_or_else(|err| err.exit());
    wit_snapshot::auth::configure_host(cli.hostname.as_deref())?;
    if let Commands::Session(options) = cli.command {
        return session::run(options, cli.ignore).await;
    }
    if let Commands::Dep(options) = cli.command {
        return dep::run(options, cli.ignore).await;
    }
    execute(cli, argv, &Memory::Once).await
}

async fn execute(cli: WitCli, argv: Vec<String>, memory: &Memory) -> anyhow::Result<()> {
    let ignore_patterns = cli.ignore;
    match cli.command {
        Commands::Session(_) | Commands::Dep(_) => {
            anyhow::bail!("a pinned read cannot change repositories")
        }
        Commands::Search {
            pattern,
            lang,
            query,
            limit,
        } => {
            search(
                pattern.as_deref(),
                lang.as_deref(),
                query.as_deref(),
                limit,
                &ignore_patterns,
            )
            .await?;
        }
        Commands::Branches {
            repo,
            repo_positional,
            backend,
        } => {
            let repo = resolve_repo(repo, repo_positional)?;
            let branches = match CliSnapshotBackend::from_env_or_flag(backend.as_deref())
                .map_err(anyhow::Error::msg)?
            {
                CliSnapshotBackend::Disk => list_remote_branches(&repo)?,
                CliSnapshotBackend::Memory => list_remote_branches_api(&repo).await?,
            };
            print_branch_results(&branches);
        }
        Commands::Cache {
            repo,
            repo_positional,
            branch,
            backend,
        } => {
            let repo = resolve_repo(repo, repo_positional)?;
            match CliSnapshotBackend::from_env_or_flag(backend.as_deref())
                .map_err(anyhow::Error::msg)?
            {
                CliSnapshotBackend::Disk => {
                    let repo = open_disk_repo(
                        &repo,
                        branch.as_deref(),
                        CacheAcquisitionMode::ForceInvalidate,
                    )
                    .await?;
                    println!("Cached repository: {}", repo.path().display());
                }
                CliSnapshotBackend::Memory => {
                    let snap = open_memory_snapshot(&repo, branch.as_deref()).await?;
                    print_memory_provenance(snap.provenance());
                    // This process exits after printing the pin. Warming blobs
                    // cannot accelerate a later CLI invocation.
                    println!(
                        "Pinned memory snapshot {}@{}",
                        snap.provenance().repo,
                        snap.provenance().commit_sha
                    );
                }
            }
        }
        Commands::Tree {
            repo,
            branch,
            refresh_cache,
            args,
            long,
            full,
            backend,
        } => {
            let (repo, path) = resolve_repo_and_optional_path(repo, args, &argv)?;
            let path = path
                .as_deref()
                .map(wit_snapshot::normalize_repo_path)
                .filter(|p| !p.is_empty() && p != ".");
            if let Some(path) = path.as_deref() {
                remember_retry_command(&argv, &repo, path);
            }
            match CliSnapshotBackend::from_env_or_flag(backend.as_deref())
                .map_err(anyhow::Error::msg)?
            {
                CliSnapshotBackend::Disk => {
                    let repository =
                        open_disk_repo(&repo, branch.as_deref(), repo_cache_mode(refresh_cache))
                            .await?;
                    let ignore = IgnoreMatcher::new(&ignore_patterns)?;
                    let path = path
                        .as_deref()
                        .map(|p| disk_path(&repository, p, &ignore, true))
                        .transpose()?;
                    let limit = if full { 0 } else { tree_max_lines() };
                    match wit::gitops::ops::tree_overview(
                        &repository,
                        path.as_deref(),
                        &ignore_patterns,
                        limit,
                    )? {
                        Some(overview) => {
                            drop(repository);
                            println!("{}", overview.text);
                            let note = tree_overview_note(
                                &repo,
                                path.as_deref(),
                                branch.as_deref(),
                                &overview,
                                limit,
                            );
                            println!("{note}");
                            eprintln!("{note}");
                        }
                        None => {
                            let tree =
                                collect_tree(&repository, path.as_deref(), long, &ignore_patterns)?;
                            drop(repository);
                            ptree::print_tree(&tree)?;
                        }
                    }
                }
                CliSnapshotBackend::Memory => {
                    let snap = memory
                        .open(&repo, branch.as_deref(), path.as_slice(), true)
                        .await?;
                    let path = match path {
                        Some(path) => Some(
                            memory_path(&snap, &path, &IgnoreMatcher::new(&ignore_patterns)?)
                                .await?,
                        ),
                        None => None,
                    };
                    print_snapshot_tree(
                        snap.as_ref(),
                        path.as_deref(),
                        long,
                        &ignore_patterns,
                        if full { 0 } else { tree_max_lines() },
                    )?;
                }
            }
        }
        Commands::Ls {
            repo,
            branch,
            refresh_cache,
            args,
            long,
            backend,
        } => {
            let (repo, path) = resolve_repo_and_optional_path(repo, args, &argv)?;
            let path = path
                .as_deref()
                .map(wit_snapshot::normalize_repo_path)
                .filter(|p| !p.is_empty() && p != ".");
            if let Some(path) = path.as_deref() {
                remember_retry_command(&argv, &repo, path);
            }
            match CliSnapshotBackend::from_env_or_flag(backend.as_deref())
                .map_err(anyhow::Error::msg)?
            {
                CliSnapshotBackend::Disk => {
                    let repository =
                        open_disk_repo(&repo, branch.as_deref(), repo_cache_mode(refresh_cache))
                            .await?;
                    let ignore = IgnoreMatcher::new(&ignore_patterns)?;
                    let path = path
                        .as_deref()
                        .map(|p| disk_path(&repository, p, &ignore, true))
                        .transpose()?;
                    let entries =
                        list_dir_with_ignore(&repository, path.as_deref(), long, &ignore_patterns)?;
                    drop(repository);
                    print_ls_entries(&entries, long);
                }
                CliSnapshotBackend::Memory => {
                    let pin = memory
                        .browser(
                            &repo,
                            branch.as_deref(),
                            path.as_deref().unwrap_or_default(),
                        )
                        .await?;
                    let snap = pin
                        .listing(path.as_deref().unwrap_or_default(), 1, usize::MAX)
                        .await?;
                    let path = match path {
                        Some(path) => Some(
                            memory_path(&snap, &path, &IgnoreMatcher::new(&ignore_patterns)?)
                                .await?,
                        ),
                        None => None,
                    };
                    let entries = snap
                        .list(path.as_deref())
                        .map_err(|err| anyhow::anyhow!(err))?;
                    let ignore = IgnoreMatcher::new(&ignore_patterns)?;
                    let entries: Vec<_> = entries
                        .into_iter()
                        .filter(|entry| {
                            let full = match path.as_deref() {
                                Some(base) if !base.is_empty() => {
                                    format!("{}/{}", base.trim_end_matches('/'), entry.name)
                                }
                                _ => entry.name.clone(),
                            };
                            !ignore.is_ignored(&full)
                        })
                        .collect();
                    if entries.is_empty() {
                        println!("{}", "Directory is empty or does not exist.".yellow());
                    } else {
                        print_snapshot_ls(&entries, long);
                    }
                }
            }
        }
        Commands::Cat {
            repo,
            branch,
            refresh_cache,
            args,
            ranges,
            traceback,
            format,
            full,
            lines,
            backend,
        } => {
            let limit = if full { 0 } else { cat_max_lines() };
            if traceback {
                anyhow::ensure!(
                    matches!(memory, Memory::Once),
                    "traceback needs its own stdin outside a session"
                );
                anyhow::ensure!(
                    args.len() <= 1,
                    "--traceback takes a repository and no paths"
                );
                let repo = resolve_repo(repo, args.into_iter().next())?;
                let items = cat::traceback(
                    &repo,
                    branch.as_deref(),
                    &ignore_patterns,
                    CliSnapshotBackend::from_env_or_flag(backend.as_deref())?,
                    repo_cache_mode(refresh_cache),
                )
                .await?;
                anyhow::ensure!(
                    limit == 0 || items.iter().map(|s| s.lines.len()).sum::<usize>() <= limit,
                    "traceback excerpts exceed WIT_CAT_MAX_LINES. Pass --full to display both"
                );
                for item in items {
                    println!(
                        "{}:{}-{}  [{}]",
                        item.path,
                        item.start,
                        item.end(),
                        item.label
                    );
                    format.print(item.start, &(item.lines.join("\n") + "\n"), true);
                }
                return Ok(());
            }
            if ranges {
                let batch = cat::Batch::parse(repo, args, &ignore_patterns)?;
                return batch
                    .run(
                        memory,
                        CliSnapshotBackend::from_env_or_flag(backend.as_deref())?,
                        branch.as_deref(),
                        repo_cache_mode(refresh_cache),
                        &format,
                        limit,
                    )
                    .await;
            }
            let (repo, path) = resolve_repo_and_required_path(repo, args)?;
            remember_retry_command(&argv, &repo, &path);
            let content = match CliSnapshotBackend::from_env_or_flag(backend.as_deref())
                .map_err(anyhow::Error::msg)?
            {
                CliSnapshotBackend::Disk => {
                    let repository =
                        open_disk_repo(&repo, branch.as_deref(), repo_cache_mode(refresh_cache))
                            .await?;
                    disk_file(&repository, &path, &ignore_patterns)?
                }
                CliSnapshotBackend::Memory => {
                    // A continuation hint needs the real file length.
                    // A finite range fitting the output budget can stop at its last LF.
                    let through = match lines {
                        Some((first, last)) if limit == 0 || last - first < limit => Some(last),
                        Some(_) => Some(usize::MAX),
                        None if full => Some(usize::MAX),
                        None => None,
                    };
                    memory_file(
                        memory,
                        &repo,
                        branch.as_deref(),
                        &path,
                        &ignore_patterns,
                        through,
                    )
                    .await?
                }
            };

            let offsets = wit_contracts::lines::offsets(content.as_bytes());
            let total_lines = offsets.len() - 1;
            let (first, requested_last) = lines.unwrap_or((1, usize::MAX));
            let (start, stop, last) = wit_contracts::lines::excerpt(total_lines, first, requested_last, limit)
                .ok_or_else(|| anyhow::anyhow!("{path} has {total_lines} lines; --lines starts at {first}. Read the end with `wit tail -n 40 {repo} {path}`"))?;
            format.print(first, &content[offsets[start]..offsets[stop]], false);
            if stop < last {
                let note = cat_truncation_note(
                    &repo,
                    &path,
                    branch.as_deref(),
                    (first, stop),
                    last,
                    total_lines,
                );
                println!("{note}");
                eprintln!("{note}");
            }
        }
        Commands::Rg {
            repo,
            repo_positional,
            paths,
            branch,
            refresh_cache,
            pattern,
            files,
            ignore_case,
            smart_case,
            word_regexp,
            invert_match,
            function_context,
            full_lines,
            pair_tests,
            go_target,
            show_skipped,
            max_count,
            context,
            before_context,
            after_context,
            glob,
            files_with_matches,
            count,
            long_format,
            file_type,
            _line_number: _,
            _no_heading: _,
            heading,
            backend,
        } => {
            // With --files the first positional is the repo (or a path
            // after -r). Shift the remaining positionals back one slot.
            let (pattern, positional, paths) = if files {
                (
                    None,
                    pattern,
                    repo_positional.into_iter().chain(paths).collect(),
                )
            } else {
                (pattern, repo_positional, paths)
            };
            let (repo, paths) = rg_repo_and_paths(repo, positional, paths)?;
            if let Some(path) = paths.first() {
                remember_retry_command(&argv, &repo, path);
            }
            let glob = match (glob, file_type.as_deref().map(rg_type_glob).transpose()?) {
                (glob, None) => glob,
                (None, Some(type_glob)) => Some(type_glob.to_string()),
                (Some(_), Some(_)) => anyhow::bail!("pass either -t/--type or -g/--glob, not both"),
            };
            let mut opts = GrepOptions::new()
                .ignore_case(ignore_case)
                .smart_case(smart_case)
                .word_regexp(word_regexp)
                .invert_match(invert_match)
                .before_context(if context > 0 { context } else { before_context })
                .after_context(if context > 0 { context } else { after_context })
                .glob(glob)
                .paths(paths)
                .ignore(ignore_patterns.clone())
                .files_with_matches(files_with_matches)
                .count(count);
            if go_target.is_some() && file_type.is_some() && opts.glob.as_deref() != Some("*.go") {
                anyhow::bail!("--go-target requires Go files");
            }
            opts.go_target = go_target;
            opts.function_context = function_context;
            opts.full_lines = full_lines;
            let pair = pair_tests
                .then(|| Pair::new(pattern.as_deref().unwrap_or_default()))
                .transpose()
                .map_err(anyhow::Error::msg)?;
            if let Some(max_count) = max_count {
                opts = opts.max_count(max_count);
            }

            let source = match CliSnapshotBackend::from_env_or_flag(backend.as_deref())
                .map_err(anyhow::Error::msg)?
            {
                CliSnapshotBackend::Disk => {
                    let repository =
                        open_disk_repo(&repo, branch.as_deref(), repo_cache_mode(refresh_cache))
                            .await?;
                    ScanSource::Disk(repository)
                }
                CliSnapshotBackend::Memory => {
                    let index_only = files
                        || go_target.is_some()
                        || pair_tests
                        || opts.max_count == Some(0)
                        || !opts.ignore.is_empty()
                        || opts.glob.is_some();
                    let snap = memory
                        .open(&repo, branch.as_deref(), &opts.paths, index_only)
                        .await?;
                    ScanSource::Memory(snap)
                }
            };

            source.resolve_paths(&mut opts.paths, &opts.ignore).await?;
            let Some(pattern) = pattern else {
                let paths: Vec<_> = match &source {
                    ScanSource::Disk(repository) => {
                        wit::gitops::ops::sorted_blob_paths(repository)?
                            .into_iter()
                            .map(|(path, _)| path)
                            .collect()
                    }
                    ScanSource::Memory(snap) => snap
                        .walk_entries()
                        .into_iter()
                        .filter(|entry| entry.kind == EntryKind::File)
                        .map(|entry| entry.path)
                        .collect(),
                };
                drop(source);
                let ignore = IgnoreMatcher::new(&opts.ignore)?;
                let selects = opts.selector()?;
                for path in paths
                    .into_iter()
                    .filter(|path| selects(path) && !ignore.is_ignored(path))
                    .take(opts.max_count.unwrap_or(usize::MAX))
                {
                    println!("{path}");
                }
                return Ok(());
            };

            let mut report = ScanReport::new(show_skipped);
            if let Some(mut pair) = pair {
                let selects = opts.selector()?;
                let accepts = |path: &str| selects(path) && Pair::accepts(path);
                let walk = BlobWalkOptions {
                    ignore: opts.ignore.clone(),
                    max_bytes: ast::MAX_AST_SOURCE_BYTES,
                    ..Default::default()
                };
                let visit = |path: &str, text: &str| {
                    pair.observe(path, "", text);
                    Ok(true)
                };
                match &source {
                    ScanSource::Disk(repo) => {
                        walk_text_blobs_with_report(repo, &walk, accepts, &mut report, visit)?
                    }
                    ScanSource::Memory(snap) => {
                        walk_memory_with_report(
                            snap,
                            &walk,
                            accepts,
                            usize::MAX,
                            &mut report,
                            visit,
                        )
                        .await?;
                    }
                }
                let items = pair.finish();
                if items.is_empty() {
                    eprintln!("note: no matching identifier in supported source files");
                }
                print_snippets(items, full_lines);
                report.warn("--max-count");
                return Ok(());
            }
            let result = match &source {
                ScanSource::Disk(repository) => {
                    grep_repo_with_report(repository, &pattern, &opts, &mut report)?
                }
                ScanSource::Memory(snap) => {
                    grep_memory_with_report(snap, &pattern, &opts, &mut report).await?
                }
            };
            report.warn("--max-count");

            match result {
                GrepResult::Matches(matches) => {
                    drop(source);
                    if matches.is_empty() {
                        return Ok(());
                    }

                    let mut current_file = String::new();
                    let has_context =
                        function_context || before_context > 0 || after_context > 0 || context > 0;

                    for m in matches {
                        if m.path != current_file {
                            if !current_file.is_empty() && (has_context || heading) {
                                println!();
                            }
                            current_file = m.path.clone();
                            if heading {
                                println!("{}", current_file.magenta());
                            }
                        }

                        if m.line_number == 0 {
                            println!("{}", m.content.dimmed());
                            continue;
                        }

                        let line_num = m.line_number.to_string();
                        if heading {
                            let sep = if m.is_context { '-' } else { ':' };
                            println!("{line_num}{sep}{}", m.content);
                        } else if m.is_context {
                            println!(
                                "{}{}{}{} {}",
                                m.path.magenta(),
                                "-".dimmed(),
                                line_num.dimmed(),
                                "-".dimmed(),
                                m.content.dimmed()
                            );
                        } else {
                            println!(
                                "{}{}{}{}{}",
                                m.path.magenta(),
                                ":".cyan(),
                                line_num.green(),
                                ":".cyan(),
                                m.content
                            );
                        }
                    }
                }
                GrepResult::Files(files) => {
                    // Finish all file reads before writing to a downstream
                    // command which might itself open the same branch.
                    let mut lengths = Vec::new();
                    if long_format {
                        for file in &files {
                            let content = match &source {
                                ScanSource::Disk(repository) => read_file(repository, file).ok(),
                                ScanSource::Memory(snap) => {
                                    snap.source_for_lines(file, usize::MAX).await.ok()
                                }
                            };
                            lengths.push(content.map(|text| text.lines().count()));
                        }
                    }
                    drop(source);
                    for (index, file) in files.iter().enumerate() {
                        if let Some(Some(lines)) = lengths.get(index) {
                            println!(
                                "{:>6} ln  {:<40} (~{} tok)",
                                lines,
                                file.magenta(),
                                lines * 5
                            );
                        } else {
                            println!("{}", file.magenta());
                        }
                    }
                }
                GrepResult::Counts(counts) => {
                    drop(source);
                    for (path, count) in counts {
                        println!("{}:{}", path.magenta(), count.to_string().green());
                    }
                }
            }
        }
        Commands::Head {
            repo,
            branch,
            refresh_cache,
            args,
            lines,
            number,
            backend,
        } => {
            let (repo, path) = resolve_repo_and_required_path(repo, args)?;
            remember_retry_command(&argv, &repo, &path);
            let content = match CliSnapshotBackend::from_env_or_flag(backend.as_deref())? {
                CliSnapshotBackend::Disk => {
                    let repository =
                        open_disk_repo(&repo, branch.as_deref(), repo_cache_mode(refresh_cache))
                            .await?;
                    disk_file(&repository, &path, &ignore_patterns)?
                }
                CliSnapshotBackend::Memory => {
                    memory_file(
                        memory,
                        &repo,
                        branch.as_deref(),
                        &path,
                        &ignore_patterns,
                        Some(lines),
                    )
                    .await?
                }
            };
            print!("{}", preview_text(&content, lines, false, None, number));
        }
        Commands::Sed {
            quiet,
            mut refresh_cache,
            expressions,
            files,
            repo,
            branch,
            backend,
            args,
        } => {
            let extracted = extract_sed_inline_flags(args)?;
            let mut effective_ignore_patterns = ignore_patterns.clone();
            effective_ignore_patterns.extend(extracted.ignores);
            refresh_cache = refresh_cache || extracted.refresh_cache;
            anyhow::ensure!(
                !refresh_cache || matches!(memory, Memory::Once),
                "start a new session to refresh"
            );
            let backend = merge_optional_flags("backend", backend, extracted.backend)?;
            let branch = merge_optional_flags("branch", branch, extracted.branch)?;
            let repo = match (repo, extracted.repo) {
                (None, None) => None,
                (Some(a), None) | (None, Some(a)) => Some(a),
                (Some(a), Some(b)) => Some(resolve_repo(Some(a), Some(b))?),
            };

            let (repo, scripts, path) =
                parse_sed_invocation(repo, expressions, files, extracted.args)?;
            let content = match CliSnapshotBackend::from_env_or_flag(backend.as_deref())
                .map_err(anyhow::Error::msg)?
            {
                CliSnapshotBackend::Disk => {
                    let repository =
                        open_disk_repo(&repo, branch.as_deref(), repo_cache_mode(refresh_cache))
                            .await?;
                    disk_file(&repository, &path, &effective_ignore_patterns)?
                }
                CliSnapshotBackend::Memory => {
                    memory_file(
                        memory,
                        &repo,
                        branch.as_deref(),
                        &path,
                        &effective_ignore_patterns,
                        None,
                    )
                    .await?
                }
            };
            let program = sed::parse_script(&scripts)?;
            let output = sed::run(
                &program,
                &content,
                &sed::SedOptions {
                    quiet,
                    allow_file_io: matches!(memory, Memory::Once),
                },
            )?;
            print!("{}", output.output);
            if output.exit_code != 0 {
                std::process::exit(output.exit_code);
            }
        }
        Commands::Tail {
            repo,
            branch,
            refresh_cache,
            args,
            lines,
            from_line,
            number,
            backend,
        } => {
            let (repo, path) = resolve_repo_and_required_path(repo, args)?;
            remember_retry_command(&argv, &repo, &path);
            let content = match CliSnapshotBackend::from_env_or_flag(backend.as_deref())? {
                CliSnapshotBackend::Disk => {
                    let repository =
                        open_disk_repo(&repo, branch.as_deref(), repo_cache_mode(refresh_cache))
                            .await?;
                    disk_file(&repository, &path, &ignore_patterns)?
                }
                CliSnapshotBackend::Memory => {
                    memory_file(
                        memory,
                        &repo,
                        branch.as_deref(),
                        &path,
                        &ignore_patterns,
                        Some(usize::MAX),
                    )
                    .await?
                }
            };
            print!("{}", preview_text(&content, lines, true, from_line, number));
        }
        Commands::CacheRevalidate { repo, branch } => {
            revalidate_github_repo(&repo, cache_branch_selection(branch))?;
        }
        Commands::Ast { command } => run_ast(memory, command, &ignore_patterns, &argv).await?,
        Commands::Skill { command } => match command {
            SkillCommands::Load => {
                use std::io::Write;
                std::io::stdout()
                    .write_all(&wit_contracts::skill::load(SKILL_MD.as_bytes().to_vec()))?;
            }
            SkillCommands::Install { path } => {
                let (directory, name, contents) =
                    wit_contracts::skill::install(SKILL_MD.as_bytes().to_vec());
                let skill_dir = path.join(directory);
                fs::create_dir_all(&skill_dir).map_err(|e| {
                    anyhow::anyhow!(
                        "failed to create skill directory '{}': {}",
                        skill_dir.display(),
                        e
                    )
                })?;
                let skill_path = skill_dir.join(name);
                fs::write(&skill_path, contents).map_err(|e| {
                    anyhow::anyhow!("failed to write '{}': {}", skill_path.display(), e)
                })?;
                eprintln!("Installed wit skill to {}", skill_path.display());
                println!("{}", skill_path.display());
            }
        },
        Commands::Mcp {
            transport: McpTransport::Stdio,
            mode,
        } => wit::mcp::serve_mode(mode).await?,
    }

    Ok(())
}

fn parse_sed_invocation(
    repo_flag: Option<String>,
    expressions: Vec<String>,
    files: Vec<String>,
    args: Vec<String>,
) -> anyhow::Result<(String, Vec<String>, String)> {
    let mut scripts = Vec::new();
    scripts.extend(expressions);

    for file in files {
        let content = fs::read_to_string(&file)
            .map_err(|e| anyhow::anyhow!("failed to read sed script file '{}': {}", file, e))?;
        scripts.push(content);
    }

    let has_ef = !scripts.is_empty();

    let (repo, script_arg, path) = match (repo_flag.as_deref(), has_ef, args.as_slice()) {
        // -r REPO SCRIPT PATH
        (Some(repo), false, [script, path]) => {
            (repo.to_string(), Some(script.to_string()), path.to_string())
        }
        // -r REPO PATH (with -e/-f)
        (Some(repo), true, [path]) => (repo.to_string(), None, path.to_string()),
        // -r REPO REPO SCRIPT PATH / -r REPO REPO PATH
        (Some(repo), false, [pos, script, path]) => (
            resolve_repo(Some(repo.to_string()), Some(pos.to_string()))?,
            Some(script.to_string()),
            path.to_string(),
        ),
        (Some(repo), true, [pos, path]) => (
            resolve_repo(Some(repo.to_string()), Some(pos.to_string()))?,
            None,
            path.to_string(),
        ),
        // SCRIPT REPO PATH
        (None, false, [script, repo, path]) => {
            (repo.to_string(), Some(script.to_string()), path.to_string())
        }
        // REPO PATH (with -e/-f)
        (None, true, [repo, path]) => (repo.to_string(), None, path.to_string()),
        // SCRIPT REPO/PATH
        (None, false, [script, combined]) if split_repo_and_path(combined).is_some() => {
            let (repo, path) = split_repo_and_path(combined).expect("checked above");
            (repo, Some(script.to_string()), path)
        }
        // REPO/PATH (with -e/-f)
        (None, true, [combined]) if split_repo_and_path(combined).is_some() => {
            let (repo, path) = split_repo_and_path(combined).expect("checked above");
            (repo, None, path)
        }
        _ => {
            return Err(anyhow::anyhow!(
                "sed expects [<SCRIPT>] <REPO> <PATH>, or -r <REPO> [<SCRIPT>] <PATH> (use -e/-f for the script)"
            ));
        }
    };

    if let Some(script) = script_arg {
        scripts.push(script);
    }

    if scripts.is_empty() {
        return Err(anyhow::anyhow!(
            "missing sed script (provide SCRIPT or use -e/-f)"
        ));
    }

    Ok((repo, scripts, path))
}

fn merge_optional_flags(
    name: &str,
    clap_value: Option<String>,
    extracted: Option<String>,
) -> anyhow::Result<Option<String>> {
    match (clap_value, extracted) {
        (None, None) => Ok(None),
        (Some(value), None) | (None, Some(value)) => Ok(Some(value)),
        (Some(a), Some(b)) if a == b => Ok(Some(a)),
        (Some(a), Some(b)) => anyhow::bail!("conflicting --{name} values: '{a}' vs '{b}'"),
    }
}

struct SedInlineFlags {
    args: Vec<String>,
    ignores: Vec<String>,
    repo: Option<String>,
    branch: Option<String>,
    backend: Option<String>,
    refresh_cache: bool,
}

/// Pull flags that `allow_hyphen_values` on sed positionals would otherwise swallow.
///
/// Enables trailing forms like:
/// `wit sed -n '1,5p' owner/repo README --backend memory`
fn extract_sed_inline_flags(args: Vec<String>) -> anyhow::Result<SedInlineFlags> {
    let mut remaining_args = Vec::new();
    let mut ignores = Vec::new();
    let mut repo = None;
    let mut branch = None;
    let mut backend = None;
    let mut refresh_cache = false;
    let mut iter = args.into_iter();

    while let Some(arg) = iter.next() {
        if arg == "--ignore" {
            let pattern = iter
                .next()
                .ok_or_else(|| anyhow::anyhow!("--ignore requires a value"))?;
            ignores.push(pattern);
            continue;
        }
        if let Some(pattern) = arg.strip_prefix("--ignore=") {
            if pattern.is_empty() {
                return Err(anyhow::anyhow!("--ignore requires a value"));
            }
            ignores.push(pattern.to_string());
            continue;
        }

        if arg == "--backend" {
            let value = iter
                .next()
                .ok_or_else(|| anyhow::anyhow!("--backend requires a value"))?;
            if backend.is_some() {
                anyhow::bail!("duplicate --backend flag in sed arguments");
            }
            backend = Some(value);
            continue;
        }
        if let Some(value) = arg.strip_prefix("--backend=") {
            if value.is_empty() {
                return Err(anyhow::anyhow!("--backend requires a value"));
            }
            if backend.is_some() {
                anyhow::bail!("duplicate --backend flag in sed arguments");
            }
            backend = Some(value.to_string());
            continue;
        }

        if arg == "-r" || arg == "--repo" {
            let value = iter
                .next()
                .ok_or_else(|| anyhow::anyhow!("{arg} requires a value"))?;
            if repo.is_some() {
                anyhow::bail!("duplicate -r/--repo flag in sed arguments");
            }
            repo = Some(value);
            continue;
        }
        if let Some(value) = arg.strip_prefix("--repo=") {
            if value.is_empty() {
                return Err(anyhow::anyhow!("--repo requires a value"));
            }
            if repo.is_some() {
                anyhow::bail!("duplicate -r/--repo flag in sed arguments");
            }
            repo = Some(value.to_string());
            continue;
        }

        if arg == "--ref" || arg == "--branch" {
            let value = iter
                .next()
                .ok_or_else(|| anyhow::anyhow!("{arg} requires a value"))?;
            if branch.is_some() {
                anyhow::bail!("duplicate --ref/--branch flag in sed arguments");
            }
            branch = Some(value);
            continue;
        }
        if let Some(value) = arg
            .strip_prefix("--ref=")
            .or_else(|| arg.strip_prefix("--branch="))
        {
            if value.is_empty() {
                return Err(anyhow::anyhow!("--ref requires a value"));
            }
            if branch.is_some() {
                anyhow::bail!("duplicate --ref/--branch flag in sed arguments");
            }
            branch = Some(value.to_string());
            continue;
        }

        if arg == "--refresh-cache" {
            refresh_cache = true;
            continue;
        }

        remaining_args.push(arg);
    }

    Ok(SedInlineFlags {
        args: remaining_args,
        ignores,
        repo,
        branch,
        backend,
        refresh_cache,
    })
}

fn print_branch_results(branches: &[BranchMetadata]) {
    println!(
        "{:<30} {:<7} {:<40} {:>5} {:>6} {:<6} {:<20} {:<20} {:<20} AUTHOR",
        "BRANCH",
        "DEFAULT",
        "TIP",
        "AHEAD",
        "BEHIND",
        "MERGED",
        "TIP_TIME",
        "CREATED",
        "CREATED_SOURCE"
    );

    for branch in branches {
        println!(
            "{:<30} {:<7} {:<40} {:>5} {:>6} {:<6} {:<20} {:<20} {:<20} {}",
            branch.name,
            if branch.is_default { "*" } else { "-" },
            branch.tip_sha,
            branch.ahead,
            branch.behind,
            if branch.merged { "yes" } else { "no" },
            branch.tip_time,
            branch.created_time,
            branch.created_source.label(),
            branch.tip_author
        );
    }
}

async fn search(
    pattern: Option<&str>,
    lang: Option<&str>,
    query: Option<&str>,
    limit: usize,
    ignore_patterns: &[String],
) -> anyhow::Result<()> {
    let (repos, metric, incomplete_github) =
        search_run::run_repository_search(pattern, lang, query, limit).await?;

    if incomplete_github {
        eprintln!(
            "{}",
            "warning: GitHub reported incomplete_results (index timeout); the repository list may be truncated."
                .yellow()
        );
    }

    if !ignore_patterns.is_empty() {
        println!(
            "{}",
            "note: search --ignore does not affect repository discovery".dimmed()
        );
        println!();
    }

    wits::print_search_results(&repos, false, false, metric);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::{Command, CommandFactory, error::ErrorKind};

    fn find_subcommand<'a>(command: &'a Command, name: &str) -> &'a Command {
        command
            .find_subcommand(name)
            .unwrap_or_else(|| panic!("expected `{name}` subcommand"))
    }

    fn find_arg<'a>(command: &'a Command, id: &str) -> &'a clap::Arg {
        command
            .get_arguments()
            .find(|arg| arg.get_id().as_str() == id)
            .unwrap_or_else(|| panic!("expected `{id}` arg on `{}`", command.get_name()))
    }

    #[test]
    fn test_cli_command_contract_is_stable() {
        WitCli::command().debug_assert();

        let command = WitCli::command();
        let subcommands: Vec<_> = command
            .get_subcommands()
            .filter(|subcommand| !subcommand.is_hide_set())
            .map(|subcommand| subcommand.get_name())
            .collect();
        assert_eq!(
            subcommands,
            vec![
                "session", "dep", "search", "branches", "cache", "tree", "ls", "cat", "rg", "sed",
                "head", "tail", "ast", "skill", "mcp"
            ]
        );
        assert_eq!(
            find_subcommand(&command, "search")
                .get_visible_aliases()
                .collect::<Vec<_>>(),
            vec!["s"]
        );
        assert_eq!(
            find_subcommand(&command, "cache")
                .get_visible_aliases()
                .collect::<Vec<_>>(),
            vec!["c"]
        );
        assert_eq!(
            find_subcommand(&command, "tree")
                .get_visible_aliases()
                .collect::<Vec<_>>(),
            vec!["t"]
        );
        assert!(
            find_subcommand(&command, "branches")
                .get_visible_aliases()
                .next()
                .is_none(),
            "branches should not add a short alias"
        );

        let skill = find_subcommand(&command, "skill");
        let skill_subcommands: Vec<_> = skill
            .get_subcommands()
            .map(|subcommand| subcommand.get_name())
            .collect();
        assert_eq!(skill_subcommands, vec!["load", "install"]);

        let mcp = find_subcommand(&command, "mcp");
        let transport = find_arg(mcp, "transport");
        assert_eq!(transport.get_long(), Some("transport"));
        assert_eq!(transport.get_default_values(), ["stdio"]);
    }

    #[test]
    fn test_repo_and_skill_flag_contracts_are_stable() {
        let command = WitCli::command();

        for command_name in ["cache", "tree", "ls", "cat", "rg", "sed", "head", "tail"] {
            let subcommand = find_subcommand(&command, command_name);
            let repo = find_arg(subcommand, "repo");
            assert_eq!(repo.get_short(), Some('r'), "{command_name} should keep -r");
            assert_eq!(
                repo.get_long(),
                Some("repo"),
                "{command_name} should keep --repo"
            );
            assert!(
                !repo.is_required_set(),
                "{command_name} should allow positional owner/repo instead of requiring --repo"
            );
        }

        let install = find_subcommand(find_subcommand(&command, "skill"), "install");
        let path = find_arg(install, "path");
        assert_eq!(path.get_short(), None);
        assert_eq!(path.get_long(), Some("path"));
        assert!(
            path.is_required_set(),
            "skill install should require --path"
        );
        assert_eq!(path.get_index(), None);

        let load = find_subcommand(find_subcommand(&command, "skill"), "load");
        assert!(
            !load
                .get_arguments()
                .any(|arg| arg.get_id().as_str() != "help"),
            "skill load should not gain user-facing flags or positionals"
        );
    }

    #[test]
    fn test_global_ignore_parses_for_rg() {
        let cli = WitCli::try_parse_from([
            "wit",
            "rg",
            "needle",
            "-r",
            "owner/repo",
            "--ignore",
            ".git",
            "--ignore",
            "*.png",
        ])
        .expect("rg args should parse");

        assert_eq!(cli.ignore, vec![".git".to_string(), "*.png".to_string()]);
    }

    #[test]
    fn test_global_ignore_parses_for_sed_after_positionals() {
        let cli = WitCli::try_parse_from([
            "wit",
            "sed",
            "-n",
            "--refresh-cache",
            "-r",
            "owner/repo",
            "1,3p",
            "src/lib.rs",
            "--ignore",
            "vendor",
        ])
        .expect("sed args should parse");

        assert!(cli.ignore.is_empty());

        match cli.command {
            Commands::Sed {
                quiet,
                refresh_cache,
                expressions,
                files,
                repo,
                branch,
                backend,
                args,
            } => {
                let extracted =
                    extract_sed_inline_flags(args).expect("inline sed flags should parse");

                assert!(quiet);
                assert!(refresh_cache);
                assert!(expressions.is_empty());
                assert!(files.is_empty());
                assert_eq!(repo, Some("owner/repo".to_string()));
                assert_eq!(branch, None);
                assert_eq!(backend, None);
                assert_eq!(extracted.ignores, vec!["vendor".to_string()]);
                assert_eq!(extracted.args, vec!["1,3p", "src/lib.rs"]);
                let (resolved, scripts, path) =
                    parse_sed_invocation(repo, expressions, files, extracted.args)
                        .expect("sed invocation should resolve");
                assert_eq!(resolved, "owner/repo");
                assert_eq!(scripts, vec!["1,3p".to_string()]);
                assert_eq!(path, "src/lib.rs");
            }
            _ => panic!("expected sed command"),
        }
    }

    #[test]
    fn sed_trailing_backend_and_repo_flags_are_extracted() {
        // Flag-first form still parses via clap.
        let flag_first = WitCli::try_parse_from([
            "wit",
            "sed",
            "--backend",
            "memory",
            "-n",
            "1,5p",
            "octocat/Hello-World",
            "README",
        ])
        .expect("flag-first sed --backend should parse");
        match flag_first.command {
            Commands::Sed {
                backend,
                repo,
                args,
                expressions,
                files,
                ..
            } => {
                assert_eq!(backend.as_deref(), Some("memory"));
                let extracted = extract_sed_inline_flags(args).unwrap();
                let backend = merge_optional_flags("backend", backend, extracted.backend).unwrap();
                assert_eq!(backend.as_deref(), Some("memory"));
                assert_eq!(
                    CliSnapshotBackend::from_env_or_flag(backend.as_deref()).unwrap(),
                    CliSnapshotBackend::Memory
                );
                let (resolved, scripts, path) =
                    parse_sed_invocation(repo, expressions, files, extracted.args).unwrap();
                assert_eq!(resolved, "octocat/Hello-World");
                assert_eq!(scripts, vec!["1,5p".to_string()]);
                assert_eq!(path, "README");
            }
            _ => panic!("expected sed"),
        }

        // Trailing flags are swallowed into positionals by allow_hyphen_values; extract them.
        let trailing = WitCli::try_parse_from([
            "wit",
            "sed",
            "-n",
            "1,5p",
            "octocat/Hello-World",
            "README",
            "--backend",
            "memory",
        ])
        .expect("trailing sed --backend should parse into args");
        match trailing.command {
            Commands::Sed {
                backend,
                repo,
                args,
                expressions,
                files,
                ..
            } => {
                assert_eq!(backend, None, "trailing --backend is not seen by clap");
                assert!(
                    args.iter().any(|a| a == "--backend"),
                    "trailing --backend should land in sed args: {args:?}"
                );
                let extracted = extract_sed_inline_flags(args).unwrap();
                assert_eq!(extracted.backend.as_deref(), Some("memory"));
                let backend = merge_optional_flags("backend", backend, extracted.backend).unwrap();
                assert_eq!(
                    CliSnapshotBackend::from_env_or_flag(backend.as_deref()).unwrap(),
                    CliSnapshotBackend::Memory
                );
                let (resolved, scripts, path) =
                    parse_sed_invocation(repo, expressions, files, extracted.args).unwrap();
                assert_eq!(resolved, "octocat/Hello-World");
                assert_eq!(scripts, vec!["1,5p".to_string()]);
                assert_eq!(path, "README");
            }
            _ => panic!("expected sed"),
        }

        let trailing_repo = WitCli::try_parse_from([
            "wit",
            "sed",
            "-n",
            "1,5p",
            "README",
            "--repo",
            "octocat/Hello-World",
            "--backend",
            "memory",
        ])
        .expect("trailing --repo/--backend should parse");
        match trailing_repo.command {
            Commands::Sed {
                backend,
                repo,
                args,
                expressions,
                files,
                ..
            } => {
                let extracted = extract_sed_inline_flags(args).unwrap();
                let backend = merge_optional_flags("backend", backend, extracted.backend).unwrap();
                let repo = match (repo, extracted.repo) {
                    (None, None) => None,
                    (Some(a), None) | (None, Some(a)) => Some(a),
                    (Some(a), Some(b)) => Some(resolve_repo(Some(a), Some(b)).unwrap()),
                };
                assert_eq!(backend.as_deref(), Some("memory"));
                let (resolved, _, path) =
                    parse_sed_invocation(repo, expressions, files, extracted.args).unwrap();
                assert_eq!(resolved, "octocat/Hello-World");
                assert_eq!(path, "README");
            }
            _ => panic!("expected sed"),
        }
    }

    #[test]
    fn cli_force_cache_invalidation_parses_for_repo_reads() {
        let tree =
            WitCli::try_parse_from(["wit", "tree", "-r", "owner/repo", "--refresh-cache", "src"])
                .expect("tree --refresh-cache should parse");
        match tree.command {
            Commands::Tree {
                refresh_cache,
                args,
                ..
            } => {
                assert!(refresh_cache);
                assert_eq!(args, vec!["src".to_string()]);
                let argv = ["wit", "tree", "-r", "owner/repo", "--refresh-cache", "src"];
                let (repo, path) =
                    resolve_repo_and_optional_path(Some("owner/repo".to_string()), args, &argv)
                        .unwrap();
                assert_eq!(repo, "owner/repo");
                assert_eq!(path, Some("src".to_string()));
            }
            _ => panic!("expected tree command"),
        }

        let cat = WitCli::try_parse_from([
            "wit",
            "cat",
            "-r",
            "owner/repo",
            "--refresh-cache",
            "README.md",
        ])
        .expect("cat --refresh-cache should parse");
        match cat.command {
            Commands::Cat {
                refresh_cache,
                args,
                ..
            } => {
                assert!(refresh_cache);
                assert_eq!(args, vec!["README.md".to_string()]);
                let (repo, path) =
                    resolve_repo_and_required_path(Some("owner/repo".to_string()), args).unwrap();
                assert_eq!(repo, "owner/repo");
                assert_eq!(path, "README.md");
            }
            _ => panic!("expected cat command"),
        }

        let rg =
            WitCli::try_parse_from(["wit", "rg", "needle", "-r", "owner/repo", "--refresh-cache"])
                .expect("rg --refresh-cache should parse");
        match rg.command {
            Commands::Rg {
                refresh_cache,
                pattern,
                ..
            } => {
                assert!(refresh_cache);
                assert_eq!(pattern.as_deref(), Some("needle"));
            }
            _ => panic!("expected rg command"),
        }
    }

    #[test]
    fn cli_branch_flag_parses_and_routes() {
        let command = WitCli::command();
        for command_name in ["cache", "tree", "ls", "cat", "rg", "sed", "head", "tail"] {
            let branch = find_arg(find_subcommand(&command, command_name), "branch");
            assert_eq!(
                branch.get_long(),
                Some("ref"),
                "{command_name} should expose --ref"
            );
            assert!(
                branch
                    .get_long_and_visible_aliases()
                    .is_some_and(|names| names.contains(&"branch")),
                "{command_name} should keep --branch as an alias"
            );
            assert_eq!(
                branch.get_short(),
                None,
                "{command_name} should not add a branch alias"
            );
        }

        let branch = Some("feature/api".to_string());
        let cache = WitCli::try_parse_from([
            "wit",
            "cache",
            "-r",
            "owner/repo",
            "--branch",
            "feature/api",
        ])
        .expect("cache --branch should parse");
        assert!(
            matches!(cache.command, Commands::Cache { branch: parsed, .. } if parsed == branch)
        );

        let tree = WitCli::try_parse_from([
            "wit",
            "tree",
            "-r",
            "owner/repo",
            "--branch",
            "feature/api",
            "src",
        ])
        .expect("tree --branch should parse");
        assert!(matches!(tree.command, Commands::Tree { branch: parsed, .. } if parsed == branch));

        let ls = WitCli::try_parse_from([
            "wit",
            "ls",
            "-r",
            "owner/repo",
            "--branch",
            "feature/api",
            "src",
        ])
        .expect("ls --branch should parse");
        assert!(matches!(ls.command, Commands::Ls { branch: parsed, .. } if parsed == branch));

        let cat = WitCli::try_parse_from([
            "wit",
            "cat",
            "-r",
            "owner/repo",
            "--branch",
            "feature/api",
            "README.md",
        ])
        .expect("cat --branch should parse");
        assert!(matches!(cat.command, Commands::Cat { branch: parsed, .. } if parsed == branch));

        let rg = WitCli::try_parse_from([
            "wit",
            "rg",
            "needle",
            "-r",
            "owner/repo",
            "--branch",
            "feature/api",
        ])
        .expect("rg --branch should parse");
        assert!(matches!(rg.command, Commands::Rg { branch: parsed, .. } if parsed == branch));

        let sed = WitCli::try_parse_from([
            "wit",
            "sed",
            "-r",
            "owner/repo",
            "--branch",
            "feature/api",
            "1p",
            "README.md",
        ])
        .expect("sed --branch should parse");
        assert!(matches!(sed.command, Commands::Sed { branch: parsed, .. } if parsed == branch));

        let head = WitCli::try_parse_from([
            "wit",
            "head",
            "-r",
            "owner/repo",
            "--branch",
            "feature/api",
            "README.md",
        ])
        .expect("head --branch should parse");
        assert!(matches!(head.command, Commands::Head { branch: parsed, .. } if parsed == branch));

        let tail = WitCli::try_parse_from([
            "wit",
            "tail",
            "-r",
            "owner/repo",
            "--branch",
            "feature/api",
            "README.md",
        ])
        .expect("tail --branch should parse");
        assert!(matches!(tail.command, Commands::Tail { branch: parsed, .. } if parsed == branch));

        let source = include_str!("cli.rs");
        assert!(
            source
                .matches("open_disk_repo(&repo, branch.as_deref()")
                .count()
                >= 8,
            "repo-reading handlers should route parsed refs to cache acquisition"
        );
    }

    #[test]
    fn cli_branches_command_parses() {
        let command = WitCli::command();
        let branches = find_subcommand(&command, "branches");
        let repo = find_arg(branches, "repo");
        assert_eq!(repo.get_short(), Some('r'));
        assert_eq!(repo.get_long(), Some("repo"));
        assert!(
            !repo.is_required_set(),
            "branches should allow positional owner/repo"
        );
        assert_eq!(repo.get_index(), None);
        assert!(
            branches.get_visible_aliases().next().is_none(),
            "branches should not have a short alias"
        );

        let parsed = WitCli::try_parse_from(["wit", "branches", "-r", "owner/repo"])
            .expect("branches -r owner/repo should parse");
        assert!(matches!(
            parsed.command,
            Commands::Branches {
                repo: Some(ref value),
                ..
            } if value == "owner/repo"
        ));

        let positional = WitCli::try_parse_from(["wit", "branches", "owner/repo"])
            .expect("branches owner/repo should parse");
        assert!(matches!(
            positional.command,
            Commands::Branches {
                repo_positional: Some(ref value),
                ..
            } if value == "owner/repo"
        ));

        let missing_repo = match WitCli::try_parse_from(["wit", "branches"]) {
            Ok(_) => panic!("branches should require a repository"),
            Err(err) => err,
        };
        assert_eq!(missing_repo.kind(), ErrorKind::MissingRequiredArgument);

        let short_alias = match WitCli::try_parse_from(["wit", "b", "-r", "owner/repo"]) {
            Ok(_) => panic!("branches should not have a short alias"),
            Err(err) => err,
        };
        assert_eq!(short_alias.kind(), ErrorKind::InvalidSubcommand);

        let branch = Some("feature/api".to_string());
        let cat = WitCli::try_parse_from([
            "wit",
            "cat",
            "-r",
            "owner/repo",
            "--branch",
            "feature/api",
            "README.md",
        ])
        .expect("cat --branch should still parse");
        assert!(matches!(cat.command, Commands::Cat { branch: parsed, .. } if parsed == branch));
    }

    #[test]
    fn repo_and_path_can_be_one_argument() {
        assert_eq!(
            split_repo_and_path("owner/repo/src/lib.rs"),
            Some(("owner/repo".to_string(), "src/lib.rs".to_string()))
        );
        assert_eq!(split_repo_and_path("owner/repo"), None);
        assert_eq!(split_repo_and_path("https://github.com/owner/repo"), None);
        assert_eq!(
            resolve_repo_and_required_path(None, vec!["owner/repo/a/b.rs".to_string()]).unwrap(),
            ("owner/repo".to_string(), "a/b.rs".to_string())
        );
        assert_eq!(
            resolve_repo_and_required_path(
                Some("owner/repo".to_string()),
                vec!["owner/repo/a/b.rs".to_string()]
            )
            .unwrap(),
            ("owner/repo".to_string(), "a/b.rs".to_string())
        );
        let argv = ["wit", "tree", "owner/repo/src"];
        assert_eq!(
            resolve_repo_and_optional_path(None, vec!["owner/repo/src".to_string()], &argv)
                .unwrap(),
            ("owner/repo".to_string(), Some("src".to_string()))
        );
        let (repo, scripts, path) = parse_sed_invocation(
            None,
            vec![],
            vec![],
            vec!["5,9p".to_string(), "owner/repo/src/lib.rs".to_string()],
        )
        .unwrap();
        assert_eq!((repo.as_str(), path.as_str()), ("owner/repo", "src/lib.rs"));
        assert_eq!(scripts, vec!["5,9p".to_string()]);
    }

    #[test]
    fn sed_accepts_a_trailing_ref() {
        let extracted = extract_sed_inline_flags(vec![
            "1,2p".to_string(),
            "owner/repo".to_string(),
            "README.md".to_string(),
            "--ref".to_string(),
            "v1.0".to_string(),
        ])
        .unwrap();
        assert_eq!(extracted.branch.as_deref(), Some("v1.0"));
        assert_eq!(extracted.args.len(), 3);
    }

    #[test]
    fn agent_argv_shapes_are_normalized() {
        let os = |v: &[&str]| v.iter().map(std::ffi::OsString::from).collect::<Vec<_>>();
        assert_eq!(
            normalize_agent_argv(os(&["wit", "--ref", "v1", "cat", "o/r", "a"])),
            os(&["wit", "cat", "--ref", "v1", "o/r", "a"])
        );
        assert_eq!(
            normalize_agent_argv(os(&["wit", "--branch=dev", "ls", "o/r"])),
            os(&["wit", "ls", "--branch=dev", "o/r"])
        );
        assert_eq!(
            normalize_agent_argv(os(&["wit", "cat", "o/r", "a"])),
            os(&["wit", "cat", "o/r", "a"])
        );
        assert_eq!(
            normalize_agent_argv(os(&["wit", "--ref", "dev", "ast", "symbols", "o/r"])),
            os(&["wit", "ast", "symbols", "--ref", "dev", "o/r"])
        );
        WitCli::try_parse_from(["wit", "grep", "-n", "x", "o/r"]).unwrap();
    }

    #[test]
    fn source_budget_keeps_only_complete_definitions() {
        let text = format!(
            "fn small() {{}}\nfn huge() {{ /* {} */ }}",
            "λ".repeat(40_000)
        );
        let symbols = ast::symbols(AstLanguage::Rust, &text, &SymbolFilter::default()).unwrap();
        let mut output = SourceOutput::default();
        output.push("a.rs", &text, &symbols);
        assert_eq!(output.text, "a.rs:1-1\nfn small() {}\n");
        assert_eq!(output.omitted.as_deref(), Some("a.rs:2-2\n"));
    }

    #[test]
    fn only_closed_stdout_panics_exit_quietly() {
        assert!(is_closed_stdout_panic(
            "failed printing to stdout: Broken pipe (os error 32)"
        ));
        assert!(!is_closed_stdout_panic(
            "failed printing to stdout: No space left on device"
        ));
        assert!(!is_closed_stdout_panic("index out of bounds"));
    }

    #[test]
    fn rg_positional_paths_follow_the_repo() {
        let owned = |items: &[&str]| {
            items
                .iter()
                .map(|item| item.to_string())
                .collect::<Vec<_>>()
        };
        type Case<'a> = (
            Option<&'a str>,
            Option<&'a str>,
            &'a [&'a str],
            &'a [&'a str],
        );
        let cases: [Case; 6] = [
            (
                None,
                Some("o/r"),
                &["src/lib.rs", "./docs/"],
                &["src/lib.rs", "docs"],
            ),
            (None, Some("o/r/src"), &["tests"], &["src", "tests"]),
            (None, Some("o/r"), &["o/r/src/a/b.rs"], &["src/a/b.rs"]),
            (
                Some("o/r"),
                Some("src/runtime/builder.rs"),
                &[],
                &["src/runtime/builder.rs"],
            ),
            (Some("o/r"), Some("o/r"), &["src"], &["src"]),
            (None, Some("o/r"), &["."], &[]),
        ];
        for (flag, positional, paths, expected) in cases {
            let (repo, resolved) = rg_repo_and_paths(
                flag.map(str::to_string),
                positional.map(str::to_string),
                owned(paths),
            )
            .expect("resolves");
            assert_eq!(repo, "o/r");
            assert_eq!(
                resolved,
                owned(expected),
                "{flag:?} {positional:?} {paths:?}"
            );
        }
        let parsed = WitCli::try_parse_from([
            "wit", "rg", "-n", "fn", "o/r", "src/a.rs", "src/b", "--ref", "v1",
        ])
        .expect("rg with paths parses");
        assert!(
            matches!(parsed.command, Commands::Rg { paths, .. } if paths == ["src/a.rs", "src/b"])
        );
    }

    #[test]
    fn rg_types_map_to_globs() {
        assert_eq!(rg_type_glob("rust").unwrap(), "*.rs");
        assert_eq!(rg_type_glob("Py").unwrap(), "*.py");
        assert!(
            rg_type_glob("cobol")
                .unwrap_err()
                .to_string()
                .contains("-g '*.EXT'")
        );
        WitCli::try_parse_from(["wit", "rg", "-t", "rust", "fn main", "owner/repo"])
            .expect("rg -t should parse");
    }

    #[test]
    fn rg_accepts_ripgrep_line_number_flags() {
        WitCli::try_parse_from(["wit", "rg", "-n", "--no-heading", "fn main", "owner/repo"])
            .expect("rg -n --no-heading should parse");
    }

    #[test]
    fn cli_errors_render_without_backtraces() {
        let err = anyhow::anyhow!("inner cause").context("outer message");
        assert_eq!(
            render_cli_error(&err),
            "Error: outer message\n\nCaused by:\n    inner cause\n"
        );
        assert_eq!(
            render_cli_error(&anyhow::anyhow!("plain")),
            "Error: plain\n"
        );
    }

    #[test]
    fn cat_note_names_the_next_command() {
        let note =
            cat_truncation_note("owner/repo", "src/big.rs", Some("v1"), (1, 500), 1432, 1432);
        assert!(note.contains("printed lines 1-500 of 1432"), "{note}");
        assert!(
            note.contains("`wit cat -n --lines 501-1000 owner/repo src/big.rs --ref v1`"),
            "{note}"
        );
        assert!(note.contains("--full"), "{note}");
        let tail = cat_truncation_note("owner/repo", "a", None, (1, 500), 700, 700);
        assert!(tail.contains("--lines 501-700 owner/repo a`"), "{tail}");
        let ranged = cat_truncation_note("owner/repo", "a", None, (100, 599), 2000, 3000);
        assert!(ranged.contains("printed lines 100-599 of 3000"), "{ranged}");
        assert!(ranged.contains("--lines 600-1099 "), "{ranged}");
    }

    #[test]
    fn retry_commands_quote_and_keep_flags() {
        assert_eq!(shell_quote("--lines"), "--lines");
        assert_eq!(shell_quote("fn main"), "'fn main'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
    }

    #[test]
    fn line_ranges_parse_like_agents_write_them() {
        assert_eq!(parse_line_range("80-140"), Ok((80, 140)));
        assert_eq!(parse_line_range("80,140"), Ok((80, 140)));
        assert_eq!(parse_line_range("80:140"), Ok((80, 140)));
        assert_eq!(parse_line_range("80"), Ok((80, 80)));
        assert_eq!(parse_line_range("80-"), Ok((80, usize::MAX)));
        assert!(parse_line_range("0-5").is_err());
        assert!(parse_line_range("9-5").is_err());
        assert!(parse_line_range("abc").is_err());
    }

    #[test]
    fn cli_cache_help_text_mentions_cache_contract() {
        let command = cli_command();
        let help = find_subcommand(&command, "cache")
            .clone()
            .render_long_help()
            .to_string();

        assert!(help.contains("branch-keyed stale-while-revalidate cache"));
        assert!(help.contains("--ref REF"));
        assert!(help.contains("--refresh-cache"));
        assert!(help.contains("No public TTL/max-age option is exposed."));

        let mut cache = find_subcommand(&command, "cache").clone();
        let cache_help = cache.render_long_help().to_string();
        assert!(cache_help.contains("selected branch"));
        assert!(cache_help.contains("--branch"));
        assert!(cache_help.contains("--refresh-cache"));
    }

    #[test]
    fn cli_branches_help_text() {
        let command = WitCli::command();
        let mut branches = find_subcommand(&command, "branches").clone();
        let help = branches.render_long_help().to_string();
        let help_lower = help.to_ascii_lowercase();

        assert!(help.contains("Usage: wit branches [OPTIONS] [REPO]"));
        assert!(help.contains("default-branch comparison metadata"));
        assert!(help_lower.contains("ahead"));
        assert!(help_lower.contains("behind"));
        assert!(help_lower.contains("merged"));
        assert!(help.contains("first commit unique to the branch"));
        assert!(help.contains("branch tip commit time"));
    }

    #[test]
    fn test_search_parses_github_query_and_limit() {
        let cli = WitCli::try_parse_from([
            "wit",
            "search",
            "-p",
            "ratatui",
            "-l",
            "Rust",
            "-q",
            "stars:>1000 archived:false",
            "--limit",
            "25",
        ])
        .expect("search args should parse");

        match cli.command {
            Commands::Search {
                pattern,
                lang,
                query,
                limit,
                ..
            } => {
                assert_eq!(pattern.as_deref(), Some("ratatui"));
                assert_eq!(lang.as_deref(), Some("Rust"));
                assert_eq!(query.as_deref(), Some("stars:>1000 archived:false"));
                assert_eq!(limit, 25);
            }
            _ => panic!("expected search command"),
        }
    }

    #[test]
    fn test_search_allows_raw_query_without_pattern() {
        let cli = WitCli::try_parse_from([
            "wit",
            "search",
            "-q",
            "stars:>5000 topic:tui",
            "--limit",
            "10",
        ])
        .expect("query-only search args should parse");

        match cli.command {
            Commands::Search {
                pattern,
                lang,
                query,
                limit,
                ..
            } => {
                assert_eq!(pattern, None);
                assert_eq!(lang, None);
                assert_eq!(query.as_deref(), Some("stars:>5000 topic:tui"));
                assert_eq!(limit, 10);
            }
            _ => panic!("expected search command"),
        }
    }

    #[test]
    fn test_search_uses_default_limit_when_omitted() {
        let cli = WitCli::try_parse_from(["wit", "search", "-q", "stars:>5000 topic:tui"])
            .expect("query-only search args should parse");

        match cli.command {
            Commands::Search { limit, .. } => assert_eq!(limit, 10),
            _ => panic!("expected search command"),
        }
    }

    #[test]
    fn test_skill_load_parses() {
        let cli =
            WitCli::try_parse_from(["wit", "skill", "load"]).expect("skill load args should parse");

        match cli.command {
            Commands::Skill {
                command: SkillCommands::Load,
            } => {}
            _ => panic!("expected skill load command"),
        }
    }

    #[test]
    fn test_skill_install_parses_required_path_flag() {
        let cli = WitCli::try_parse_from(["wit", "skill", "install", "--path", "/tmp/skills"])
            .expect("skill install args should parse");

        match cli.command {
            Commands::Skill {
                command: SkillCommands::Install { path },
            } => assert_eq!(path, PathBuf::from("/tmp/skills")),
            _ => panic!("expected skill install command"),
        }
    }

    #[test]
    fn test_skill_requires_subcommand() {
        let err = match WitCli::try_parse_from(["wit", "skill"]) {
            Ok(_) => panic!("skill should require a subcommand"),
            Err(err) => err,
        };

        assert_eq!(
            err.kind(),
            ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
        );
        let rendered = err.to_string();
        assert!(rendered.contains("Usage: wit skill [OPTIONS] <COMMAND>"));
        assert!(rendered.contains("load"));
        assert!(rendered.contains("install"));
    }

    #[test]
    fn test_skill_install_requires_path_flag() {
        let err = match WitCli::try_parse_from(["wit", "skill", "install"]) {
            Ok(_) => panic!("skill install should require --path"),
            Err(err) => err,
        };

        assert_eq!(err.kind(), ErrorKind::MissingRequiredArgument);
        assert!(err.to_string().contains("--path <DIR>"));
    }

    #[test]
    fn test_mcp_stdio_parses() {
        let cli = WitCli::try_parse_from(["wit", "mcp", "--transport", "stdio", "--mode", "code"])
            .expect("mcp stdio args should parse");

        match cli.command {
            Commands::Mcp { transport, mode } => {
                assert_eq!(transport, McpTransport::Stdio);
                assert_eq!(mode, McpMode::Code);
            }
            _ => panic!("expected mcp command"),
        }

        let defaulted = WitCli::try_parse_from(["wit", "mcp"]).expect("mcp should default stdio");
        match defaulted.command {
            Commands::Mcp { transport, mode } => {
                assert_eq!(transport, McpTransport::Stdio);
                assert_eq!(mode, McpMode::Direct);
            }
            _ => panic!("expected mcp command"),
        }

        let error = match WitCli::try_parse_from(["wit", "mcp", "--mode", "unknown"]) {
            Ok(_) => panic!("unknown MCP mode must fail"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), ErrorKind::InvalidValue);
        assert!(error.to_string().contains("possible values: direct, code"));
    }

    #[test]
    fn mcp_help_agrees_on_default_and_experimental_status() {
        let command = WitCli::command();
        let root_help = command.clone().render_long_help().to_string();
        assert!(root_help.contains("direct by default; Code Mode experimental"));

        let mcp_help = find_subcommand(&command, "mcp")
            .clone()
            .render_long_help()
            .to_string();
        assert!(mcp_help.contains("[default: direct]"));
        assert!(mcp_help.contains("recommended for simple calls"));
        assert!(mcp_help.contains("Experimental Code Mode"));
        assert!(mcp_help.contains("one native JavaScript code tool"));
        assert!(mcp_help.contains("--mode <MODE>"));
    }

    #[test]
    fn snapshot_backend_flag_parses_for_repo_reading_commands() {
        let tree =
            WitCli::try_parse_from(["wit", "tree", "-r", "owner/repo", "--backend", "memory"])
                .expect("tree --backend memory should parse");
        assert!(matches!(
            tree.command,
            Commands::Tree {
                backend: Some(ref value),
                ..
            } if value == "memory"
        ));

        let ls = WitCli::try_parse_from(["wit", "ls", "-r", "owner/repo", "--backend", "disk"])
            .expect("ls --backend disk should parse");
        assert!(matches!(
            ls.command,
            Commands::Ls {
                backend: Some(ref value),
                ..
            } if value == "disk"
        ));

        let cat = WitCli::try_parse_from([
            "wit",
            "cat",
            "-r",
            "owner/repo",
            "README.md",
            "--backend",
            "memory",
        ])
        .expect("cat --backend memory should parse");
        assert!(matches!(
            cat.command,
            Commands::Cat {
                backend: Some(ref value),
                ..
            } if value == "memory"
        ));

        let rg = WitCli::try_parse_from([
            "wit",
            "rg",
            "pattern",
            "-r",
            "owner/repo",
            "--backend",
            "memory",
        ])
        .expect("rg --backend memory should parse");
        assert!(matches!(
            rg.command,
            Commands::Rg {
                backend: Some(ref value),
                ..
            } if value == "memory"
        ));

        let sed = WitCli::try_parse_from([
            "wit",
            "sed",
            "-e",
            "s/a/b/",
            "-r",
            "owner/repo",
            "--backend",
            "memory",
            "README.md",
        ])
        .expect("sed --backend memory should parse");
        assert!(matches!(
            sed.command,
            Commands::Sed {
                backend: Some(ref value),
                ..
            } if value == "memory"
        ));

        let head = WitCli::try_parse_from([
            "wit",
            "head",
            "-r",
            "owner/repo",
            "README.md",
            "--backend",
            "memory",
        ])
        .expect("head --backend memory should parse");
        assert!(matches!(
            head.command,
            Commands::Head {
                backend: Some(ref value),
                ..
            } if value == "memory"
        ));

        let tail = WitCli::try_parse_from([
            "wit",
            "tail",
            "-r",
            "owner/repo",
            "README.md",
            "--backend",
            "memory",
        ])
        .expect("tail --backend memory should parse");
        assert!(matches!(
            tail.command,
            Commands::Tail {
                backend: Some(ref value),
                ..
            } if value == "memory"
        ));

        let cache =
            WitCli::try_parse_from(["wit", "cache", "-r", "owner/repo", "--backend", "memory"])
                .expect("cache --backend memory should parse");
        assert!(matches!(
            cache.command,
            Commands::Cache {
                backend: Some(ref value),
                ..
            } if value == "memory"
        ));

        let branches =
            WitCli::try_parse_from(["wit", "branches", "-r", "owner/repo", "--backend", "memory"])
                .expect("branches --backend memory should parse");
        assert!(matches!(
            branches.command,
            Commands::Branches {
                backend: Some(ref value),
                ..
            } if value == "memory"
        ));

        // Backend details moved from the root help to `wit cache --help`.
        let root_help = find_subcommand(&cli_command(), "cache")
            .clone()
            .render_long_help()
            .to_string();
        assert!(root_help.contains("--backend disk|memory"));
        assert!(root_help.contains("WIT_SNAPSHOT_BACKEND=disk|memory"));
        assert!(root_help.contains(
            "repo commands (cache, branches, tree, ls, cat, rg, sed, head, tail, ast) default to the disk backend"
        ));
        assert!(
            !root_help.contains("does not cover") && !root_help.to_lowercase().contains("lacks rg"),
            "help must not claim memory lacks rg/sed/head/tail"
        );
    }

    #[test]
    fn positional_repo_parses_agrees_and_rejects_conflicts() {
        // Positional-only
        let tree = WitCli::try_parse_from(["wit", "tree", "owner/repo", "src"])
            .expect("tree owner/repo src");
        match tree.command {
            Commands::Tree { repo, args, .. } => {
                let argv = ["wit", "tree", "owner/repo", "src"];
                let (resolved, path) = resolve_repo_and_optional_path(repo, args, &argv).unwrap();
                assert_eq!(resolved, "owner/repo");
                assert_eq!(path.as_deref(), Some("src"));
            }
            _ => panic!("expected tree"),
        }

        let cat = WitCli::try_parse_from(["wit", "cat", "owner/repo", "README.md"])
            .expect("cat owner/repo README.md");
        match cat.command {
            Commands::Cat { repo, args, .. } => {
                let (resolved, path) = resolve_repo_and_required_path(repo, args).unwrap();
                assert_eq!(resolved, "owner/repo");
                assert_eq!(path, "README.md");
            }
            _ => panic!("expected cat"),
        }

        let rg =
            WitCli::try_parse_from(["wit", "rg", "TODO", "owner/repo"]).expect("rg positional");
        match rg.command {
            Commands::Rg {
                pattern,
                repo,
                repo_positional,
                ..
            } => {
                assert_eq!(pattern.as_deref(), Some("TODO"));
                assert_eq!(
                    resolve_repo_only(repo, repo_positional).unwrap(),
                    "owner/repo"
                );
            }
            _ => panic!("expected rg"),
        }

        let sed = WitCli::try_parse_from(["wit", "sed", "-n", "1,10p", "owner/repo", "src/lib.rs"])
            .expect("sed positional");
        match sed.command {
            Commands::Sed {
                repo,
                expressions,
                files,
                args,
                ..
            } => {
                let (resolved, scripts, path) =
                    parse_sed_invocation(repo, expressions, files, args).unwrap();
                assert_eq!(resolved, "owner/repo");
                assert_eq!(scripts, vec!["1,10p".to_string()]);
                assert_eq!(path, "src/lib.rs");
            }
            _ => panic!("expected sed"),
        }

        for (label, argv) in [
            ("head", vec!["wit", "head", "owner/repo", "Cargo.toml"]),
            ("tail", vec!["wit", "tail", "owner/repo", "Cargo.toml"]),
            ("ls", vec!["wit", "ls", "owner/repo", "src"]),
            ("branches", vec!["wit", "branches", "owner/repo"]),
            ("cache", vec!["wit", "cache", "owner/repo"]),
        ] {
            WitCli::try_parse_from(argv).unwrap_or_else(|err| panic!("{label} positional: {err}"));
        }

        // Flag-only still works
        WitCli::try_parse_from(["wit", "tree", "-r", "owner/repo", "src"]).unwrap();
        WitCli::try_parse_from(["wit", "cat", "-r", "owner/repo", "README.md"]).unwrap();
        WitCli::try_parse_from(["wit", "rg", "TODO", "-r", "owner/repo"]).unwrap();

        // Both agree
        assert_eq!(
            resolve_repo(
                Some("owner/repo".to_string()),
                Some("owner/repo".to_string())
            )
            .unwrap(),
            "owner/repo"
        );
        let tree_agree =
            WitCli::try_parse_from(["wit", "tree", "-r", "owner/repo", "owner/repo", "src"])
                .unwrap();
        match tree_agree.command {
            Commands::Tree { repo, args, .. } => {
                let argv = ["wit", "tree", "-r", "owner/repo", "owner/repo", "src"];
                let (resolved, path) = resolve_repo_and_optional_path(repo, args, &argv).unwrap();
                assert_eq!(resolved, "owner/repo");
                assert_eq!(path.as_deref(), Some("src"));
            }
            _ => panic!("expected tree"),
        }

        let branches_agree =
            WitCli::try_parse_from(["wit", "branches", "-r", "owner/repo", "owner/repo"]).unwrap();
        match branches_agree.command {
            Commands::Branches {
                repo,
                repo_positional,
                ..
            } => {
                assert_eq!(resolve_repo(repo, repo_positional).unwrap(), "owner/repo");
            }
            _ => panic!("expected branches"),
        }

        // Both disagree
        let err = resolve_repo(
            Some("owner/repo".to_string()),
            Some("other/repo".to_string()),
        )
        .expect_err("disagreeing repos must error");
        assert!(err.to_string().contains("conflicting repository arguments"));

        let tree_disagree_argv = ["wit", "tree", "-r", "owner/repo", "other/repo", "src"];
        let tree_disagree = WitCli::try_parse_from(tree_disagree_argv).unwrap();
        match tree_disagree.command {
            Commands::Tree { repo, args, .. } => {
                let err = resolve_repo_and_optional_path(repo, args, &tree_disagree_argv)
                    .expect_err("tree disagree must error");
                assert!(err.to_string().contains("conflicting repository arguments"));
            }
            _ => panic!("expected tree"),
        }

        // Unambiguous both-disagree: positional repo before -r
        let order_argv = ["wit", "tree", "other/repo", "-r", "octocat/Hello-World"];
        let order_disagree = WitCli::try_parse_from(order_argv).unwrap();
        match order_disagree.command {
            Commands::Tree { repo, args, .. } => {
                let err = resolve_repo_and_optional_path(repo, args, &order_argv)
                    .expect_err("positional-before -r disagree must error");
                assert!(err.to_string().contains("conflicting repository arguments"));
            }
            _ => panic!("expected tree"),
        }

        // Path after -r with a slash must remain a path, not a conflict
        let path_argv = ["wit", "tree", "-r", "owner/repo", "src/widgets"];
        let path_ok = WitCli::try_parse_from(path_argv).unwrap();
        match path_ok.command {
            Commands::Tree { repo, args, .. } => {
                let (resolved, path) =
                    resolve_repo_and_optional_path(repo, args, &path_argv).unwrap();
                assert_eq!(resolved, "owner/repo");
                assert_eq!(path.as_deref(), Some("src/widgets"));
            }
            _ => panic!("expected tree"),
        }

        let branches_disagree =
            WitCli::try_parse_from(["wit", "branches", "-r", "owner/repo", "other/repo"]).unwrap();
        match branches_disagree.command {
            Commands::Branches {
                repo,
                repo_positional,
                ..
            } => {
                let err = resolve_repo(repo, repo_positional).expect_err("branches disagree");
                assert!(err.to_string().contains("conflicting repository arguments"));
            }
            _ => panic!("expected branches"),
        }

        // search stays repo-free
        let search = WitCli::try_parse_from(["wit", "search", "-p", "ratatui", "--limit", "5"])
            .expect("search should not require a repo");
        assert!(matches!(search.command, Commands::Search { .. }));
    }
}
