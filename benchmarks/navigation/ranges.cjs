// Compare four individual reads (serial and parallel) with a single batch.
// Use the same build for both, or set WIT_BEFORE to a pre-batch binary.
const assert = require('node:assert/strict');
const { execFile } = require('node:child_process');
const { mkdtempSync, readdirSync, rmdirSync } = require('node:fs');
const { tmpdir } = require('node:os');
const { join } = require('node:path');
const { promisify } = require('node:util');
const { getEncoding } = require('js-tiktoken');
const exec = promisify(execFile);
const encoder = getEncoding('o200k_base');
const tokens = (s) => encoder.encode(s, [], []).length;
const repo = 'pallets/flask';
const rev = '49943b5a94413a530761350f04e896f76e8d620e';
const spans = [
  ['src/flask/app.py', 228, 229],
  ['src/flask/sansio/app.py', 911, 927],
  ['src/flask/app.py', 901, 907],
  ['tests/test_basic.py', 1089, 1097],
];
const selectors = spans.map(([file, a, b]) => file + ':' + a + '-' + b);
const singles = spans.map(([file, a, b]) => [
  'cat',
  '--lines',
  a + '-' + b,
  '--ref',
  rev,
  repo,
  file,
]);
const batch = ['cat', '--ranges', '--ref', rev, repo, ...selectors];
const after = process.env.WIT_AFTER || 'wit';
const before = process.env.WIT_BEFORE || after;

async function main(cache) {
  const env = {
    ...process.env,
    WIT_SNAPSHOT_BACKEND: 'memory',
    WIT_CACHE_DIR: cache,
    NO_COLOR: '1',
  };
  // Independent, pinned source for the grader. Excluded from all timings.
  const contents = new Map();
  for (const [file] of spans) {
    if (contents.has(file)) continue;
    const { stdout } = await exec('gh', [
      'api',
      '-H',
      'Accept: application/vnd.github.raw+json',
      'repos/' + repo + '/contents/' + file + '?ref=' + rev,
    ]);
    contents.set(file, stdout.split(/\r?\n/));
  }
  const expected = spans.map(
    ([file, a, b]) =>
      contents
        .get(file)
        .slice(a - 1, b)
        .join('\n') + '\n',
  );
  const grouped = expected
    .map((body, i) => selectors[i] + '\n' + body)
    .join('');
  const report = { repo, rev, encoding: 'o200k_base', runs: {} };
  const order = ['serial', 'parallel', 'batch'];
  for (let i = 0; i < 7; ++i) {
    for (const mode of order) {
      const commands = mode === 'batch' ? [batch] : singles;
      const binary = mode === 'batch' ? after : before;
      const read = (args) => exec(binary, args, { env, timeout: 60000 });
      const start = performance.now();
      const results = [];
      if (mode === 'parallel')
        results.push(...(await Promise.all(commands.map(read))));
      else for (const cmd of commands) results.push(await read(cmd));
      const ms = Math.round(performance.now() - start);
      assert.deepEqual(
        results.map((r) => r.stdout),
        mode === 'batch' ? [grouped] : expected,
      );
      for (const { stderr } of results) {
        assert.equal(stderr.split('snapshot:').length, 2);
        assert(
          stderr.includes('backend=memory') && stderr.includes('commit=' + rev),
        );
      }
      assert.deepEqual(readdirSync(cache), []);
      const input = commands.reduce(
        (n, args) => n + tokens('wit ' + args.join(' ')),
        0,
      );
      const output = results.reduce(
        (n, r) => n + tokens(r.stdout) + tokens(r.stderr),
        0,
      );
      const row = (report.runs[mode] ??= {
        input,
        output,
        total: input + output,
        ms: [],
      });
      assert.equal(output, row.output);
      row.ms.push(ms);
      console.error(mode, ms + 'ms');
    }
    order.push(order.shift());
  }
  for (const row of Object.values(report.runs)) {
    row.median_ms = [...row.ms].sort((a, b) => a - b)[3];
  }
  process.stdout.write(JSON.stringify(report, null, 2) + '\n');
}
const cache = mkdtempSync(join(tmpdir(), 'wit-ranges-'));
main(cache).finally(() => rmdirSync(cache));
