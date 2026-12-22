//! `wit ast symbols|query` against a seeded disk cache (no network).

#[path = "fixtures/investigation.rs"]
mod investigation;

use serde_json::json;
use std::{
    path::{Path, PathBuf},
    process::{Command, Output},
};

fn wit_bin() -> &'static str {
    env!("CARGO_BIN_EXE_wit")
}

fn run_git(args: &[&str], workdir: Option<&Path>) -> anyhow::Result<String> {
    let mut command = Command::new("git");
    command
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HOME", std::env::temp_dir());
    if let Some(dir) = workdir {
        command.current_dir(dir);
    }
    let output = command.output()?;
    if !output.status.success() {
        anyhow::bail!(
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_string())
}

struct Fixture {
    _temp: tempfile::TempDir,
    cache_dir: PathBuf,
    git_config: PathBuf,
}

/// Seed `WIT_CACHE_DIR` with owner/repo@main so `wit` never touches GitHub.
fn seed() -> anyhow::Result<Fixture> {
    seed_with(&[])
}

fn seed_with(files: &[(&str, &str)]) -> anyhow::Result<Fixture> {
    let temp = tempfile::tempdir()?;
    let worktree = temp.path().join("worktree");
    let remote = temp.path().join("remote.git");
    let cache_dir = temp.path().join("cache");
    let branch_dir = cache_dir
        .join("owner")
        .join("repo")
        .join("branches")
        .join("b-main");

    run_git(&["init", worktree.to_str().unwrap()], None)?;
    run_git(&["checkout", "-b", "main"], Some(&worktree))?;
    std::fs::create_dir_all(worktree.join("src"))?;
    std::fs::write(
        worktree.join("src").join("lib.rs"),
        "pub struct Widget {\n    name: String,\n}\n\nimpl Widget {\n    pub fn new(name: &str) -> Self {\n        Self { name: name.into() }\n    }\n\n    fn render(&self) -> String {\n        helper(&self.name)\n    }\n}\n\nfn helper(s: &str) -> String {\n    s.to_string()\n}\n",
    )?;
    std::fs::write(
        worktree.join("app.py"),
        "class Runner:\n    def run(self):\n        return helper()\n\n\ndef helper():\n    return 1\n",
    )?;
    std::fs::write(worktree.join("README.md"), "# fixture\n")?;
    std::fs::write(worktree.join("logo.png"), [0x89u8, 0x50, 0x00, 0x47])?;
    for (file, text) in files {
        let path = worktree.join(file);
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(path, text)?;
    }
    run_git(&["add", "."], Some(&worktree))?;
    run_git(
        &[
            "-c",
            "user.name=wit-test",
            "-c",
            "user.email=wit-test@example.com",
            "commit",
            "-m",
            "init",
        ],
        Some(&worktree),
    )?;
    let sha = run_git(&["rev-parse", "HEAD"], Some(&worktree))?;
    run_git(&["init", "--bare", remote.to_str().unwrap()], None)?;
    run_git(
        &["remote", "add", "origin", remote.to_str().unwrap()],
        Some(&worktree),
    )?;
    run_git(&["push", "origin", "main"], Some(&worktree))?;
    run_git(&["symbolic-ref", "HEAD", "refs/heads/main"], Some(&remote))?;

    std::fs::create_dir_all(&branch_dir)?;
    run_git(
        &[
            "clone",
            "--bare",
            worktree.to_str().unwrap(),
            branch_dir.join("repo.git").to_str().unwrap(),
        ],
        None,
    )?;
    std::fs::write(
        branch_dir.join("metadata.json"),
        serde_json::to_vec_pretty(&json!({
            "cache_schema_version": 1,
            "owner_repo": "owner/repo",
            "branch": "main",
            "remote_url": "https://github.com/owner/repo",
            "current_sha": sha,
            "last_checked_at": 1,
            "last_updated_at": 1
        }))?,
    )?;
    let remote_url = remote.display().to_string().replace('\\', "/");
    let remote_url = if remote_url.starts_with('/') {
        format!("file://{remote_url}")
    } else {
        format!("file:///{remote_url}")
    };
    let git_config = temp.path().join("gitconfig");
    std::fs::write(
        &git_config,
        format!(
            "[url \"{remote_url}\"]\n\tinsteadOf = https://github.com/owner/repo\n\tinsteadOf = https://github.com/owner/repo.git\n"
        ),
    )?;
    Ok(Fixture {
        _temp: temp,
        cache_dir,
        git_config,
    })
}

fn wit(fixture: &Fixture, args: &[&str]) -> anyhow::Result<Output> {
    Ok(wit_command(fixture).args(args).output()?)
}

fn wit_command(fixture: &Fixture) -> Command {
    let mut cmd = Command::new(wit_bin());
    cmd.env("WIT_CACHE_DIR", &fixture.cache_dir)
        .env("GIT_CONFIG_GLOBAL", &fixture.git_config)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("WIT_SNAPSHOT_BACKEND");
    cmd
}

fn stdout(output: &Output) -> String {
    assert!(
        output.status.success(),
        "wit failed (status {:?})\nstdout:\n{}\nstderr:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).to_string()
}

#[test]
fn ast_symbols_lists_definitions_with_ranges_and_nesting() -> anyhow::Result<()> {
    let fixture = seed()?;
    let out = stdout(&wit(
        &fixture,
        &["ast", "symbols", "owner/repo", "src/lib.rs"],
    )?);
    assert_eq!(
        out,
        "src/lib.rs (rust, 17 lines)\n   1-3   struct Widget\n   5-13  impl Widget\n   6-8     fn new\n  10-12    fn render\n  15-17  fn helper\n"
    );

    let whole_repo = stdout(&wit(&fixture, &["ast", "symbols", "-r", "owner/repo"])?);
    assert!(whole_repo.contains("app.py (python, 7 lines)"));
    assert!(whole_repo.contains("  1-3  class Runner\n  2-3    def run\n  6-7  def helper"));
    assert!(whole_repo.contains("src/lib.rs (rust, 17 lines)"));
    assert!(
        !whole_repo.contains("README"),
        "unsupported files are skipped silently"
    );
    assert!(!whole_repo.contains("logo.png"), "binary files are skipped");

    let filtered = stdout(&wit(
        &fixture,
        &[
            "ast",
            "symbols",
            "-r",
            "owner/repo",
            "--kind",
            "fn",
            "--name",
            "^helper$",
            "--glob",
            "*.rs",
        ],
    )?);
    assert_eq!(
        filtered,
        "src/lib.rs (rust, 17 lines)\n  15-17  fn helper\n"
    );

    let by_lang = stdout(&wit(
        &fixture,
        &["ast", "symbols", "owner/repo", "--lang", "python"],
    )?);
    assert!(by_lang.starts_with("app.py (python, 7 lines)"));
    assert!(!by_lang.contains("lib.rs"));
    Ok(())
}

#[test]
fn ast_symbols_json_carries_positions_and_parents() -> anyhow::Result<()> {
    let fixture = seed()?;
    let out = stdout(&wit(
        &fixture,
        &["ast", "symbols", "owner/repo", "src/lib.rs", "--json"],
    )?);
    let reports: serde_json::Value = serde_json::from_str(&out)?;
    let file = &reports[0];
    assert_eq!(file["path"], "src/lib.rs");
    assert_eq!(file["language"], "rust");
    assert_eq!(file["total_lines"], 17);
    let symbols = file["symbols"].as_array().unwrap();
    assert_eq!(symbols.len(), 5);
    let render = symbols.iter().find(|s| s["name"] == "render").unwrap();
    assert_eq!(render["kind"], "fn");
    assert_eq!(render["parent"], "Widget");
    assert_eq!(render["depth"], 1);
    assert_eq!(render["start_line"], 10);
    assert_eq!(render["end_line"], 12);
    assert_eq!(render["signature"], "fn render(&self) -> String {");
    Ok(())
}

#[test]
fn ast_query_runs_tree_sitter_queries_across_files() -> anyhow::Result<()> {
    let fixture = seed()?;
    let query = "(call_expression function: (identifier) @callee (#eq? @callee \"helper\"))";
    let out = stdout(&wit(
        &fixture,
        &["ast", "query", query, "owner/repo", "src", "--lang", "rust"],
    )?);
    assert_eq!(out, "src/lib.rs:11:9: @callee (identifier) helper\n");

    // A single-file PATH infers the language.
    let py = stdout(&wit(
        &fixture,
        &[
            "ast",
            "query",
            "(function_definition name: (identifier) @name)",
            "owner/repo",
            "app.py",
            "--json",
        ],
    )?);
    let reports: serde_json::Value = serde_json::from_str(&py)?;
    let captures = reports[0]["captures"].as_array().unwrap();
    assert_eq!(captures.len(), 2);
    assert_eq!(captures[0]["text"], "run");
    assert_eq!(captures[1]["text"], "helper");
    assert_eq!(captures[1]["start_line"], 6);

    let missing_lang = wit(
        &fixture,
        &["ast", "query", "(function_item) @f", "owner/repo", "src"],
    )?;
    assert!(!missing_lang.status.success());
    assert!(String::from_utf8_lossy(&missing_lang.stderr).contains("--lang"));

    let bad_query = wit(
        &fixture,
        &["ast", "query", "(nope) @f", "owner/repo", "--lang", "rust"],
    )?;
    assert!(!bad_query.status.success());
    assert!(String::from_utf8_lossy(&bad_query.stderr).contains("invalid tree-sitter query"));
    Ok(())
}

#[test]
fn declared_member_selects_the_body_before_source_and_json_output() -> anyhow::Result<()> {
    let fixture = seed_with(&[(
        "steps.py",
        "class Other:\n    def run(self): pass\nclass Job:\n    @classmethod\n    def run(cls):\n        return 42\nclass Child(Job): pass\n",
    )])?;
    let args = ["ast", "symbols", "owner/repo", "--member", "Job.run"];
    let source = wit(&fixture, &[&args[..], &["--source"]].concat())?;
    assert_eq!(
        stdout(&source),
        "steps.py:5-6\n    def run(cls):\n        return 42\n"
    );
    assert_eq!(
        String::from_utf8_lossy(&source.stderr)
            .matches("snapshot:")
            .count(),
        1
    );
    let json = stdout(&wit(
        &fixture,
        &[&args[..], &["--json", "steps.py"]].concat(),
    )?);
    let pages: serde_json::Value = serde_json::from_str(&json)?;
    let matches = pages[0]["symbols"].as_array().unwrap();
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0]["parent"], "Job");
    assert_eq!(matches[0]["name"], "run");
    assert_eq!(matches[0]["depth"], 1);
    let inherited = wit(
        &fixture,
        &[
            "ast",
            "symbols",
            "--member",
            "Child.run",
            "--source",
            "owner/repo",
            "steps.py",
        ],
    )?;
    assert!(stdout(&inherited).is_empty());
    assert!(String::from_utf8_lossy(&inherited.stderr).contains("direct declaration"));
    for extra in [
        vec!["--ignore", "steps.py"],
        vec!["--kind", "class"],
        vec!["--glob", "*.go"],
    ] {
        let filtered = wit(&fixture, &[&args[..], &["--source"], &extra].concat())?;
        assert!(stdout(&filtered).is_empty());
    }
    for extra in [["--name", "run"], ["--export", "run"]] {
        let rejected = wit(&fixture, &[&args[..], &extra].concat())?;
        assert!(!rejected.status.success());
        assert!(!String::from_utf8_lossy(&rejected.stderr).contains("snapshot:"));
    }
    Ok(())
}

#[test]
fn source_returns_exact_lines_once_in_path_order() -> anyhow::Result<()> {
    let fixture = seed()?;
    let args = [
        "ast",
        "symbols",
        "--source",
        "--name",
        "^(Runner|run|helper)$",
        "owner/repo",
        "src",
        "app.py",
        "src/lib.rs",
    ];
    let output = wit(&fixture, &args)?;
    assert_eq!(
        stdout(&output),
        concat!(
            "app.py:1-3\nclass Runner:\n    def run(self):\n        return helper()\n",
            "app.py:6-7\ndef helper():\n    return 1\n",
            "src/lib.rs:15-17\nfn helper(s: &str) -> String {\n    s.to_string()\n}\n",
        )
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stderr)
            .matches("snapshot:")
            .count(),
        1
    );
    let limited = wit(&fixture, &[&args[..], &["--max-files", "1"]].concat())?;
    assert!(!stdout(&limited).contains("src/lib.rs"));
    assert!(String::from_utf8_lossy(&limited.stderr).contains("stopped after 1 files"));
    let filtered = wit(&fixture, &[&args[..], &["--ignore", "app.py"]].concat())?;
    assert!(stdout(&filtered).starts_with("src/lib.rs:15-17\n"));
    let missing = wit(
        &fixture,
        &["ast", "symbols", "owner/repo", "app.py", "lib.rs"],
    )?;
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("Did you mean: src/lib.rs?"));
    assert!(missing.stdout.is_empty());
    Ok(())
}

#[test]
fn list_paths_filters_without_examining_blob_contents() -> anyhow::Result<()> {
    let fixture = seed()?;
    for args in [
        vec!["rg", "--files", "owner/repo", "src", "app.py", "-t", "rust"],
        vec![
            "rg",
            "--files",
            "-r",
            "owner/repo",
            "src",
            "app.py",
            "-g",
            "*.rs",
        ],
        vec!["grep", "--files", "owner/repo/src"],
    ] {
        assert_eq!(stdout(&wit(&fixture, &args)?), "src/lib.rs\n");
    }
    assert_eq!(
        stdout(&wit(
            &fixture,
            &["rg", "--files", "owner/repo", "--ignore", "*.md", "-m", "2"]
        )?),
        "app.py\nlogo.png\n"
    );
    assert!(stdout(&wit(&fixture, &["rg", "--files", "owner/repo", "-m", "0"])?).is_empty());
    for args in [
        vec!["ast", "symbols", "--source", "owner/repo"],
        vec![
            "ast",
            "symbols",
            "--source",
            "--name",
            "foo",
            "--json",
            "owner/repo",
        ],
        vec!["rg", "--files", "-l", "owner/repo"],
        vec!["rg", "--files", "-C", "3", "owner/repo"],
    ] {
        let output = wit(&fixture, &args)?;
        assert!(!output.status.success());
        assert!(!String::from_utf8_lossy(&output.stderr).contains("snapshot:"));
    }
    Ok(())
}

#[test]
fn evidence_and_build_filters_on_a_real_disk_snapshot() -> anyhow::Result<()> {
    use std::{io::Write, process::Stdio};
    let fixture = seed_with(investigation::FILES)?;
    let pair = stdout(&wit(
        &fixture,
        &["rg", "--pair-tests", "TRAP", "owner/repo"],
    )?);
    assert!(
        pair.contains("pkg/rule.py:1-1  [assignment]\nTRAP = False"),
        "{pair}"
    );
    assert!(
        pair.contains("[guard]")
            && pair.contains("[test]")
            && pair.contains("pytest.raises(Missing)")
    );
    let ignored = stdout(&wit(
        &fixture,
        &[
            "rg",
            "--pair-tests",
            "TRAP",
            "--ignore",
            "tests",
            "owner/repo",
        ],
    )?);
    assert!(ignored.contains("no matching test") && !ignored.contains("override"));
    for args in [
        vec![
            "rg",
            "--go-target",
            "linux",
            "--show-skipped",
            "OpenFile",
            "owner/repo",
        ],
        vec![
            "ast",
            "symbols",
            "--go-target",
            "linux/amd64",
            "--show-skipped",
            "--max-files",
            "1",
            "owner/repo",
            "platform",
        ],
        vec![
            "ast",
            "query",
            "--go-target",
            "linux",
            "--show-skipped",
            "(function_declaration name: (identifier) @name)",
            "owner/repo",
            "platform",
        ],
    ] {
        let output = wit(&fixture, &args)?;
        let text = stdout(&output);
        assert!(
            text.contains("open_unix.go")
                && !text.contains("windows")
                && !text.contains("open_test.go"),
            "{text}"
        );
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("unresolved Go build conditions): platform/feature.go")
        );
    }
    let win = stdout(&wit(
        &fixture,
        &[
            "rg",
            "-l",
            "--go-target",
            "windows/amd64",
            "OpenFile",
            "owner/repo",
        ],
    )?);
    assert_eq!(win, "platform/open_windows.go\n");

    let trace = |input: &str| -> anyhow::Result<Output> {
        let mut process = wit_command(&fixture)
            .args([
                "cat",
                "--traceback",
                "-n",
                "--ref",
                "main",
                "-r",
                "owner/repo",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        process.stdin.take().unwrap().write_all(input.as_bytes())?;
        Ok(process.wait_with_output()?)
    };
    let crash = stdout(&trace(investigation::TRACE)?);
    assert!(crash.contains("last repo frame, line 5") && crash.contains("caller, line 9"));
    assert!(
        crash.contains("     5          raise Missing()") && !crash.contains("/home/"),
        "{crash}"
    );
    let wrong = trace(&investigation::TRACE.replace("raise Missing()", "return 123"))?;
    assert!(!wrong.status.success() && wrong.stdout.is_empty());
    assert!(String::from_utf8_lossy(&wrong.stderr).contains("uncertain"));
    Ok(())
}

#[test]
fn contradictory_navigation_options_fail_before_opening_a_repo() -> anyhow::Result<()> {
    for args in [
        vec!["rg", "--pair-tests", "foo.*", "owner/repo"],
        vec!["rg", "--pair-tests", "-l", "OPT", "owner/repo"],
        vec!["rg", "--go-target", "linux", "--files", "owner/repo"],
        vec![
            "ast",
            "symbols",
            "--lang",
            "rust",
            "--go-target",
            "linux",
            "owner/repo",
        ],
        vec!["cat", "--traceback", "--ranges", "owner/repo", "a:1"],
        vec!["cat", "--traceback", "owner/repo", "a.py"],
    ] {
        let out = Command::new(wit_bin()).args(&args).output()?;
        assert!(!out.status.success() && out.stdout.is_empty(), "{args:?}");
        assert!(!String::from_utf8_lossy(&out.stderr).contains("snapshot:"));
    }
    Ok(())
}

#[test]
fn long_line_excerpts_keep_disk_rg_evidence_and_explicit_full_lines() -> anyhow::Result<()> {
    let pad = "λ".repeat(58_000);
    let line = format!("return '{pad}minimumResultsForSearch:17;{pad}'");
    let source = format!("function demo() {{\n{line}\n}}\n");
    let fixture = seed_with(&[("bundle.js", &source)])?;
    let run = |options: &[&str]| -> anyhow::Result<String> {
        let mut args = vec!["rg", "minimumResultsForSearch", "owner/repo", "bundle.js"];
        args.extend_from_slice(options);
        Ok(stdout(&wit(&fixture, &args)?))
    };
    let hit = run(&[])?;
    assert!(hit.starts_with("bundle.js:2:[…]"));
    assert!(hit.contains("minimumResultsForSearch:17;"));
    assert!(hit.ends_with("[…]\n") && hit.len() < 300);
    assert_eq!(run(&["--full-lines"])?, format!("bundle.js:2:{line}\n"));
    assert_eq!(run(&["-c"])?, "bundle.js:1\n");
    assert_eq!(run(&["-l"])?, "bundle.js\n");
    let function = run(&["-W"])?;
    assert!(function.contains("bundle.js:1-3 demo"));
    assert!(function.contains(&hit));
    assert!(function.contains("bundle.js-3- }"));
    Ok(())
}
