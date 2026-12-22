// Live checks against public pinned files, shared by the source and method replays.
const assert = require('node:assert/strict');
const { spawn, spawnSync } = require('node:child_process');
const { mkdtempSync, readdirSync, rmdirSync } = require('node:fs');
const { tmpdir } = require('node:os');
const { join } = require('node:path');
const { createInterface } = require('node:readline');
const { once } = require('node:events');

const before = process.env.WIT_BEFORE;
const after = process.env.WIT_AFTER || 'wit';
assert(before && before !== after, 'Set WIT_BEFORE and WIT_AFTER to different Wit builds');
const cache = mkdtempSync(join(tmpdir(), 'wit-pinned-'));
const env = { ...process.env, WIT_CACHE_DIR: cache, WIT_CACHE_URL: 'off',
  WIT_SNAPSHOT_BACKEND: 'memory', NO_COLOR: '1' };

function run(bin, args, input) {
  const result = spawnSync(bin, args, { input, env, timeout: 90000, maxBuffer: 20 << 20 });
  if (result.error) throw result.error;
  assert.equal(result.signal, null);
  assert.deepEqual(readdirSync(cache), []);
  return result;
}

function output(bin, args, input) {
  const result = run(bin, args, input);
  assert.equal(result.status, 0, result.stderr.toString());
  return result.stdout;
}

function pinnedBlob(repo, sha, path) {
  const meta = JSON.parse(output('gh', ['api', 'repos/' + repo + '/contents/' + path + '?ref=' + sha]));
  const raw = output('gh', ['api', '-H', 'Accept: application/vnd.github.raw+json',
    'repos/' + repo + '/git/blobs/' + meta.sha]);
  assert.equal(raw.length, meta.size);
  assert.equal(output('git', ['hash-object', '--stdin'], raw).toString().trim(), meta.sha);
  return { raw, blob: meta.sha };
}

async function withMcp(bin, mode, test) {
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
  try {
    await rpc('initialize', { protocolVersion: '2025-06-18', capabilities: {},
      clientInfo: { name: 'wit-pinned', version: '1' } });
    await rpc('notifications/initialized', {}, true);
    return await test((method, args) => rpc('tools/call', mode === 'direct'
      ? { name: method === 'searchCode' ? 'wit_search_code' : 'wit_' + method, arguments: args }
      : { name: 'code', arguments: { code: 'return await codemode.wit.' + method + '(' + JSON.stringify(args) + ');' } }));
  } finally {
    child.stdin.end();
    const [status] = await closed;
    assert.equal(status, 0);
    assert.deepEqual(readdirSync(cache), []);
  }
}

async function replay(test) {
  try {
    await test();
  } finally {
    rmdirSync(cache);
  }
}

module.exports = { before, after, run, output, pinnedBlob, withMcp, replay };
