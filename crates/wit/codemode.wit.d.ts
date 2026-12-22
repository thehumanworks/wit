// Generated from Rust operation contracts. Do not edit by hand.

export type AstItem = { blob_sha: string; capture?: string | null; commit_sha: string; depth: number; end_col: number; end_line: number; kind: string; language: string; match_index?: number | null; name: string; parent?: string | null; path: string; pattern_index?: number | null; repo: string; signature: string; snapshot_id: string; start_col: number; start_line: number; unresolved?: string | null };

export type AstMode = "symbols" | "query";

export type BudgetInfo = { remaining_bytes: number; requested_bytes: number; serialized_bytes: number; warning?: string | null };

export type CacheProvenance = { last_checked_at?: number | null; last_error?: string | null; last_updated_at?: number | null; state: string };

export type CompactListFormat = "paths";

export type CompactListPage = { api_version: string; budget: BudgetInfo; commit_sha: string; format: CompactListFormat; has_more: boolean; next_cursor?: string | null; paths: Array<string>; repo: string; returned_items: number; snapshot_id: string };

export type CompactReadLinesFormat = "lines";

export type CompactReadLinesPage = { api_version: string; blob_sha?: string | null; budget: BudgetInfo; commit_sha: string; end_line?: number | null; format: CompactReadLinesFormat; has_more: boolean; lines: Array<SourceLine>; next_cursor?: string | null; path: string; repo: string; returned_lines: number; snapshot_id: string; start_line?: number | null };

export type CompactReadTextFormat = "text";

export type CompactReadTextPage = { api_version: string; blob_sha?: string | null; budget: BudgetInfo; commit_sha: string; end_line?: number | null; format: CompactReadTextFormat; has_more: boolean; next_cursor?: string | null; path: string; repo: string; returned_lines: number; snapshot_id: string; start_line?: number | null; text: string };

export type ContextItem = { blob_sha: string; commit_sha: string; end_line: number; lines: Array<SourceLine>; path: string; queries: Array<string>; ranking_reasons: Array<string>; repo: string; score: number; snapshot_id: string; start_line: number };

export type Coverage = { binary: number; candidates_only?: boolean; complete: boolean; file_limit_reached?: boolean; oversized: number; paths_truncated?: boolean; query_status?: Array<QueryStatus>; skipped_files: number; skipped_paths?: Array<SkippedPath>; unknown_build?: number };

export type Evidence = { consumer: string; line: number; lockfile: string; manifest?: string | null; package: string; source_root?: string | null; version: string };

export type Freshness = "allow_stale" | "require_fresh";

export type FunctionContext = { end_line: number; name: string; start_line: number; truncated: boolean };

export type ListFormat = "structured" | "paths";

export type ListItem = { blob_sha?: string | null; commit_sha: string; kind: string; lines?: number | null; path: string; repo: string; size_bytes?: number | null; snapshot_id: string };

export type QueryStatus = "matched" | "pending" | "no_match" | "unknown";

export type ReadFormat = "structured" | "text" | "lines";

export type ReadLineItem = { blob_sha: string; commit_sha: string; end_line: number; path: string; repo: string; snapshot_id: string; start_line: number; text: string };

export type RefItem = { commit_sha: string; is_default: boolean; kind: string; name: string; repo: string; resolved_ref: string };

export type RepositoryItem = { description?: string | null; full_name: string; html_url?: string | null; language?: string | null; name: string; stars: number };

export type SearchItem = { blob_sha: string; commit_sha: string; end_line: number; function?: FunctionContext | null; lines: Array<SourceLine>; match_line: number; path: string; query: string; repo: string; snapshot_id: string; start_line: number };

export type SkipReason = "oversized" | "binary" | "unknown_build";

export type SkippedPath = { path: string; reason: SkipReason };

export type SnapshotCapabilities = { branches: boolean; full_commit_sha: boolean; pull_request_heads: string; tags: boolean };

export type SourceLine = { line_number: number; text: string };

export type StructuredListPage = { api_version: string; budget: BudgetInfo; has_more: boolean; items: Array<ListItem>; next_cursor?: string | null; rendered_text?: string | null; returned_items: number };

export type StructuredReadPage = { api_version: string; budget: BudgetInfo; has_more: boolean; items: Array<ReadLineItem>; next_cursor?: string | null; rendered_text?: string | null; returned_items: number };

export type FindRepositoriesInput = { cursor?: string | null; include_rendered_text?: boolean; lang?: string | null; max_bytes?: number | null; max_items?: number | null; pattern?: string | null; query?: string | null };

export type FindRepositoriesResult = { api_version: string; budget: BudgetInfo; coverage?: Coverage | null; has_more: boolean; items: Array<RepositoryItem>; next_cursor?: string | null; rendered_text?: string | null; returned_items: number };

export type RefsInput = { cursor?: string | null; include_rendered_text?: boolean; max_bytes?: number | null; max_items?: number | null; ref?: string | null; repo: string };

export type RefsResult = { api_version: string; budget: BudgetInfo; coverage?: Coverage | null; has_more: boolean; items: Array<RefItem>; next_cursor?: string | null; rendered_text?: string | null; returned_items: number };

export type OpenInput = { dependency?: string | null; freshness?: Freshness; from?: string | null; ref?: string | null; repo: string };

export type OpenResult = { api_version: string; cache: CacheProvenance; capabilities: SnapshotCapabilities; commit_sha: string; dependency?: Evidence | null; repo: string; requested_ref: string; resolved_ref: string; snapshot_id: string };

export type ListInput = { cursor?: string | null; depth?: number | null; format?: ListFormat; include_metadata?: boolean; include_rendered_text?: boolean; max_bytes?: number | null; max_items?: number | null; path?: string | null; snapshot_id: string };

export type ListResult = StructuredListPage | CompactListPage;

export type SearchCodeInput = { context_lines?: number | null; cursor?: string | null; exclude?: Array<string>; function_context?: boolean; glob?: string | null; globs?: Array<string>; go_target?: string | null; include_rendered_text?: boolean; max_bytes?: number | null; max_results?: number | null; path_prefix?: string | null; queries: Array<string>; show_skipped?: boolean; snapshot_id: string };

export type SearchCodeResult = { api_version: string; budget: BudgetInfo; coverage?: Coverage | null; has_more: boolean; items: Array<SearchItem>; next_cursor?: string | null; rendered_text?: string | null; returned_items: number };

export type ReadInput = { cursor?: string | null; end_line?: number | null; format?: ReadFormat; include_rendered_text?: boolean; max_bytes?: number | null; max_lines?: number | null; number_lines?: boolean; path: string; snapshot_id: string; start_line?: number | null };

export type ReadResult = StructuredReadPage | CompactReadTextPage | CompactReadLinesPage;

export type AstInput = { cursor?: string | null; exclude?: Array<string>; export?: string | null; globs?: Array<string>; go_target?: string | null; include_rendered_text?: boolean; kinds?: Array<string>; language?: string | null; max_bytes?: number | null; max_files?: number | null; max_items?: number | null; member?: string | null; mode?: AstMode; name?: string | null; path?: string | null; query?: string | null; show_skipped?: boolean; snapshot_id: string };

export type AstResult = { api_version: string; budget: BudgetInfo; coverage?: Coverage | null; has_more: boolean; items: Array<AstItem>; next_cursor?: string | null; rendered_text?: string | null; returned_items: number };

export type ContextInput = { context_lines?: number | null; cursor?: string | null; globs?: Array<string>; include_rendered_text?: boolean; max_bytes?: number | null; max_results?: number | null; pair_tests?: boolean; queries?: Array<string>; show_skipped?: boolean; snapshot_id: string; traceback?: string | null };

export type ContextResult = { api_version: string; budget: BudgetInfo; coverage?: Coverage | null; has_more: boolean; items: Array<ContextItem>; next_cursor?: string | null; rendered_text?: string | null; returned_items: number };

export type WitCodeModeMethod = "findRepositories" | "refs" | "open" | "list" | "searchCode" | "read" | "ast" | "context";

export type WitCodeModeHelpEntry = { name: WitCodeModeMethod; signature: string; description: string; example: string };

export type WitCodeModeHelp = { namespace: "codemode.wit"; methods: Array<WitCodeModeHelpEntry>; limits: { final_result_bytes: number; host_result_bytes: number }; guidance: string };

export interface WitCodeModeApi {
  /** List all methods and signatures, or describe one method without a host call. */
  help(): WitCodeModeHelp;
  help(method: WitCodeModeMethod): WitCodeModeHelpEntry;
  /** Discover GitHub repositories when owner/repo is unknown; for fuzzy names use pattern plus a small max_items (for example { pattern: 'ratatuizilla', max_items: 5 }), then call open */
  findRepositories(arguments: FindRepositoriesInput): Promise<FindRepositoriesResult>;
  /** Discover default branch, branches, and tags, or resolve one ref before opening an immutable snapshot */
  refs(arguments: RefsInput): Promise<RefsResult>;
  /** Pin a repository or its locked Cargo or npm dependency. Reuse snapshot_id for reads at that commit */
  open(arguments: OpenInput): Promise<OpenResult>;
  /** List bounded repository structure from a snapshot with explicit depth; use format: 'paths' for a compact paths-only result */
  list(arguments: ListInput & { format: "paths" }): Promise<CompactListPage>;
  list(arguments: ListInput & { format?: "structured" }): Promise<StructuredListPage>;
  /** Search regexes, first hit per term before repeats. […] marks cuts on long lines. Check coverage before concluding absence. Retry an oversized file alone in path_prefix (up to 16 MiB). */
  searchCode(arguments: SearchCodeInput): Promise<SearchCodeResult>;
  /** Read original lines by one-based inclusive range in files up to 16 MiB. In-repo links cite the destination. */
  read(arguments: ReadInput & { format: "structured" }): Promise<StructuredReadPage>;
  read(arguments: ReadInput & { format: "lines" }): Promise<CompactReadLinesPage>;
  read(arguments: ReadInput & { format?: "text" }): Promise<CompactReadTextPage>;
  /** Find ranges by name regex or exact member (Type.method, direct declarations only), trace a Python export or run a tree-sitter query. Check coverage.candidates_only before inferring absence. */
  ast(arguments: AstInput): Promise<AstResult>;
  /** Rank source snippets across files. Use pair_tests for one identifier and its test, or traceback for Python crash frames. */
  context(arguments: ContextInput): Promise<ContextResult>;
}

export {};

declare global {
  const codemode: {
    readonly wit: WitCodeModeApi;
  };
}
