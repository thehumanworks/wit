// Live, read-only comparison. See README.md for setup and interpretation.
const { spawn, execFileSync } = require('node:child_process');
const { performance } = require('node:perf_hooks');
const { mkdtempSync, readdirSync, rmdirSync } = require('node:fs');
const { tmpdir } = require('node:os');
const { join } = require('node:path');
const { getEncoding } = require('js-tiktoken');
const assert = require('node:assert/strict');

const tokenizer = getEncoding('o200k_base');
const count = (s) => tokenizer.encode(s, [], []).length;
const rounds = Number(process.argv[2] ?? 7);
assert(
  Number.isSafeInteger(rounds) && rounds > 0 && rounds % 2 === 1,
  'use an odd number of rounds',
);
const cache = mkdtempSync(join(tmpdir(), 'wit-navigation-'));
const env = {
  ...process.env,
  WIT_CACHE_DIR: cache,
  WIT_SNAPSHOT_BACKEND: 'memory',
  NO_COLOR: '1',
};
const binaries = {
  before: process.env.WIT_BEFORE,
  after: process.env.WIT_AFTER || 'wit',
};
assert(binaries.before, 'set WIT_BEFORE to the unpatched wit binary');

const requests = {
  repo: 'psf/requests',
  ref: '76dfda3dbbe33933fa68700320ad889a3b97aa6a',
  names: 'should_strip_auth|get_auth_from_url',
  files: {
    'src/requests/sessions.py': [[154, 184]],
    'src/requests/utils.py': [[1070, 1084]],
  },
};
const click = {
  repo: 'pallets/click',
  ref: '656c391b60c93f2cb052967f7e9c66a8d678900d',
  names: 'make_pass_decorator|find_object|ensure_object',
  files: {
    'src/click/core.py': [
      [755, 765],
      [767, 774],
    ],
    'src/click/decorators.py': [[47, 93]],
  },
};
const chi = {
  repo: 'go-chi/chi',
  ref: '7a71d40988a63728d8a700c0667325ed29fd3933',
};
const raw = (task, path) =>
  `gh api -H 'Accept: application/vnd.github.raw+json' 'repos/${task.repo}/contents/${path}?ref=${task.ref}'`;

// Never interpolate external input into the shell. Only the fixed commands
// below are executed. Binary paths are passed through environment variables.
function run(cmd, variant) {
  const command = cmd.replace(/^wit /, '"$BIN" ');
  return new Promise((resolve, reject) => {
    const child = spawn('bash', ['-o', 'pipefail', '-c', command], {
      env: { ...env, BIN: binaries[variant] || 'wit' },
      timeout: 60000,
    });
    let out = '',
      err = '';
    child.stdout.setEncoding('utf8').on('data', (s) => {
      out += s;
    });
    child.stderr.setEncoding('utf8').on('data', (s) => {
      err += s;
    });
    child.on('error', reject);
    child.on('close', (code) => {
      if (code !== 0)
        return reject(new Error(`${variant} failed (${code}): ${cmd}`));
      resolve({ out, err });
    });
  });
}

async function definitions(task, directory = false) {
  const files = Object.keys(task.files);
  const ref = `--ref ${task.ref} ${task.repo}`;
  // Independently check every source line against pinned GitHub contents.
  const truth = [];
  for (const file of files) {
    const lines = (await run(raw(task, file), 'gh')).out.split('\n');
    for (const [a, b] of task.files[file]) {
      const source = lines.slice(a - 1, b);
      assert.equal(source.length, b - a + 1);
      assert.match(source[0], new RegExp(`def (${task.names})[(]`));
      truth.push({ file, a, b, source });
    }
  }
  const scope = directory ? 'src/requests' : files.join(' ');
  // gh gets the correct files even on the directory trial. The directory
  // listing is a separate, serial discovery round, as in the agent run.
  const gh = [
    `for file in ${files.join(' ')}; do
gh api -H 'Accept: application/vnd.github.raw+json' "repos/${task.repo}/contents/$file?ref=${task.ref}" | python3 -c 'import ast,sys
s=sys.stdin.read()
for n in ast.walk(ast.parse(s)):
 if isinstance(n,ast.FunctionDef) and n.name in "${task.names}".split("|"):
  print(f"{sys.argv[1]}:{n.lineno}-{n.end_lineno}")
  print(*s.splitlines()[n.lineno-1:n.end_lineno],sep="\\n")' "$file" &
done; wait`,
  ];
  const lookup = `gh api 'repos/${task.repo}/contents/src/requests?ref=${task.ref}' --jq '.[].name'`;
  const path = `wit ast symbols --source --name '^(${task.names})$' ${ref} ${scope}`;
  return {
    commands: {
      gh: directory ? [[lookup], gh] : [gh],
      before: [
        [
          `wit rg -A ${task === requests ? 35 : 46} '^[[:space:]]*def (${task.names})[(]' ${ref} ${scope}`,
        ],
      ],
      after: [[path]],
    },
    check(variant, out) {
      if (variant === 'before') {
        const evidence = new Map();
        for (const line of out.split('\n')) {
          const match = /^(.+?\.py)[:-](\d+)(:|- )(.*)$/.exec(line);
          if (match) evidence.set(match[1] + ':' + match[2], match[4]);
        }
        for (const { file, a, source } of truth)
          source.forEach((line, i) =>
            assert.equal(evidence.get(file + ':' + (a + i)), line),
          );
      } else {
        const blocks = truth.map(({ file, a, b, source }) =>
          [file + ':' + a + '-' + b, ...source, ''].join('\n'),
        );
        for (const block of blocks)
          assert(out.includes(block), 'wrong range or incomplete source');
        if (variant === 'after') assert.equal(out, blocks.join(''));
      }
    },
    ref: task.ref,
  };
}

async function context() {
  const args = `-C 3 'NotFoundHandler|MethodNotAllowedHandler' --ref ${chi.ref} ${chi.repo} mux.go`;
  const expected = (await run(raw(chi, 'mux.go'), 'gh')).out.split('\n');
  const indices = new Set();
  expected.forEach((line, i) => {
    if (/NotFoundHandler|MethodNotAllowedHandler/.test(line))
      for (let j = i - 3; j <= i + 3; j++) indices.add(j);
  });
  return {
    commands: {
      gh: [
        [
          `${raw(chi, 'mux.go')} | rg -n -C 3 'NotFoundHandler|MethodNotAllowedHandler'`,
        ],
      ],
      before: [[`wit rg ${args}`]],
      after: [[`wit rg --heading ${args}`]],
    },
    check(variant, out) {
      const evidence = [];
      for (let line of out.split('\n')) {
        if (variant === 'before')
          line = line
            .replace(/^mux.go[:-](\d+)- /, '$1-')
            .replace(/^mux.go:/, '');
        if (/^\d+[:-]/.test(line)) evidence.push(line);
      }
      assert.deepEqual(
        evidence,
        [...indices].map(
          (i) =>
            i +
            1 +
            (/NotFoundHandler|MethodNotAllowedHandler/.test(expected[i])
              ? ':'
              : '-') +
            expected[i],
        ),
      );
    },
    ref: chi.ref,
  };
}

// An actual directory search. gh reads only the six Rust files returned
// by the listing, with four parallel workers and no path hints.
function generators() {
  const ref = '3e85c6c148fdce38a99ceeb9d2780dc7b03b4a4f';
  const repo = 'BurntSushi/ripgrep',
    path = 'crates/core/flags/complete';
  const search = `wit rg -t rust 'fn generate[(]' --ref ${ref} ${repo} ${path}`;
  const gh = `gh api 'repos/${repo}/contents/${path}?ref=${ref}' --jq '.[] | select(.name | endswith(".rs")) | .path' |
xargs -P4 -n1 bash -o pipefail -c 'gh api -H "Accept: application/vnd.github.raw+json" "repos/${repo}/contents/$1?ref=${ref}" | { grep -nH --label "$1" "fn generate[(]" || test $? = 1; }' _`;
  const expected = [
    'bash.rs:63',
    'fish.rs:13',
    'nushell.rs:27',
    'powershell.rs:43',
    'zsh.rs:21',
  ].map((p) => path + '/' + p + ':pub(crate) fn generate() -> String {');
  return {
    commands: { gh: [[gh]], before: [[search]], after: [[search]] },
    ref,
    check(_, out) {
      assert.deepEqual(out.trim().split('\n').sort(), expected);
    },
  };
}

async function main() {
  const report = {
    rounds,
    encoding: 'o200k_base',
    gh: execFileSync('gh', ['--version'], { encoding: 'utf8' }).split('\n')[0],
    tasks: {},
  };
  for (const [name, task] of Object.entries({
    requests: await definitions(requests, true),
    click: await definitions(click),
    chi: await context(),
    ripgrep: generators(),
  })) {
    const variants = Object.keys(task.commands);
    const rows = (report.tasks[name] = {});
    for (let i = 0; i < rounds; i++) {
      for (const v of variants
        .slice(i % variants.length)
        .concat(variants.slice(0, i % variants.length))) {
        const steps = task.commands[v];
        const outputs = [];
        const start = performance.now();
        for (const group of steps)
          outputs.push(...(await Promise.all(group.map((cmd) => run(cmd, v)))));
        const ms = Math.round(performance.now() - start);
        task.check(v, outputs.map((o) => o.out).join(''));
        if (v !== 'gh')
          assert(outputs.every((o) => o.err.includes('commit=' + task.ref)));
        assert.deepEqual(readdirSync(cache), []);
        const command = steps
          .flat()
          .map(count)
          .reduce((a, b) => a + b, 0);
        const output = outputs.reduce(
          (n, o) => n + count(o.out) + count(o.err),
          0,
        );
        const row = (rows[v] ??= {
          command,
          output,
          total: command + output,
          ms: [],
        });
        assert.equal(row.output, output);
        row.ms.push(ms);
        row.median_ms = [...row.ms].sort((a, b) => a - b)[
          Math.floor(row.ms.length / 2)
        ];
        console.error(name, v, ms, output);
      }
    }
  }
  console.log(JSON.stringify(report, null, 2));
}
main().finally(() => rmdirSync(cache));
