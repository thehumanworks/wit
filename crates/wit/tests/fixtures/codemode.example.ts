/// <reference path="../../codemode.wit.d.ts" />

async function inspectRepository(): Promise<string> {
  const readHelp = codemode.wit.help("read");
  const astHelp = codemode.wit.help("ast");
  const repositories = await codemode.wit.findRepositories({
    pattern: "ratatuizilla",
    lang: "Rust",
    max_items: 5,
  });

  const refs = await codemode.wit.refs({
    repo: "thehumanworks/wit",
    max_items: 20,
  });

  const opened = await codemode.wit.open({
    repo: "thehumanworks/wit",
    freshness: "allow_stale",
  });

  const dep = await codemode.wit.open({
    repo: "openai/codex",
    dependency: "crossterm",
    from: "codex-rs/Cargo.lock",
  });
  if (dep.dependency) {
    const line: number = dep.dependency.line;
    void line;
    await codemode.wit.list({ snapshot_id: dep.snapshot_id, depth: 1 });
  }

  const listing = await codemode.wit.list({
    snapshot_id: opened.snapshot_id,
    path: "crates/wit/src",
    depth: 2,
    max_bytes: 16_384,
  });

  const search = await codemode.wit.searchCode({
    snapshot_id: opened.snapshot_id,
    queries: ["OperationDescriptor", "dispatch"],
    function_context: true,
    show_skipped: true,
    path_prefix: "crates/wit/src",
    glob: "**/*.rs",
    exclude: ["**/tests/**"],
  });

  const complete: boolean | undefined = search.coverage?.complete;
  const truncated: boolean | undefined = search.items[0]?.function?.truncated;
  const definitions = await codemode.wit.ast({
    snapshot_id: opened.snapshot_id,
    path: "crates/wit/src",
    name: "^OperationDescriptor$",
    mode: "symbols",
  });
  const candidatesOnly: boolean | undefined = definitions.coverage?.candidates_only;
  void candidatesOnly;
  const method = await codemode.wit.ast({
    snapshot_id: opened.snapshot_id,
    path: "crates/wit/src/operation_registry.rs",
    member: "OperationDescriptor::input_schema",
  });
  const declaringType: string | null | undefined = method.items[0]?.parent;
  void declaringType;
  const firstPath: string | undefined = definitions.items[0]?.path ?? search.items[0]?.path ?? listing.items[0]?.path;
  const firstLine: number | undefined = definitions.items[0]?.start_line ?? search.items[0]?.match_line;

  const read = await codemode.wit.read({
    snapshot_id: opened.snapshot_id,
    path: firstPath ?? "README.md",
    start_line: firstLine ?? 1,
    max_lines: 20,
  });

  const context = await codemode.wit.context({
    snapshot_id: opened.snapshot_id,
    queries: ["OperationDescriptor", "dispatch"],
    max_results: 10,
  });

  await codemode.wit.context({
    snapshot_id: "pallets/flask",
    queries: ["TRAP_HTTP_EXCEPTIONS"],
    pair_tests: true,
  });
  await codemode.wit.context({
    snapshot_id: "pallets/click@8.1.7",
    traceback: 'File "src/click/types.py", line 869, in convert',
  });
  const target = await codemode.wit.ast({
    snapshot_id: "golang/go",
    path: "src/os",
    name: "^openFileNolog$",
    go_target: "linux/amd64",
  });
  const unknown: number | undefined = target.coverage?.unknown_build;
  void unknown;
  const repositoryName: string | undefined = repositories.items[0]?.full_name;
  const resolvedRef: string | undefined = refs.items[0]?.resolved_ref;
  const readText: string = read.text;
  const contextScore: number | undefined = context.items[0]?.score;
  return `${complete}:${truncated}:${astHelp.name}:${readHelp.name}:${repositoryName ?? "none"}:${resolvedRef ?? "none"}:${firstPath ?? "none"}:${firstLine ?? 0}:${readText.length}:${contextScore ?? 0}`;
}

void inspectRepository();
