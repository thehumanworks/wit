// Live regression replay. The commits and expected evidence are fixed.
// GitHub code search can change independently, even for a fixed commit.
const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const { mkdtempSync, readdirSync, rmdirSync } = require('node:fs');
const { tmpdir } = require('node:os');
const { join } = require('node:path');
const encoder = require('js-tiktoken').getEncoding('o200k_base');
const before = process.env.WIT_BEFORE;
const after = process.env.WIT_AFTER || 'wit';
assert(before, 'Set WIT_BEFORE to Wit v0.1.82');
const cache = mkdtempSync(join(tmpdir(), 'wit-evidence-'));
const env = { ...process.env, NO_COLOR: '1', WIT_CACHE_DIR: cache,
  WIT_CACHE_URL: 'off', WIT_SNAPSHOT_BACKEND: 'memory' };

function run(bin, args, { input = '', allowFailure = false } = {}) {
  const start = performance.now();
  const { status, stdout, stderr, error } = spawnSync(bin, args, {
    input, env, encoding: 'utf8', maxBuffer: 4 * 1024 * 1024, timeout: 90000,
  });
  const ms = Math.round(performance.now() - start);
  if (error) throw error;
  if (!allowFailure) assert.equal(status, 0, stderr);
  return { status, stdout, stderr, ms };
}

function report(name, ...runs) {
  // stdout and stderr reach the agent separately. Pipes stay local.
  const output = runs.flatMap(run => [run.stdout, run.stderr]);
  console.log(name, {
    calls: runs.length,
    stdoutBytes: runs.reduce((n, run) => n + Buffer.byteLength(run.stdout), 0),
    tokens: output.reduce((n, s) => n + encoder.encode(s, [], []).length, 0),
    ms: runs.reduce((n, run) => n + run.ms, 0),
  });
}

function filtered(repo, ref, path, pattern, only = false) {
  const raw = run('gh', ['api', '-H', 'Accept: application/vnd.github.raw+json',
    'repos/' + repo + '/contents/' + path + '?ref=' + ref]);
  const args = ['-n', '-m', '1', ...(only ? ['-o'] : []), '--', pattern];
  const match = run('rg', args, { input: raw.stdout });
  match.stderr += raw.stderr;
  match.ms += raw.ms;
  return match;
}

function definition(repo, ref, name, path, start, end) {
  console.log(repo, name);
  const args = ['ast', 'symbols', '--ref', ref, '--name', '^' + name + '$', repo];
  const old = run(before, args, { allowFailure: true });
  assert.notEqual(old.status, 0);
  assert.match(old.stderr, /tree exceeds size limits|truncated/i);
  const current = run(after, args);
  assert(current.stderr.includes(ref));
  assert.match(current.stderr, /candidates only.*inconclusive/i);
  assert(current.stdout.includes(path + ' ('));
  assert(current.stdout.includes(start + '-' + end));
  assert(current.stdout.includes(' ' + name + '\n'));
  // A lead on the default branch still needs verification at the pin.
  const hints = run('gh', ['search', 'code', name, '--repo', repo, '--limit', '8',
    '--json', 'path', '--jq', '.[].path']);
  assert(hints.stdout.split('\n').includes(path), 'the live search index changed');
  const scoped = run(before, [...args, path]);
  assert.equal(current.stdout, scoped.stdout);
  report('old (failed)', old);
  report('gh search + scoped old Wit', hints, scoped);
  report('current', current);
}

function link(repo, ref, path, target, line, pattern, text) {
  console.log(repo, path);
  const args = ['rg', '--ref', ref, '--', pattern, repo, path];
  const old = run(before, args);
  assert.equal(old.stdout, '');
  const current = run(after, args);
  const gh = filtered(repo, ref, path, pattern);
  assert(current.stderr.includes(ref));
  assert(current.stderr.includes(path + ' -> ' + target));
  assert(current.stdout.startsWith(target + ':' + line + ':'));
  assert(current.stdout.includes(text));
  assert(current.stdout.startsWith(target + ':' + gh.stdout));
  report('old (false empty)', old);
  report('gh + rg (line only)', gh);
  report('current', current);
}

function longLine(repo, ref, path, line, query, text) {
  console.log(repo, path);
  const args = ['rg', '-m', '1', '--ref', ref, '--', query, repo, path];
  const old = run(before, args);
  const current = run(after, args);
  const full = run(after, ['rg', '--full-lines', ...args.slice(1)]);
  const gh = filtered(repo, ref, path, '.{0,100}' + query + '.{0,100}', true);
  assert.equal(full.stdout, old.stdout);
  assert(current.stderr.includes(ref));
  assert(current.stdout.startsWith(path + ':' + line + ':[…]'));
  assert(current.stdout.includes(text) && old.stdout.includes(text) && gh.stdout.includes(text));
  assert(old.stdout.includes(current.stdout.split('[…]')[1]));
  assert(Buffer.byteLength(current.stdout) < 320);
  report('old', old);
  report('gh + rg -o (line only)', gh);
  report('current', current);
}

try {
  definition('torvalds/linux', '64d0b2eb8742862beb59c400a33fafcf924f1165',
    'tcp_sendmsg_locked', 'net/ipv4/tcp.c', 1122, 1467);
  definition('rust-lang/rust', '47a8f579a69d8698076118bb70e11452ce91d6b3',
    'parse_fn_params', 'compiler/rustc_parse/src/parser/function.rs', 687, 730);
  link('kubernetes/kubernetes', '5a0d3e2fd9a437f38c0243f8f8c0dc8c726d3086',
    'Makefile', 'build/root/Makefile', 192, 'hack/make-rules/test[.]sh', 'hack/make-rules/test.sh');
  link('git/git', 'be38539fbd77a80afb21fa2096ac8d85c762a077',
    'RelNotes', 'Documentation/RelNotes/2.98.0.adoc', 1, 'Git v2.98 Release Notes', 'Git v2.98 Release Notes');
  link('nodejs/node', 'eedb6cb1f821b44853d102f4a759d494b4fa1afc',
    'deps/v8/third_party/ittapi/ittapi-rs/CMakeLists.txt',
    'deps/v8/third_party/ittapi/CMakeLists.txt', 7, 'cmake_minimum_required', 'cmake_minimum_required');
  longLine('twbs/bootstrap', '6e1f75f420f68e1d52733b8e407fc7c3766c9dba',
    'dist/css/bootstrap.min.css', 5, '--bs-backdrop-zindex:', '--bs-backdrop-zindex:1050');
  longLine('select2/select2', '45f2b83ceed5231afa7b3d5b12b58ad335edd82e',
    'dist/js/select2.min.js', 2, 'minimumResultsForSearch', 'minimumResultsForSearch');
  assert.deepEqual(readdirSync(cache), []);
} finally {
  rmdirSync(cache);
}
