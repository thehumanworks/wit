// Live regression replay. Use a signed-in gh CLI, Git, rg and Node.
// Compare the same immutable blobs on each surface. No repository checkout.
const assert = require('node:assert/strict');
const { spawn, spawnSync } = require('node:child_process');
const { mkdtempSync, readdirSync, rmdirSync } = require('node:fs');
const { tmpdir } = require('node:os');
const { join } = require('node:path');
const { createInterface } = require('node:readline');
const { once } = require('node:events');

const before = process.env.WIT_BEFORE;
const after = process.env.WIT_AFTER || 'wit';
assert(before, 'Set WIT_BEFORE to Wit v0.1.83');
const cache = mkdtempSync(join(tmpdir(), 'wit-large-files-'));
const env = { ...process.env, WIT_CACHE_DIR: cache, WIT_CACHE_URL: 'off',
  WIT_SNAPSHOT_BACKEND: 'memory', NO_COLOR: '1' };

const inputs = [
  ['nodejs/node', '191b8584e245a1badb02842c258e7c86a099cfe0',
    'deps/sqlite/sqlite3.c', 470, '^#define SQLITE_VERSION ', '3.55.0'],
  ['github/rest-api-description', 'd839062202969f0d38fbf465c8bf96ce4dfb4ae7',
    'descriptions/api.github.com/api.github.com.json', 80754, 'operationId.*repos/get-content', 'repos/get-content'],
  ['microsoft/TypeScript', 'c63de15a992d37f0d6cec03ac7631872838602cb',
    'src/compiler/checker.ts', 37714, 'function checkCallExpression\\(', 'function checkCallExpression('],
  ['kubernetes/kubernetes', '6554a3ac262b52ce0a369cb8174d03077ce36c17',
    'api/openapi-spec/swagger.json', 10848, '"io.k8s.api.core.v1.PodSpec":', 'io.k8s.api.core.v1.PodSpec'],
];

function run(bin, args, input) {
  const result = spawnSync(bin, args, { input, env, timeout: 90000, maxBuffer: 20 << 20 });
  if (result.error) throw result.error;
  assert.equal(result.signal, null);
  return result;
}

function output(bin, args, input) {
  const result = run(bin, args, input);
  assert.equal(result.status, 0, result.stderr.toString());
  return result.stdout;
}

// Resolve the path at the exact commit, then verify the reference bytes.
// The same bytes feed a line read and an independent local rg search.
function reference([repo, sha, path, line, query, expected]) {
  const meta = JSON.parse(output('gh', ['api', 'repos/' + repo + '/contents/' + path + '?ref=' + sha]));
  const raw = output('gh', ['api', '-H', 'Accept: application/vnd.github.raw+json',
    'repos/' + repo + '/git/blobs/' + meta.sha]);
  assert.equal(raw.length, meta.size);
  assert.equal(output('git', ['hash-object', '--stdin'], raw).toString().trim(), meta.sha);
  const text = raw.toString().split('\n')[line - 1];
  assert(text.includes(expected));
  const hits = output('rg', ['-n', '--', query], raw).toString();
  assert.equal(hits.split('\n')[0], line + ':' + text);
  console.log(repo, raw.length, 'bytes', path + ':' + line, text.trim());
  return { repo, sha, path, line, query, text, blob: meta.sha };
}

function cli(bin, tasks) {
  let correct = 0;
  for (const { repo, sha, path, line, query, text } of tasks) {
    const read = run(bin, ['cat', '--ref', sha, '--lines', String(line), repo, path]);
    const search = run(bin, ['rg', '--ref', sha, '-m', '1', '--', query, repo, path]);
    for (const result of [read, search]) {
      assert(result.stderr.includes(sha));
      if (result.stdout.length === 0) {
        assert.match(result.stderr.toString(), /oversized|blob exceeds size limits/);
        continue;
      }
      assert.equal(result.status, 0);
      const prefix = result === search ? path + ':' + line + ':' : '';
      // cat preserves CRLF. Search and MCP return line text without terminators.
      assert.equal(result.stdout.toString(), prefix + (result === search ? text.replace(/\r$/, '') : text) + '\n');
      correct++;
    }
  }
  return correct;
}

async function mcp(bin, mode, tasks) {
  const child = spawn(bin, ['mcp', '--transport', 'stdio', '--mode', mode],
    { env, stdio: ['pipe', 'pipe', 'inherit'], timeout: 180000 });
  const closed = once(child, 'close');
  const responses = createInterface({ input: child.stdout })[Symbol.asyncIterator]();
  let id = 0;
  async function rpc(method, params, notify = false) {
    child.stdin.write(JSON.stringify({ jsonrpc: '2.0', id: notify ? undefined : ++id, method, params }) + '\n');
    if (notify) return;
    for (;;) {
      const { done, value } = await responses.next();
      assert(!done, 'MCP closed before replying');
      const reply = JSON.parse(value);
      if (reply.id !== id) continue;
      assert(!reply.error, JSON.stringify(reply.error));
      return reply.result;
    }
  }
  let correct = 0;
  try {
    await rpc('initialize', { protocolVersion: '2025-06-18', capabilities: {},
      clientInfo: { name: 'wit-large-files', version: '1' } });
    await rpc('notifications/initialized', {}, true);
    for (const { repo, sha, path, line, query, text, blob } of tasks) {
      const snapshot_id = repo + '@' + sha;
      for (const [method, args] of [
        ['searchCode', { snapshot_id, path_prefix: path, queries: [query], context_lines: 0, max_results: 1 }],
        ['read', { snapshot_id, path, start_line: line, end_line: line, format: 'text' }],
      ]) {
        const read = method === 'read';
        const result = await rpc('tools/call', mode === 'direct'
          ? { name: read ? 'wit_read' : 'wit_search_code', arguments: args }
          : { name: 'code', arguments: { code: 'return await codemode.wit.' + method + '(' + JSON.stringify(args) + ');' } });
        const page = result.structuredContent;
        if (result.isError) {
          assert(read && bin === before);
          assert.match(result.content[0].text, /memory budget exceeded|wit operation failed/);
          continue;
        }
        if (!read && !page.items.length) {
          assert.equal(page.coverage.oversized, 1);
          assert.equal(page.coverage.complete, false);
          continue;
        }
        const item = read ? page : page.items[0];
        assert.deepEqual([item.commit_sha, item.path, item.blob_sha], [sha, path, blob]);
        assert.equal(read ? item.start_line : item.match_line, line);
        assert.equal(read ? item.text : item.lines[0].text, text.replace(/\r$/, ''));
        correct++;
      }
    }
  } finally {
    child.stdin.end();
    const [status] = await closed;
    assert.equal(status, 0);
  }
  return correct;
}

async function main() {
  const tasks = inputs.map(reference);
  for (const bin of [before, after]) {
    const results = [cli(bin, tasks), await mcp(bin, 'direct', tasks), await mcp(bin, 'code', tasks)];
    console.log(bin, 'CLI / direct / code, out of', tasks.length * 2, results);
    assert.deepEqual(results, bin === before ? [0, 3, 3] : [8, 8, 8]);
    assert.deepEqual(readdirSync(cache), []);
  }
}

main().finally(() => rmdirSync(cache));
