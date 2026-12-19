# Verification

## Local commits

Run `nix develop` once per clone. Shell entry installs a small launcher in
the repository's Git hooks directory. It reads `.githooks/pre-commit` from
the index on each commit, including commits made outside the shell. The hook
enters the pinned Nix shell when needed. Git does not install hooks on clone.

Without Nix, `bash scripts/install-hooks.sh` installs the same hook. Supply
the tools for each selected check. Missing commands and failed downloads
block the commit. Changes to the flake or the verification infrastructure
require Nix. The installer leaves other hooks alone and refuses to replace
an existing pre-commit hook or an external hook path.

```bash
python3 scripts/verify.py --plan           # Preview staged checks
git hook run pre-commit                   # Verify the actual index
python3 scripts/verify.py --base HEAD~1 --plan  # Compare two committed trees
nix flake check -L --no-update-lock-file
```

Git passes the proposed index to the hook, including the temporary index
used by `git commit --only`. Both sides of a rename count. The hook exports
the index to a temporary directory, caches builds in `target/wit-checks`, and
clears Git's repository variables before running tests. A change to the
index while checks run aborts the commit. The hook never stashes, stages,
or repairs files. After a failure, fix and stage the relevant files and
retry the commit.

## How the checks are selected

[scripts/verify.py](../scripts/verify.py) combines matching rules. The
selection and hook tests always run. The following are common examples.

| Change | Additional checks |
| --- | --- |
| Wit command implementation | Verus, formatting, clippy, workspace tests and the search guard |
| Standalone `wits` client, binary or test fixtures | Verus, formatting, clippy, client and contract tests |
| Shared `wits` result types or formatter | Verus and the Rust workspace checks, including the `wit search` consumer |
| QuickJS worker | Rust checks, Verus, TypeScript contracts and release containment. CI also builds the worker for six platforms |
| Modeled cache code or CLI defaults | Lean constants and theorem checks, plus tests for the affected component |
| Cache Worker | Lean, Worker tests and deployment checks |
| Snapshot crate or shared contracts | Rust checks, Verus, Wasm, docs smoke, URL API and SDK tests |
| README or agent instructions | Help snapshots and documentation contracts |
| Python SDK | Python tests |
| Lean library | Lean build, constants, forbidden constructs and axiom checks |
| Workspace manifests, Nix, verification code or unknown code | Full suite |

The hook runs deterministic tests, including local Git remotes and mock
HTTP. Live network tests and fixture recorders are excluded from the
mandatory suite. The hook checks Nix formatting and evaluates all systems
when the full suite is selected. `nix flake check` builds `verus`, `lean`,
`tests`, `policy`, the installable package and the development shell.
Proof inputs use Nix filesets so unrelated changes reuse cached results.
The Rust test derivation uses the debug profile required by the worker tests.
Intel macOS uses the last Nixpkgs branch supporting that platform, 26.05.

## GitHub

The CI workflow checks the proposed merge tree against the base SHA for
pull requests and merge queues. It uses the previous SHA for pushes to
`main`. A missing baseline, a manual run or a push to `verify/**` selects
the full suite. The stable `Required verification` check examines the results
of all selected jobs, including the Nix, QuickJS and native platform matrices. A
missing, cancelled, skipped or failed required job blocks success.

A local hook alone can be bypassed. Require `Required verification` from
GitHub Actions on `main` using the [repository ruleset](../.github/verification-ruleset.json).
The JSON records the intended settings. GitHub enforces the rule when a
repository administrator activates it. On a repository without an equivalent
rule, an administrator can apply it once and inspect the effective rules
using the GitHub CLI.

```bash
gh api --method POST repos/{owner}/{repo}/rulesets --input .github/verification-ruleset.json
gh api repos/{owner}/{repo}/rules/branches/main
```

For a direct fast-forward, push the candidate first to `verify/<name>` and wait for that exact commit
to pass. A pull request can use its normal merge checks.

Auto-tagging waits for a verified push to `main`. The generated version
commit has its own SHA, so the release workflow runs the Nix proofs,
workspace tests and policy tests on that tag. Only an exact version bump
of the current tip can advance `main`. A newer push is never overwritten.
Manual release dispatches do not advance `main` by default.

The hook and Nix read the same [Lean inputs](../scripts/lean-inputs.json).
When adding a new suite or a modeled input, update the rules, their
[regression tests](../scripts/test_verify.py), and the relevant
[Nix filesets](../nix/checks.nix).
