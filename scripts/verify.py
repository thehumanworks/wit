#!/usr/bin/env python3
"""One change policy for the Git index, CI merge results and full local runs."""

import argparse
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path


# Commands are fixed argument lists. Repository filenames never become commands.
def script(name):
    return ("bash", f"scripts/check_{name}.sh")


CHECKS = {
    "policy": [(sys.executable, "-B", "scripts/test_verify.py")],
    "nix": [
        (
            "nix",
            "fmt",
            "--no-update-lock-file",
            "--",
            "--check",
            "flake.nix",
            *sorted(map(str, Path("nix").glob("*.nix"))),
        ),
        ("nix", "flake", "check", "--no-build", "--all-systems", "--no-update-lock-file"),
    ],
    "verus": [script("verus")],
    "lean": [script("formal")],
    "cache": [script("cache_worker")],
    "release": [script("release_workflows")],
    "deploy": [script("url_api_deploy_workflow")],
    "quickjs": [
        script("quickjs_spike"),
        ("cargo", "test", "--locked", "--release", "-p", "wit-quickjs-spike", "--test", "containment"),
    ],
    "types": [script("codemode_types")],
    "benchmark": [script("codemode_benchmark")],
    "python": [(sys.executable, "-B", "-m", "unittest", "discover", "-s", "tests")],
    "typescript": [("npm", "--prefix", "sdk/typescript", "run", "check")],
    "wits": [
        ("cargo", "fmt", "-p", "wits", "--", "--check"),
        ("cargo", "clippy", "-p", "wits", "--all-targets", "--locked", "--", "-D", "warnings"),
        ("cargo", "test", "--locked", "-p", "wits", "-p", "wit-contracts"),
    ],
    "rust": [
        ("cargo", "fmt", "--all", "--", "--check"),
        ("cargo", "clippy", "--workspace", "--all-targets", "--locked", "--", "-D", "warnings"),
        ("cargo", "test", "--workspace", "--locked"),
        script("wit_search_migration"),
    ],
    "help": [
        script("cli_help"),
        ("cargo", "test", "--locked", "-p", "wit", "--test", "docs_contract"),
        # Only the library tests that embed these docs. Other tests need
        # sibling worker binaries built by the full workspace run.
        (
            "cargo",
            "test",
            "--locked",
            "-p",
            "wit",
            "--lib",
            "--",
            "tests::cli_",
            "tests::code_mode_readme_",
        ),
    ],
    "wasm": [script("wit_snapshot_wasm")],
    "docs": [script("docs_site")],
    "url": [script("url_api")],
}

# A rule adds to all other matches. A trailing slash denotes an entire subtree.
# Lean inputs are shared with the Nix fileset that builds the proofs.
RULES = {
    "lean": tuple(json.loads(Path(__file__).with_name("lean-inputs.json").read_text())),
    "cache": (
        "services/wit-cache/",
        "showcase/url-api/lib/auth.js",
        "crates/wit/src/gitops/cloud.rs",
        ".github/workflows/cache-worker-deploy.yml",
        "scripts/check_cache_worker.sh",
    ),
    # Only the grep.app client, its binary and fixtures are independent.
    # wit search uses the result types and formatter from the wits library.
    "wits": ("crates/wits/src/client.rs", "crates/wits/src/bin/", "crates/wits/tests/"),
    "rust": (
        "crates/test_cache.rs",
        "crates/wits/src/lib.rs",
        "crates/wits/src/types.rs",
        "crates/wit/",
        "crates/wit-quickjs-spike/",
        "crates/wit-snapshot/",
        "crates/wit-contracts/",
        "scripts/check_wit_search_migration.sh",
        "scripts/check_verus.",
        "scripts/verus.json",
    ),
    "help": ("README.md", "AGENTS.md", "scripts/check_cli_help.sh"),
    "types": (
        "crates/wit/src/operation_registry.rs",
        "crates/wit/src/operations.rs",
        "crates/wit/src/codemode",
        "crates/wit/codemode.wit.d.ts",
        "crates/wit/examples/",
        "crates/wit/tests/fixtures/",
        "crates/wit-quickjs-spike/",
        "scripts/check_codemode_types.sh",
        "scripts/generate_codemode_declarations.sh",
    ),
    "quickjs": (
        "crates/wit-quickjs-spike/",
        ".github/workflows/quickjs-spike.yml",
        "scripts/check_quickjs_spike.sh",
        "docs/adr/0003-",
    ),
    "benchmark": ("benchmarks/codemode/", "scripts/check_codemode_benchmark.sh"),
    "wasm": ("crates/wit-snapshot/", "crates/wit-contracts/", "scripts/check_wit_snapshot_wasm.sh"),
    "docs": (
        "docs/try/",
        "docs/index.html",
        ".github/workflows/pages.yml",
        "scripts/pages_stamp_release",
        "scripts/check_docs_site.sh",
    ),
    "url": (
        "showcase/url-api/",
        "public",
        "wrangler.toml",
        ".github/workflows/url-api-deploy.yml",
        "scripts/check_url_api.sh",
    ),
    "deploy": (
        "showcase/url-api/",
        "public",
        "wrangler.toml",
        ".github/workflows/url-api-deploy.yml",
        ".github/workflows/pages.yml",
        "scripts/check_url_api_deploy_workflow.sh",
    ),
    "release": (
        ".github/workflows/publish-npm.yml",
        "npm/",
        "scripts/npm/",
        "scripts/release/",
        "scripts/check_release_workflows.sh",
        "scripts/smoke_mcp_modes.mjs",
        "install.sh",
        "publish.sh",
        "THIRD-PARTY-LICENSES.md",
    ),
    "python": ("sdk/python/",),
    "typescript": ("sdk/typescript/", ".github/workflows/publish-sdk.yml"),
}
# Changes to shared inputs, selection itself, or unclassified code must never
# silently shrink the checks. Only known non-executable prose is exempt.
FULL = (
    ".githooks/",
    "scripts/verify.py",
    "scripts/lean-inputs.json",
    "scripts/test_verify.py",
    "scripts/install-hooks.sh",
    ".github/workflows/ci.yml",
    ".github/workflows/nix.yml",
    ".github/workflows/auto-tag.yml",
    ".github/workflows/release.yml",
    "formal/lean-toolchain",
    "flake.",
    "nix/",
    "Cargo.",
    ".cargo/",
    "rust-toolchain",
)


def select(paths):
    if paths is None:
        return [name for name in CHECKS if name not in {"help", "wits"}]
    selected = {"policy"}
    for path in paths:
        if path.startswith(FULL) or path.endswith("/Cargo.toml"):
            return select(None)
        matches = {key for key, prefixes in RULES.items() if path.startswith(prefixes)}
        if not matches and not path.endswith((".md", ".txt")):
            return select(None)
        selected.update(matches)
    if "wasm" in selected:
        selected.update(("docs", "url"))
    if "url" in selected:
        selected.update(("python", "typescript"))
    if {"rust", "wits"} & selected:
        selected.add("verus")
    if "rust" in selected:
        selected.difference_update(("help", "wits"))  # Included in workspace tests.
    return [key for key in CHECKS if key in selected]


def changed_paths(*revisions):
    flags = ["git", "diff", "--no-renames", "--name-only", "-z", "--no-ext-diff"]
    return decode(subprocess.check_output([*flags, *revisions, "--"]))


def changes(base):
    # CI checks out the PR merge result. Compare that tree to its base.
    # A new branch, missing history or force-pushed base needs a full run.
    if not base or not base.strip("0"):
        return None
    if subprocess.run(["git", "cat-file", "-e", base + "^{commit}"], check=False).returncode:
        return None
    return changed_paths(base, "HEAD")


def decode(raw):
    return [os.fsdecode(name) for name in raw.split(b"\0") if name]


def ci_plan(checks):
    # The reusable workflows include their local checks. Run each once,
    # then require the result of the entire platform matrix.
    required = ["checks"]
    if {"rust", "nix"} & set(checks):
        required.append("nix")
    if "quickjs" in checks:
        required.append("quickjs-platforms")
    if "rust" in checks:
        required.extend(["cancellation-platforms", "mcp-behavior-platforms"])
    if "rust" in checks or "release" in checks:
        required.append("release-targets")
    if "wasm" in checks:
        required.append("wit-snapshot-wasm")
    return {"checks": [c for c in checks if c not in {"nix", "quickjs"}], "required": required}


def require_success(needs):
    # GitHub normally treats a skipped job as a passing required check.
    # Missing results, a failed plan, or skipping a selected job must block.
    if needs["plan"]["result"] != "success":
        sys.exit("Verification planning failed")
    plan = json.loads(needs["plan"]["outputs"]["selection"])
    if "checks" not in plan["required"] or "policy" not in plan["checks"]:
        sys.exit("Incomplete verification plan")
    for job in plan["required"]:
        result = needs.get(job, {}).get("result")
        if result != "success":
            sys.exit(f"Required job {job} did not pass ({result})")
    for job, status in needs.items():
        if status["result"] not in {"success", "skipped"}:
            sys.exit(f"Job {job} did not pass ({status['result']})")
    print("All selected checks passed")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--all", action="store_true", help="run the full suite")
    mode.add_argument("--base", help="compare a base commit with HEAD")
    mode.add_argument("--paths", type=Path, help="NUL-delimited Git paths from the staged hook")
    mode.add_argument("--check", choices=CHECKS, help="execute one selected CI matrix entry")
    mode.add_argument("--require-success", action="store_true", help="validate CI job results from NEEDS")
    parser.add_argument("--ci-plan", action="store_true", help="write a GitHub Actions plan")
    parser.add_argument("--plan", action="store_true", help="print the selected checks as JSON")
    args = parser.parse_args()
    if args.require_success:
        require_success(json.loads(os.environ["NEEDS"]))
        return
    paths = None
    if not (args.check or args.all or args.paths or args.base is not None):
        if not args.plan:
            parser.error("choose --all, --base or --check, or use git hook run pre-commit")
        paths = changed_paths("--cached")
    if args.paths:
        paths = decode(args.paths.read_bytes())
    if args.base is not None:
        paths = changes(args.base)
    selected = [args.check] if args.check else select(paths)
    if args.ci_plan:
        print("selection=" + json.dumps(ci_plan(selected)))
        return
    if args.plan:
        print(json.dumps(selected))
        return

    # git commit exports identities that override the -c user.name/email
    # used by the pinned Code Mode fixture. Leave the parent Git process alone.
    for role in ("AUTHOR", "COMMITTER"):
        for field in ("NAME", "EMAIL", "DATE"):
            os.environ.pop(f"GIT_{role}_{field}", None)
    # Snapshot updates must never rewrite a failed expectation into a pass.
    os.environ.pop("WIT_UPDATE_HELP_SNAPSHOTS", None)
    os.environ["PYTHONDONTWRITEBYTECODE"] = "1"
    print("wit checks:", ", ".join(selected), flush=True)
    for name in selected:
        for command in CHECKS[name]:
            if command[:2] == ("cargo", "test") and sys.platform == "linux" and shutil.which("tini"):
                command = ("tini", "-s", "--", *command)
            print(f"==> {name}: {' '.join(command)}", flush=True)
            try:
                subprocess.run(command, cwd="sdk/python" if name == "python" else None, check=True)
            except (OSError, subprocess.CalledProcessError) as exc:
                sys.exit(f"wit: {name} failed: {exc}")


if __name__ == "__main__":
    main()
