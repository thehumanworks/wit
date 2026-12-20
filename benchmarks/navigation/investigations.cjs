// Live, scripted checks against immutable public files. The old executable
// is the parent of this change. Count command text and both output streams.
const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const { mkdtempSync, readdirSync, rmdirSync } = require('node:fs');
const { tmpdir } = require('node:os');
const { join } = require('node:path');
const encoder = require('js-tiktoken').getEncoding('o200k_base');
const tokens = text => encoder.encode(text, [], []).length;
const before = process.env.WIT_BEFORE;
const after = process.env.WIT_AFTER || 'wit';
assert(before, 'Set WIT_BEFORE to a binary built from 54c6ce2');
const rev = '49943b5a94413a530761350f04e896f76e8d620e';
const go = '203c30e5a71d9c7be4c271af79364a1120c6c541';
const repo = 'pallets/flask';
const file = 'src/flask/app.py';
const term = 'TRAP_HTTP_EXCEPTIONS';
const pin = ['--ref', rev];
const cache = mkdtempSync(join(tmpdir(), 'wit-investigations-'));
const env = { ...process.env, WIT_SNAPSHOT_BACKEND: 'memory', WIT_CACHE_DIR: cache, NO_COLOR: '1' };
const quote = arg => /^[\w./-]+$/.test(arg) ? arg : "'" + arg.replaceAll("'", "'\\''") + "'";

function run(binary, args, input = '', expectFailure = false) {
  const { status, stdout, stderr, error } = spawnSync(binary, args, {
    env, input, encoding: 'utf8', timeout: 120000,
  });
  if (error) throw error;
  assert.equal(status === 0, !expectFailure, stderr);
  const command = ['wit', ...args].map(quote).join(' ');
  return { stdout, stderr, output: tokens(stdout) + tokens(stderr), command: tokens(command) };
}

function total(...runs) {
  return runs.reduce((n, r) => n + r.command + r.output, 0);
}

function measure() {
  const results = {};
  const find = ['rg', '-n', term, repo, file, ...pin];
  for (const [version, binary] of [['before', before], ['after', after]]) {
    const brief = run(binary, ['-h']);
    const full = run(binary, ['--help']);
    const search = run(binary, find);
    assert(search.stdout.includes(file + ':229:') && search.stdout.includes('False'));
    assert(search.stderr.includes(rev));
    results[version] = {
      brief: brief.output, full: full.output,
      briefThenAnswer: total(brief, search), fullThenAnswer: total(full, search),
    };
    const flags = version === 'before' ? ['--heading', '-A', '7'] : ['--pair-tests'];
    const evidence = run(binary, ['rg', ...flags, term, repo, 'src', 'tests', ...pin]);
    for (const fragment of [
      '"TRAP_HTTP_EXCEPTIONS": False', 'if self.config["TRAP_HTTP_EXCEPTIONS"]',
      'return True', 'app.config["TRAP_HTTP_EXCEPTIONS"] = True',
      'flask.abort(404)', 'pytest.raises(NotFound)', 'client.get("/fail")',
    ]) assert(evidence.stdout.includes(fragment), fragment);
    assert(evidence.stderr.includes(rev));
    results[version].flaskAnswer = total(evidence);
  }

  const reads = [['rg', term, file], ['cat', '--lines', '228-229', file],
    ['ast', 'symbols', '--name', '^Flask$', file], ['cat', '--ranges', file + ':229']];
  const independent = reads.map(args => run(before, [...args.slice(0, -1), repo, args.at(-1), ...pin]));
  const stdin = reads.map(args => args.map(quote).join(' ')).join('\n') + '\n';
  const session = run(after, ['session', '--scope', 'src/flask', repo, ...pin], stdin);
  assert.equal(session.stdout, independent.map(r => r.stdout).join(''));
  assert(session.stderr.includes(rev));
  assert.equal(session.stderr.match(/session: done/g)?.length, reads.length);
  results.independent = total(...independent);
  results.session = total(session) + tokens(stdin);

  // Relevant lines of pallets/click#2742, already supplied by the caller.
  const report = 'click: 8.1.7\n' +
    '  File ".venv/lib/python3.9/site-packages/click/types.py", line 83, in __call__\n' +
    '    return self.convert(value, param, ctx)\n' +
    '  File ".venv/lib/python3.9/site-packages/click/types.py", line 869, in convert\n' +
    '    rv = os.fsdecode(pathlib.Path(rv).resolve())\n' +
    '  File "lib/python3.9/pathlib.py", line 1082, in __new__\n';
  const trace = ['cat', '--traceback', 'pallets/click'];
  const crash = run(after, trace, report);
  assert(crash.stderr.includes('874ca2bc1c30d93a4ac6e36a15ed685eafe89097'));
  assert(crash.stdout.includes('last repo frame, line 869') && crash.stdout.includes('caller, line 83'));
  assert(!crash.stdout.includes('.venv'));
  const mismatch = run(after, [...trace, '--ref', '656c391b60c93f2cb052967f7e9c66a8d678900d'], report, true);
  assert.equal(mismatch.stdout, '');
  assert(mismatch.stderr.includes('uncertain'));
  results.click = { verifiedFrames: 2, wrongRevisionCitations: 0 };

  const symbols = ['ast', 'symbols', '--name', '^openFileNolog$', 'golang/go', 'src/os', '--ref', go];
  const all = run(before, symbols);
  assert.equal(all.stdout.match(/func openFileNolog/g)?.length, 3);
  results.go = { unfiltered: total(all) };
  for (const [target, path, line] of [['linux/amd64', 'file_unix.go', 246], ['windows/amd64', 'file_windows.go', 154]]) {
    const filtered = run(after, [...symbols, '--go-target', target]);
    assert.equal(filtered.stdout.match(/func openFileNolog/g)?.length, 1);
    assert(filtered.stdout.includes('src/os/' + path) && filtered.stdout.includes(line + '-'));
    assert(filtered.stderr.includes(go) && filtered.stderr.includes('unresolved Go build'));
    results.go[target] = total(filtered);
  }
  assert.deepEqual(readdirSync(cache), []);
  console.log(JSON.stringify(results, null, 2));
}

try { measure(); } finally { rmdirSync(cache); }
