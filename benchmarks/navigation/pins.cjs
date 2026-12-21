// Live replay on public, immutable commits. Requires gh, rg and js-tiktoken.
const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const { mkdtempSync, readdirSync, rmdirSync } = require('node:fs');
const { tmpdir } = require('node:os');
const { join } = require('node:path');
const encoder = require('js-tiktoken').getEncoding('o200k_base');
const tokens = text => encoder.encode(text, [], []).length;
const before = process.env.WIT_BEFORE;
const after = process.env.WIT_AFTER || 'wit';
assert(before, 'Set WIT_BEFORE to Wit v0.1.81');
const cache = mkdtempSync(join(tmpdir(), 'wit-pins-'));
const env = { ...process.env, NO_COLOR: '1', WIT_CACHE_DIR: cache, WIT_SNAPSHOT_BACKEND: 'memory' };
const quote = arg => /^[\w./-]+$/.test(arg) ? arg : "'" + arg.replaceAll("'", "'\\''") + "'";
const command = (name, args) => [name, ...args].map(quote).join(' ');

function run(bin, args, input = '', optional = false) {
  const { status, stdout, stderr, error } = spawnSync(bin, args, {
    input, env, encoding: 'utf8', maxBuffer: 4 * 1024 * 1024, timeout: 90000,
  });
  if (error) throw error;
  if (!optional) assert.equal(status, 0, stderr);
  return { status, stdout, stderr, command: command([before, after].includes(bin) ? 'wit' : bin, args) };
}

function filtered(repo, path, ref, pattern) {
  const raw = run('gh', ['api', '-H', 'Accept: application/vnd.github.raw+json',
    'repos/' + repo + '/contents/' + path + '?ref=' + ref]);
  const result = run('rg', ['-n', '-A', '2', pattern], raw.stdout);
  result.command = raw.command + ' | ' + result.command;
  result.stderr = raw.stderr + result.stderr;
  return result;
}

function report(label, ...calls) {
  const output = calls.reduce((n,c) => n + tokens(c.stdout) + tokens(c.stderr), 0);
  const total = calls.reduce((n,c) => n + tokens(c.command), output);
  console.log(label, { calls: calls.length, output, total });
}

function dependency() {
  const repo = 'openai/codex';
  const commit = 'ad29dc197acc3e38c27f01969b6826214825e188';
  const lock = 'codex-rs/Cargo.lock';
  const pattern = '^name = "crossterm"$';
  const file = 'src/terminal.rs';
  const ast = ['ast', 'symbols', '--source', '--name', '^enable_raw_mode$'];
  const previous = run(before, ['rg', '-n', '-A', '2', pattern, repo, lock, '--ref', commit]);
  const ghLock = filtered(repo, lock, commit, pattern);
  const pin = /git\+https:\/\/github.com\/([^?#"]+)\?[^#]+#([0-9a-f]{40})"/;
  const [, fork, rev] = previous.stdout.match(pin);
  assert.equal(fork, 'openai-oss-forks/crossterm');
  assert.equal(rev, 'dba8a0c326f197ff20ad2653cbecd736eb8374d0');
  assert.deepEqual(ghLock.stdout.match(pin).slice(1), [fork, rev]);
  const oldRead = run(before, [...ast, fork, file, '--ref', rev]);
  const ghRead = filtered(fork, file, rev, '^pub fn enable_raw_mode');
  const current = run(after, ['dep', 'crossterm', repo, '--ref', commit, '--from', lock, '--', ...ast, file]);
  for (const clue of [commit, lock + ':6704', '0.29.0', fork + '@' + rev]) assert(current.stderr.includes(clue));
  assert.equal(current.stdout, oldRead.stdout);
  assert(current.stdout.includes(file + ':122-124'));
  assert(current.stdout.includes('sys::enable_raw_mode()'));
  assert.equal(ghRead.stdout.replace(/^\d+[:-]/gm, ''), current.stdout.split('\n').slice(1).join('\n'));
  report('v0.1.81', previous, oldRead);
  report('gh + rg', ghLock, ghRead);
  report('dep', current);

  const ambiguous = run(after, ['dep', 'rand', repo, '--ref', commit, '--from', lock], '', true);
  assert.notEqual(ambiguous.status, 0);
  assert.equal(ambiguous.stdout, '');
  for (const version of ['0.8.6', '0.9.3', '0.10.1']) assert(ambiguous.stderr.includes(version));
  const specific = run(after, ['dep', 'rand', repo, '--ref', commit, '--from', 'codex-rs/tui/src/tui.rs']);
  assert(specific.stderr.includes('rand@0.9.3'));
  assert.equal(specific.stdout.trim(), 'rust-random/rand@1aeee9f4c506f9f737c6c37c169ccdc365bfbabf');
  const npm = run(after, ['dep', 'follow-redirects', 'axios/axios', '--ref',
    'ff6f62894640782779f6aeefdc752f02acbed3b4', '--from', 'lib/adapters/http.js', '--',
    'rg', '-n', '^function wrap', 'index.js']);
  assert(npm.stderr.includes('follow-redirects/follow-redirects@0130c9ab9296132408319cf53b5e6bd47c055510'));
  assert(npm.stdout.includes('index.js:522:function wrap'));
}

function roots() {
  for (const [repo, ref] of [
    ['torvalds/linux', '5c47761b404470f779cf524b06adf402d7754fe2'],
    ['llvm/llvm-project', 'a3d24e4a4eb6066c4f3cb0cab31c452994c1c635'],
    ['rust-lang/rust', '520023de9bc5a90231e54237a7d453f9ed5f9a13'],
    ['kubernetes/kubernetes', '5a0d3e2fd9a437f38c0243f8f8c0dc8c726d3086'],
    ['microsoft/vscode', '281d13b6dbb0010824c5a15b782d9f71639e9008'],
    ['react/react', 'b8346a23d1f3d2d9343c87efcae3bd9421cd3047'],
  ]) {
    const tree = JSON.parse(run('gh', ['api', 'repos/' + repo + '/git/trees/' + ref]).stdout);
    assert.equal(tree.truncated, false);
    const expected = links => tree.tree.map(e => e.path + (links && e.mode === '120000'
      ? ' [symlink]' : ({tree:'/', blob:'', commit:' [submodule]'})[e.type])).sort();
    const args = ['ls', repo, '--ref', ref];
    const old = run(before, args, '', true);
    const current = run(after, args);
    for (const result of [old, current]) {
      if (result.status) {
        assert.match(result.stderr, /tree exceeds size limits/);
        continue;
      }
      assert(result.stderr.includes(ref));
      assert.deepEqual(result.stdout.trimEnd().split('\n').sort(), expected(result === current));
    }
    console.log(repo, { before: old.status ? 'too large' : tree.tree.length, after: tree.tree.length });
  }
}

try {
  dependency();
  roots();
  assert.deepEqual(readdirSync(cache), []);
} finally {
  rmdirSync(cache);
}
