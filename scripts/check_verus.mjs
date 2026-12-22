// Require whole-crate proofs of the executable functions used by Wit. Then
// replace each executable body in a temporary copy with a wrong, well-typed
// implementation. Verus verifies callers modularly, so each bad body must
// independently violate its own contract, even in a single combined run.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { cpSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const [verus, version, work] = process.argv.slice(2);
const root = "crates/wit-contracts";
const source = join(root, "src");
const read = (path) => readFileSync(path, "utf8");

function verify(dir, negative) {
  const args = [
    "--crate-name",
    "wit_contracts",
    "--crate-type",
    "lib",
    "--edition",
    "2024",
    "--no-cheating",
    "--time",
    "--output-json",
    join(dir, "lib.rs"),
  ];
  const result = spawnSync(verus, args, { encoding: "utf8", maxBuffer: 16 * 1024 * 1024 });
  if (result.error) throw result.error;
  try {
    const report = JSON.parse(result.stdout);
    const stats = report["verification-results"];
    assert.equal(report.verus.version, version, `Use Verus ${version} (set VERUS_BIN)`);
    assert.equal(stats["is-verifying-entire-crate"], true);
    assert.equal(stats["encountered-vir-error"], false);
    assert.equal(stats.success, !negative);
    assert.equal(result.status, negative ? 1 : 0);
    const functions = report["times-ms"].smt["smt-run-module-times"].flatMap(
      (module) => module["function-breakdown"],
    );
    if (!negative) {
      assert.equal(stats.errors, 0);
      assert.ok(stats.verified > 0 && functions.every((f) => f.success));
      if (result.stderr) process.stderr.write(result.stderr);
      console.log(`Verus ${version}: ${stats.verified} verified, 0 errors`);
      return new Set(functions.filter((f) => f["mode:"] === "exec").map((f) => f["def-path"]));
    }
    const rejected = new Set(functions.filter((f) => !f.success).map((f) => f["def-path"]));
    assert.equal(stats.errors, rejected.size);
    // One bad body can violate several clauses in the same proof obligation.
    assert.ok(
      (result.stderr.match(/^error: postcondition not satisfied/gm) ?? []).length >= rejected.size,
    );
    assert.doesNotMatch(result.stderr, /^error(?!: (?:postcondition not satisfied|aborting due to))/m);
    return rejected;
  } catch (error) {
    process.stderr.write(result.stderr);
    throw error;
  }
}

const wrong = {
  "navigation::session_read": "true",
  "navigation::complete_tree": "count <= cap",
  "navigation::descend": "directory && level <= depth && seen < limit",
  "navigation::release_matches": "name == actual_name && version == actual_version",
  "navigation::locked_row": "Some(0)",
  "navigation::dependency_pin": "clean",
  "navigation::example": "Some(0)",
  "navigation::frame": "Some((0, total))",
  "navigation::evidence": "(Role::Setting, 0)",
  "navigation::combine": "Some(false)",
  "ast::function_window": "Some((first, last))",
  "ast::follow_export": "true",
  "ast::encloses": "true",
  "ast::fits": "true",
  "ast::keep": "true",
  "ast::member": "declared.is_some() && method == name",
  "ast::hint_identifier": "!name.is_empty()",
  "ast::exhaustive": "scan_complete",
  "ast::prefix": "Some(text.len())",
  "ast::span": "Some((first, end))",
  "ast::uncovered": "Some(first)",
  "cache::admit_blob": "Admission::Store(used)",
  "cache::readable": "true",
  "cache::text_limit": "NAMED_TEXT_BYTES",
  "cache::fits_chunk": "received as u128 <= declared as u128",
  "cache::cache_whole": "received <= budget",
  "lines::advance": "bound",
  "lines::around": "(0, total)",
  "lines::batch": "Ok((Vec::new(), limit))",
  "lines::cat_action": "(true, number)",
  "lines::charge": "Some(remaining)",
  "lines::excerpt": "Some((0, total, total))",
  "lines::head": "total",
  "lines::offsets": "Vec::new()",
  "lines::preview": "Preview { start: 0, stop: bytes.len(), skipped: 0 }",
  "lines::range": "Some((first, last))",
  "lines::chunk": "(bytes.len(), needed)",
  "lines::read_page": "Some((0, total))",
  "lines::tail": "0",
  "mcp::repeat_in_window": "true",
  "mcp::allowed": "true",
  "mcp::budget": "(limit, false)",
  "mcp::charge": "Some(used)",
  "mcp::continuation": "Some(offset)",
  "mcp::merge": "Some(end)",
  "mcp::page": "Action::Emit",
  "mcp::registry": "entries.len() == 8",
  "mcp::resume": "version == 1",
  "mcp::score": "0",
  "mcp::provides": "true",
  "mcp::surface": "Some(Surface::Code)",
  "paths::follow_link": "true",
  "paths::parent": "Some(0)",
  "paths::child": "Some((0, path.len()))",
  "paths::depth": "Some(0)",
  "paths::relative": "Some(0)",
  "paths::tree_depth": "counts.len()",
  "refs::choose": "Choice::Branch",
  "refs::compare": "None",
  "refs::full_sha": "id.len() == 40",
  "refs::lookup": "Lookup::Retry",
  "refs::reuse": "identity",
  "refs::snapshot_id": "String::new()",
  "refs::same_commit": "a.len() == b.len()",
  "rg::complete": "!has_more",
  "rg::excerpt": "Some((0, total, total, total))",
  "rg::windows": "Some(Vec::new())",
  "search::gap": "previous.is_some()",
  "search::page": "Page { take: received, more: false, incomplete: false }",
  "search::plan": "None",
  "search::query": "None",
  "search::show_line": "true",
  "search::snippet_mode": "Some(compact)",
  "sed::read": "Read { print: false, source: None, resume: 0 }",
  "sed::replace": "global",
  "sed::select": "Selection { apply: false, emit_change: false }",
  "skill::install": '("wit", "SKILL.md", source)',
  "skill::load": "source",
};

const verified = verify(source, false);
assert.deepEqual(
  verified,
  new Set(Object.keys(wrong)),
  "Each executable contract needs a negative test",
);
const rows = read(join(root, "README.md"))
  .split("\n")
  .filter((line) => line.startsWith("| `"));
const documented = new Set(
  rows.flatMap((row) => [...row.split("|")[2].matchAll(/`(\w+::\w+)`/g)].map((match) => match[1])),
);
assert.deepEqual(documented, verified, "The command coverage table and verified functions differ");

const probe = join(work, "probe");
cpSync(source, probe, { recursive: true });
for (const [path, replacement] of Object.entries(wrong)) {
  const [module, name] = path.split("::");
  const file = join(probe, `${module}.rs`);
  const code = read(file);
  // Each top-level function body starts and ends with an unindented brace.
  const start = code.indexOf(`\npub fn ${name}(`);
  const open = code.indexOf("\n{\n", start);
  const close = code.indexOf("\n}", open);
  assert.ok(start >= 0 && open > start && close > open, `Missing contract body: ${path}`);
  const signature = code.slice(start, open);
  assert.match(signature, /^\s*ensures\b/m);
  assert.doesNotMatch(signature, /^\s*requires\b/m, "Public contracts must accept all inputs");
  writeFileSync(file, code.slice(0, open + 3) + "    " + replacement + code.slice(close));
}
const rejected = verify(probe, true);
assert.deepEqual(rejected, verified, "A deliberately incorrect implementation survived verification");
console.log(
  `${verified.size} executable functions mapped to ${rows.length} commands and tools. All ${rejected.size} bad implementations rejected.`,
);
