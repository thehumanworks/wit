// Same pinned file and method on each surface. See README.md for dependencies.
const assert = require('node:assert/strict');
const encoder = require('js-tiktoken').getEncoding('o200k_base');
const { before, after, run, output, pinnedBlob, withMcp, replay } = require('./pinned.cjs');

const inputs = [
  ['pallets/click', '656c391b60c93f2cb052967f7e9c66a8d678900d', 'src/click/core.py', 'Group.invoke', 2429, 2493],
  ['django/django', '75c356457b9c742933124e6dc2eb7422135c5c30', 'django/forms/fields.py', 'URLField.to_python', 785, 804],
  ['rust-lang/rust', '47a8f579a69d8698076118bb70e11452ce91d6b3', 'library/alloc/src/collections/btree/map.rs', 'IterMut::next', 1837, 1845],
  ['golang/go', '3901409b5d0fb7c85a3e6730a59943cc93b2835c', 'src/net/http/server.go', 'response.Write', 1664, 1666],
  ['openjdk/jdk', '9ad2e63f176364b96a827af80055e7db4b61fc9a', 'src/java.base/share/classes/java/util/HashMap.java', 'KeySet.remove', 994, 996],
  ['python/cpython', 'ebf955df7a89ed0c7968f79faec1de49f61ed7cb', 'Lib/asyncio/locks.py', 'Semaphore.acquire', 386, 426],
  ['microsoft/vscode', 'ac4cbdf48759c7d8c3eb91ffe6bb04316e263c57', 'src/vs/base/common/event.ts', 'Emitter.dispose', 1039, 1070],
];

// Use GitHub's raw Git bytes as the source oracle. For Python, also
// independently recover the owner's exact range via the standard library.
function reference([repo, sha, path, member, first, last]) {
  const { raw, blob } = pinnedBlob(repo, sha, path);
  const [owner, method] = member.split(/\.|::/);
  const range = first + '-' + last;
  const body = raw.toString().split(/\r?\n/).slice(first - 1, last).join('\n') + '\n';
  assert(body.split('\n')[0].includes(method));
  if (path.endsWith('.py')) {
    const check = [
      'import ast, sys',
      'owner, name = sys.argv[1:]',
      'for c in ast.parse(sys.stdin.buffer.read()).body:',
      '    if isinstance(c, ast.ClassDef) and c.name == owner:',
      '        for f in c.body:',
      '            if isinstance(f, (ast.FunctionDef, ast.AsyncFunctionDef)) and f.name == name:',
      '                print(f.lineno, f.end_lineno, sep="-")',
    ].join('\n');
    assert.equal(output('python3', ['-c', check, owner, method], raw).toString().trim(), range);
  }
  return { repo, sha, path, blob, member, owner, method, name: '^' + method + '$',
    first, last, body, source: path + ':' + range + '\n' + body };
}

// The existing filtered workflow can choose correctly, with language-specific
// handling of Go receiver signatures and Rust trait implementations.
function belongs(symbol, { owner, method }) {
  return symbol.name === method && (symbol.parent === owner
    || (symbol.parent || '').includes(' for ' + owner + '<')
    || symbol.signature.includes('*' + owner + ')'));
}

function cli(tasks) {
  const totals = { leaf: 0, member: 0, oldCalls: 0, newCalls: 0 };
  for (const task of tasks) {
    const { repo, sha, path, member, name, first, last, source, body } = task;
    function command(bin, ...args) {
      const result = run(bin, [...args, '--ref', sha, repo, path]);
      assert.equal(result.status, 0, result.stderr.toString());
      assert(result.stderr.includes(sha));
      assert(!result.stderr.includes('incomplete search'));
      return result.stdout.toString();
    }
    const ast = (bin, ...args) => command(bin, 'ast', 'symbols', ...args);
    const leaf = ast(before, '--name', name, '--source');
    assert(leaf.includes(source));
    assert.equal(ast(after, '--name', name, '--source'), leaf);
    assert.equal(ast(before, '--name', member, '--source'), '');

    const index = JSON.parse(ast(before, '--name', name, '--json'));
    const filtered = index[0].symbols.filter(symbol => belongs(symbol, task));
    assert.equal(filtered.length, 1);
    const [{ start_line, end_line }] = filtered;
    assert.deepEqual([start_line, end_line], [first, last]);
    assert.equal(command(before, 'cat', '--lines', start_line + '-' + end_line), body);
    totals.oldCalls += 2;

    const result = ast(after, '--member', member, '--source');
    assert.equal(result, source);
    totals.newCalls++;
    const tokens = text => encoder.encode(text, [], []).length;
    totals.leaf += tokens(leaf);
    totals.member += tokens(result);
    console.log(member, 'stdout tokens', tokens(leaf), '->', tokens(result), 'at', path, first, last);
  }
  console.log('stdout tokens and filtered workflow Wit calls', totals);
  assert(totals.member <= 0.4 * totals.leaf);
}

function mcp(bin, mode, tasks) {
  return withMcp(bin, mode, async call => {
    let items = 0, bytes = 0;
    for (const task of tasks) {
      const { repo, sha, path, blob, name, member, first, last } = task;
      const result = await call('ast', {
        snapshot_id: repo + '@' + sha, path, ...(bin === before ? { name } : { member }),
      });
      assert(!result.isError, JSON.stringify(result.content));
      const page = result.structuredContent;
      assert(page.coverage.complete && !page.has_more);
      const matches = page.items.filter(item => belongs(item, task));
      assert.equal(matches.length, 1);
      const hit = matches[0];
      assert.deepEqual([hit.path, hit.commit_sha, hit.blob_sha, hit.start_line, hit.end_line],
        [path, sha, blob, first, last]);
      items += page.items.length;
      bytes += Buffer.byteLength(JSON.stringify(page));
    }
    return { items, bytes };
  });
}

// GitHub's default-branch index and ranking can change. Report inclusion
// of the intended citation, even when there are multiple matching types.
function unscoped() {
  for (const [repo, sha, path, member, first, last] of inputs) {
    if (repo === 'pallets/click' || repo === 'python/cpython') continue;
    const [owner, method] = member.split(/\.|::/);
    const found = [before, after].map(bin => {
      const filter = bin === before ? ['--name', '^' + method + '$'] : ['--member', member];
      const result = run(bin, ['ast', 'symbols', '--ref', sha, '--json', ...filter, repo]);
      assert(result.stderr.includes(sha));
      if (result.status !== 0) {
        assert.match(result.stderr.toString(), /code search provided no usable paths/);
        return false;
      }
      const files = JSON.parse(result.stdout);
      return files.some(file => file.path === path && file.symbols?.some(item =>
        item.start_line === first && item.end_line === last && belongs(item, { owner, method })));
    });
    console.log(repo, 'target included without path', found);
  }
}

replay(async () => {
  if (process.argv.includes('--unscoped')) return unscoped();
  const tasks = inputs.map(reference);
  cli(tasks);
  for (const mode of ['direct', 'code']) {
    const old = await mcp(before, mode, tasks);
    const current = await mcp(after, mode, tasks);
    console.log(mode, old, '->', current);
    assert.equal(current.items, tasks.length);
    assert(current.bytes <= 0.5 * old.bytes);
  }
});
