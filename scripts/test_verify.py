"""Regression tests for the change policy, CI gate and installed Git hook."""

import json
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

import verify


class Selection(unittest.TestCase):
    def test_independent_edits_stay_small(self):
        self.assertEqual(verify.select(["docs/notes.md"]), ["policy"])
        self.assertEqual(verify.select(["sdk/python/wit_api/client.py"]), ["policy", "python"])
        self.assertEqual(verify.select(["formal/Wit/Basic.lean"]), ["policy", "lean"])
        for path in ("README.md", "AGENTS.md", "scripts/check_cli_help.sh"):
            self.assertEqual(verify.select([path]), ["policy", "help"])

        for path in (
            "crates/wits/src/client.rs",
            "crates/wits/src/bin/main.rs",
            "crates/wits/tests/integration.rs",
        ):
            self.assertEqual(verify.select([path]), ["policy", "verus", "wits"])
        for path in ("crates/wits/src/lib.rs", "crates/wits/src/types.rs"):
            self.assertEqual(verify.select([path]), ["policy", "verus", "rust"])
        for name in [
            "formal/Wit/Basic.lean",
            "sdk/python/tests/example.py",
            "services/wit-cache/src/config.js",
        ]:
            self.assertEqual(verify.ci_plan(verify.select([name]))["required"], ["checks"])

    def test_proof_inputs_and_dependents(self):
        cases = {
            "crates/wit/src/sed.rs": {"verus", "rust"},
            "crates/test_cache.rs": {"verus", "rust"},
            "crates/wit-contracts/src/refs.rs": {"verus", "rust", "lean", "wasm", "url", "docs"},
            "crates/wit/src/cli.rs": {"verus", "rust", "lean"},
            "crates/wit/src/gitops/cloud.rs": {"lean", "cache", "rust", "verus"},
            "crates/wit/src/snapshot/branches.rs": {"lean", "verus", "rust"},
            "crates/wit-snapshot/src/memory.rs": {"lean", "verus", "rust", "wasm"},
            "crates/wit-snapshot/src/memory/browse/locate.rs": {"lean", "verus", "rust", "wasm"},
            "crates/wit-snapshot/src/memory/links.rs": {"lean", "verus", "rust", "wasm"},
            "crates/wit-snapshot/src/symlink.rs": {"lean", "verus", "rust", "wasm"},
            "crates/wits/src/client.rs": {"wits", "verus"},
            "scripts/check_verus.mjs": {"rust", "verus"},
            "scripts/gen_formal_constants.mjs": {"lean"},
            "services/wit-cache/src/keys.js": {"cache", "lean"},
            "services/wit-cache/wrangler.toml": {"cache", "lean"},
            ".github/workflows/cache-worker-deploy.yml": {"cache", "lean"},
            "showcase/url-api/lib/auth.js": {"cache", "deploy", "url", "python", "typescript"},
        }
        for path, expected in cases.items():
            with self.subTest(path=path):
                self.assertLessEqual(expected, set(verify.select([path])))
        self.assertTrue(set(verify.RULES) <= verify.CHECKS.keys())

    def test_unknown_code_and_shared_inputs_fail_closed(self):
        for path in [
            "Cargo.lock",
            "crates/wits/Cargo.toml",
            "tools/new.rs",
            "crates/wits/src/new.rs",
            "flake.lock",
            ".githooks/pre-commit",
            "scripts/verify.py",
            ".github/workflows/ci.yml",
        ]:
            self.assertEqual(
                verify.select([path]),
                [name for name in verify.CHECKS if name not in {"help", "wits"}],
                path,
            )
        self.assertEqual(
            verify.select(verify.changes("0" * 40)),
            [name for name in verify.CHECKS if name not in {"help", "wits"}],
        )

    def test_paths_are_nul_delimited_and_suites_are_deduplicated(self):
        paths = verify.decode(b"docs/a\nb.md\0formal/a b.lean\0formal/c.lean\0sdk/python/x.py\0")
        self.assertEqual(verify.select(paths), ["policy", "lean", "python"])

    def test_no_workflow_uses_the_retired_macos_runner(self):
        # This covers every workflow, even when packaging is irrelevant.
        for workflow in Path(".github/workflows").glob("*.y*ml"):
            self.assertNotIn("macos-14", workflow.read_text(), str(workflow))

    def test_worker_release_builds_and_containment_are_required(self):
        worker = Path(".github/workflows/quickjs-spike.yml").read_text()
        ci = Path(".github/workflows/ci.yml").read_text()
        self.assertIn("  workflow_call:", worker)
        self.assertIn("uses: ./.github/workflows/quickjs-spike.yml", ci)
        for command in verify.CHECKS["quickjs"]:
            self.assertIn(" ".join(command), worker)
        for path in (
            "crates/wit-quickjs-spike/src/lib.rs",
            "Cargo.lock",
            ".github/workflows/quickjs-spike.yml",
        ):
            plan = verify.ci_plan(verify.select([path]))
            self.assertIn("quickjs-platforms", plan["required"])
            self.assertNotIn("quickjs", plan["checks"])
        self.assertNotIn(
            "quickjs-platforms", verify.ci_plan(verify.select(["sdk/python/test.py"]))["required"]
        )

    def test_github_requires_the_same_status_for_source_and_version_commits(self):
        rules = json.loads(Path(".github/verification-ruleset.json").read_text())
        self.assertEqual(rules["enforcement"], "active")
        self.assertEqual(rules["bypass_actors"], [])
        self.assertEqual(rules["conditions"]["ref_name"], {"include": ["refs/heads/main"], "exclude": []})
        (check,) = rules["rules"][0]["parameters"]["required_status_checks"]
        self.assertEqual(check["integration_id"], 15368)  # GitHub Actions
        for workflow in ["ci", "release"]:
            text = Path(f".github/workflows/{workflow}.yml").read_text()
            self.assertIn(f"  verification:\n    name: {check['context']}\n", text)
        ci = Path(".github/workflows/ci.yml").read_text()
        gate = ci.split("  verification:\n", 1)[1].split("    runs-on:", 1)[0]
        self.assertIn("if: always()", gate)
        for name in verify.ci_plan(verify.select(None))["required"]:
            self.assertIn(name, gate)

    def test_required_status_rejects_missing_skipped_cancelled_and_failed_checks(self):
        plan = verify.ci_plan(verify.select(["crates/wit/src/cli.rs"]))
        needs = {"plan": {"result": "success", "outputs": {"selection": json.dumps(plan)}}}
        needs.update({name: {"result": "success"} for name in plan["required"]})
        needs["wit-snapshot-wasm"] = {"result": "skipped"}
        verify.require_success(needs)
        for job in ["plan", *plan["required"]]:
            for result in ["skipped", "failure", "cancelled"]:
                with self.subTest(job=job, result=result), self.assertRaises(SystemExit):
                    verify.require_success({**needs, job: {"result": result}})
        del needs["checks"]
        with self.assertRaises(SystemExit):
            verify.require_success(needs)


class Hook(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix="wit check ")
        self.addCleanup(tmp.cleanup)
        self.repo = Path(tmp.name)
        self.env = {
            **os.environ,
            "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_AUTHOR_NAME": "Fixture",
            "GIT_AUTHOR_EMAIL": "test@example.org",
            "GIT_COMMITTER_NAME": "Fixture",
            "GIT_COMMITTER_EMAIL": "test@example.org",
            "WIT_DEV_SHELL": "1",
            "CARGO_TARGET_DIR": str(self.repo / "target"),
        }
        self.git("init", "-q")
        for name in [
            "scripts/install-hooks.sh",
            "scripts/verify.py",
            "scripts/lean-inputs.json",
            ".githooks/pre-commit",
        ]:
            dest = self.repo / name
            dest.parent.mkdir(exist_ok=True)
            shutil.copyfile(name, dest)
        # No recursive hook tests in the fixture. The real selector runs an
        # actual failing/passing Python suite and a deliberately failing proof.
        (self.repo / "scripts/test_verify.py").write_text(
            "import os\n"
            "assert not any(k.startswith(('GIT_AUTHOR_', 'GIT_COMMITTER_')) for k in os.environ)\n"
        )
        (self.repo / "scripts/check_verus.sh").write_text("echo 'proof failed'; exit 42\n")
        test = self.repo / "sdk/python/tests/test_example.py"
        test.parent.mkdir(parents=True)
        test.write_text(
            "import unittest\nfrom pathlib import Path\n"
            "class Example(unittest.TestCase):\n"
            "    def test_value(self):\n"
            "        self.assertEqual(Path('value').read_text(), 'ok')\n"
        )
        self.value = self.repo / "sdk/python/value"
        self.value.write_text("ok")
        (self.repo / "crates/wit").mkdir(parents=True)
        (self.repo / "crates/wit/a b\nc.rs").write_text("old")
        self.git("add", ".")
        self.git("commit", "-qm", "seed")

    def invoke(self, *args, ok=True):
        result = subprocess.run(
            args,
            check=False,
            cwd=self.repo,
            env=self.env,
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
        )
        self.assertEqual(result.returncode == 0, ok, result.stdout)
        return result.stdout

    def git(self, *args, **options):
        return self.invoke("git", *args, **options)

    def install(self, **options):
        return self.invoke("bash", "scripts/install-hooks.sh", **options)

    def test_checks_index_and_leaves_working_copy_and_index_alone_on_failure(self):
        self.install()
        self.install()
        self.value.write_text("bad")
        self.git("add", "sdk/python/value")
        self.value.write_text("ok")
        before = self.git("write-tree")
        output = self.git("commit", "-qm", "bad index", ok=False)
        self.assertIn("AssertionError", output)
        self.assertEqual(before, self.git("write-tree"))
        self.assertEqual(self.value.read_text(), "ok")
        self.git("add", "sdk/python/value")
        (self.repo / "sdk/python/new.py").touch()
        self.git("add", "sdk/python/new.py")
        self.value.write_text("unstaged")
        (self.repo / "sdk/python/tests/test_untracked.py").write_text("raise RuntimeError")
        self.git("commit", "-qm", "good index")
        self.assertEqual(self.git("show", "HEAD:sdk/python/value"), "ok")
        self.assertEqual(self.value.read_text(), "unstaged")

    def test_commit_only_verifies_the_alternate_index(self):
        self.install()
        self.value.write_text("bad")
        self.git("add", "sdk/python/value")
        path = self.repo / "note.md"
        path.write_text("first")
        self.git("add", "note.md")
        path.write_text("selected")
        output = self.git("commit", "--only", "-qm", "docs", "--", "note.md")
        self.assertIn("wit checks: policy\n", output)
        self.assertEqual(self.git("show", "HEAD:note.md"), "selected")
        self.assertEqual(self.git("show", ":sdk/python/value"), "bad")

    def test_rename_out_of_scope_and_missing_verifier_still_block(self):
        self.install()
        self.git("mv", "crates/wit/a b\nc.rs", "note.md")
        self.assertIn("proof failed", self.git("commit", "-qm", "rename", ok=False))
        self.git("rm", "-q", "scripts/check_verus.sh")
        self.assertIn("verus failed", self.git("commit", "-qm", "missing", ok=False))

    def test_index_change_during_tests_blocks_commit(self):
        self.install()
        before = self.git("rev-parse", "HEAD")
        # Simulate another writer staging a file while a passing test runs.
        (self.repo / "late.md").write_text("unverified")
        test = self.repo / "sdk/python/tests/test_example.py"
        with test.open("a") as out:
            out.write(
                f"import subprocess\nsubprocess.run(['git', 'add', 'late.md'], cwd={str(self.repo)!r}, check=True)\n"
            )
        self.git("add", "sdk/python")
        output = self.git("commit", "-qm", "race", ok=False)
        self.assertIn("staged tree changed", output)
        self.assertEqual(self.git("rev-parse", "HEAD"), before)
        self.assertEqual(self.git("show", ":late.md"), "unverified")

    def test_installed_launcher_uses_index_even_if_hook_is_missing_from_worktree(self):
        self.install()
        (self.repo / ".githooks/pre-commit").unlink()
        self.value.write_text("bad")
        self.git("add", "sdk/python")
        self.assertIn("AssertionError", self.git("commit", "-qm", "broken", ok=False))
        self.git("add", "-u", ".githooks")
        self.assertIn(".githooks/pre-commit", self.git("commit", "-qm", "deleted", ok=False))

    def test_installer_never_overwrites_an_existing_hook(self):
        hook = self.repo / ".git/hooks/pre-commit"
        hook.parent.mkdir(exist_ok=True)
        hook.write_text("#!/bin/sh\nexit 7\n")
        self.install(ok=False)
        self.assertEqual(hook.read_text(), "#!/bin/sh\nexit 7\n")


if __name__ == "__main__":
    unittest.main()
