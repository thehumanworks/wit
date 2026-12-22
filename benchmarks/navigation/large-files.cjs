// Live regression replay. Use a signed-in gh CLI, Git, rg and Node.
// Compare the same immutable blobs on each surface. No repository checkout.
const assert = require('node:assert/strict');
const { before, after, run, output, pinnedBlob, withMcp, replay } = require('./pinned.cjs');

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

// Resolve the path at the exact commit, then verify the reference bytes.
// The same bytes feed a line read and an independent local rg search.
function reference([repo, sha, path, line, query, expected]) {
  const { raw, blob } = pinnedBlob(repo, sha, path);
  const text = raw.toString().split('\n')[line - 1];
  assert(text.includes(expected));
  const hits = output('rg', ['-n', '--', query], raw).toString();
  assert.equal(hits.split('\n')[0], line + ':' + text);
  console.log(repo, raw.length, 'bytes', path + ':' + line, text.trim());
  return { repo, sha, path, line, query, text, blob };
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

function mcp(bin, mode, tasks) {
  return withMcp(bin, mode, async call => {
    let correct = 0;
    for (const { repo, sha, path, line, query, text, blob } of tasks) {
      const snapshot_id = repo + '@' + sha;
      for (const [method, args] of [
        ['searchCode', { snapshot_id, path_prefix: path, queries: [query], context_lines: 0, max_results: 1 }],
        ['read', { snapshot_id, path, start_line: line, end_line: line, format: 'text' }],
      ]) {
        const read = method === 'read';
        const result = await call(method, args);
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
    return correct;
  });
}

async function main() {
  const tasks = inputs.map(reference);
  for (const bin of [before, after]) {
    const results = [cli(bin, tasks), await mcp(bin, 'direct', tasks), await mcp(bin, 'code', tasks)];
    console.log(bin, 'CLI / direct / code, out of', tasks.length * 2, results);
    assert.deepEqual(results, bin === before ? [0, 3, 3] : [8, 8, 8]);
  }
}

replay(main);
