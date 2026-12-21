//! `--ref` on CLI repo reads: branches, lightweight and annotated tags, full commit SHAs, and the
//! commit provenance line every disk read prints on stderr.

#[path = "fixtures/symlinks.rs"]
mod symlinks;

use std::{
    path::{Path, PathBuf},
    process::{Command, Output},
};

struct Fixture {
    _temp: tempfile::TempDir,
    cache_dir: PathBuf,
    git_config: PathBuf,
    /// Commit tagged `v1.0` (annotated) and `light` (lightweight).
    v1_sha: String,
    /// Current tip of `main`.
    main_sha: String,
}

#[test]
fn ref_reads_default_branch_tags_commits_and_branches() -> anyhow::Result<()> {
    let fx = fixture()?;

    // No --ref keeps the default branch and reports which commit it served.
    let default = run_wit(&fx, &["cat", "owner/repo", "VERSION"])?;
    assert_eq!(stdout(&default), "2\n");
    assert_provenance(&default, "refs/heads/main", &fx.main_sha, "branch");

    // Annotated tags resolve to the commit they name, not the tag object.
    let annotated = run_wit(&fx, &["cat", "--ref", "v1.0", "owner/repo", "VERSION"])?;
    assert_eq!(stdout(&annotated), "1\n");
    assert_provenance(&annotated, "refs/tags/v1.0", &fx.v1_sha, "pinned");

    let qualified = run_wit(
        &fx,
        &["cat", "--ref", "refs/tags/v1.0", "owner/repo", "VERSION"],
    )?;
    assert_eq!(stdout(&qualified), "1\n");

    let lightweight = run_wit(&fx, &["cat", "--ref", "light", "owner/repo", "VERSION"])?;
    assert_eq!(stdout(&lightweight), "1\n");
    assert_provenance(&lightweight, "refs/tags/light", &fx.v1_sha, "pinned");

    // A full commit SHA reads exactly that commit, even after the branch moved past it.
    let pinned = run_wit(&fx, &["cat", "--ref", &fx.v1_sha, "owner/repo", "VERSION"])?;
    assert_eq!(stdout(&pinned), "1\n");
    assert_provenance(&pinned, &fx.v1_sha, &fx.v1_sha, "pinned");

    // Branches still go through the branch cache, and --branch stays an alias of --ref.
    for flag in ["--ref", "--branch"] {
        let branch = run_wit(&fx, &["cat", flag, "feature/x", "owner/repo", "VERSION"])?;
        assert_eq!(stdout(&branch), "feature\n");
        assert_provenance(&branch, "refs/heads/feature/x", "", "branch");
    }

    // Every repo-reading command accepts --ref.
    for args in [
        vec!["tree", "--ref", "v1.0", "owner/repo"],
        vec!["ls", "--ref", "v1.0", "owner/repo"],
        vec!["rg", "--ref", "v1.0", "1", "owner/repo"],
        vec!["head", "--ref", "v1.0", "owner/repo", "VERSION"],
        vec!["tail", "--ref", "v1.0", "owner/repo", "VERSION"],
        vec![
            "sed",
            "--ref",
            "v1.0",
            "-n",
            "-r",
            "owner/repo",
            "1p",
            "VERSION",
        ],
        vec!["ast", "symbols", "--ref", "v1.0", "owner/repo"],
        vec!["cache", "--ref", "v1.0", "owner/repo"],
    ] {
        let output = run_wit(&fx, &args)?;
        assert_provenance(&output, "refs/tags/v1.0", &fx.v1_sha, "pinned");
    }
    let tree = run_wit(&fx, &["tree", "--ref", "v1.0", "owner/repo"])?;
    assert!(stdout(&tree).contains("VERSION"));
    assert!(
        !stdout(&tree).contains("NEW_IN_2"),
        "tag read must not see later files"
    );
    Ok(())
}

#[test]
fn pinned_reads_are_served_from_cache_without_the_remote() -> anyhow::Result<()> {
    let fx = fixture()?;
    let first = run_wit(&fx, &["cat", "--ref", &fx.v1_sha, "owner/repo", "VERSION"])?;
    assert_eq!(stdout(&first), "1\n");

    // Point the remote somewhere that does not exist: a warm commit entry needs no network.
    let broken = fx.git_config.with_file_name("broken-gitconfig");
    std::fs::write(
        &broken,
        "[url \"file:///nonexistent/remote.git\"]\n\tinsteadOf = https://github.com/owner/repo\n",
    )?;
    let output = Command::new(env!("CARGO_BIN_EXE_wit"))
        .args(["cat", "--ref", &fx.v1_sha, "owner/repo", "VERSION"])
        .env("WIT_CACHE_DIR", &fx.cache_dir)
        .env("WIT_CACHE_URL", "off")
        .env("GIT_CONFIG_GLOBAL", &broken)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(stdout(&output), "1\n");
    Ok(())
}

#[test]
fn unknown_ref_fails_with_guidance() -> anyhow::Result<()> {
    let fx = fixture()?;
    let output = wit_command(&fx, &["cat", "--ref", "v9.9", "owner/repo", "VERSION"]).output()?;
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("ref 'v9.9' was not found as a branch or tag"),
        "{stderr}"
    );
    assert!(stderr.contains("full 40-character commit SHA"), "{stderr}");
    Ok(())
}

/// Agents pass `owner/repo/PATH` as one argument, add `-n` to rg, and read long files with cat.
#[test]
fn agent_shaped_reads_work() -> anyhow::Result<()> {
    let fx = fixture()?;

    let combined = run_wit(&fx, &["cat", "owner/repo/src/lines.txt"])?;
    assert_eq!(stdout(&combined), "line1\nline2\nline3\nline4\nline5\n");

    let ranged = run_wit(
        &fx,
        &[
            "sed",
            "-n",
            "2,3p",
            "owner/repo/src/lines.txt",
            "--ref",
            "main",
        ],
    )?;
    assert_eq!(stdout(&ranged), "line2\nline3\n");

    let scoped = run_wit(&fx, &["rg", "-n", "line3", "owner/repo/src"])?;
    assert!(
        stdout(&scoped).contains("src/lines.txt:3:line3"),
        "{}",
        stdout(&scoped)
    );

    let flagged = run_wit(
        &fx,
        &[
            "head",
            "-n",
            "1",
            "-r",
            "owner/repo",
            "owner/repo/src/lines.txt",
        ],
    )?;
    assert_eq!(stdout(&flagged), "line1\n");

    let capped = wit_command(&fx, &["cat", "owner/repo", "src/lines.txt"])
        .env("WIT_CAT_MAX_LINES", "2")
        .output()?;
    assert!(capped.status.success());
    let text = stdout(&capped);
    assert!(
        text.starts_with("line1\nline2\n[wit cat: printed lines 1-2 of 5."),
        "{text}"
    );
    assert!(
        text.contains("`wit cat -n --lines 3-4 owner/repo src/lines.txt`"),
        "{text}"
    );
    assert!(!text.contains("line3"), "{text}");

    let ranged = run_wit(
        &fx,
        &["cat", "-n", "--lines", "2-3", "owner/repo", "src/lines.txt"],
    )?;
    assert_eq!(stdout(&ranged), "     2  line2\n     3  line3\n");
    let open_ended = run_wit(
        &fx,
        &["cat", "--lines", "4-", "owner/repo", "src/lines.txt"],
    )?;
    assert_eq!(stdout(&open_ended), "line4\nline5\n");
    let past_end = wit_command(
        &fx,
        &["cat", "--lines", "9-12", "owner/repo", "src/lines.txt"],
    )
    .output()?;
    assert!(!past_end.status.success());
    assert!(String::from_utf8_lossy(&past_end.stderr).contains("has 5 lines"));

    let full = wit_command(&fx, &["cat", "--full", "owner/repo", "src/lines.txt"])
        .env("WIT_CAT_MAX_LINES", "2")
        .output()?;
    assert_eq!(stdout(&full), "line1\nline2\nline3\nline4\nline5\n");
    Ok(())
}

/// Errors stay one readable message even when the environment asks Rust for backtraces.
#[test]
fn errors_never_print_backtraces() -> anyhow::Result<()> {
    let fx = fixture()?;
    let output = wit_command(&fx, &["cat", "--ref", "v9.9", "owner/repo", "VERSION"])
        .env("RUST_BACKTRACE", "1")
        .env("RUST_LIB_BACKTRACE", "1")
        .output()?;
    assert!(!output.status.success());
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.starts_with("Error: ref 'v9.9' was not found"),
        "{stderr}"
    );
    assert!(!stderr.to_lowercase().contains("backtrace"), "{stderr}");
    Ok(())
}

/// A wrong path names the real ones, a missing directory fails instead of listing nothing,
/// and ripgrep-style `-t`, `wit --ref REF CMD`, and `wit grep` work or explain themselves.
#[test]
fn wrong_paths_and_flag_shapes_get_actionable_answers() -> anyhow::Result<()> {
    let fx = fixture()?;

    let missing = wit_command(&fx, &["cat", "owner/repo", "lines.txt"]).output()?;
    assert!(!missing.status.success());
    let stderr = String::from_utf8_lossy(&missing.stderr);
    assert!(
        stderr.contains("File not found: lines.txt. Did you mean: src/lines.txt?"),
        "{stderr}"
    );
    assert!(
        stderr.contains("Run: wit cat owner/repo src/lines.txt"),
        "{stderr}"
    );
    let joined = wit_command(&fx, &["cat", "-n", "owner/repo/lines.txt"]).output()?;
    let stderr = String::from_utf8_lossy(&joined.stderr);
    assert!(
        stderr.contains("Run: wit cat -n owner/repo/src/lines.txt"),
        "{stderr}"
    );

    let dir = wit_command(&fx, &["tree", "owner/repo", "lib"]).output()?;
    assert!(!dir.status.success());
    let stderr = String::from_utf8_lossy(&dir.stderr);
    assert!(stderr.contains("Directory not found: lib."), "{stderr}");

    let typed = run_wit(&fx, &["rg", "-t", "txt", "line2", "owner/repo"]);
    assert!(typed.is_err(), "txt is not a known type");
    let typed = run_wit(&fx, &["rg", "-g", "*.txt", "line2", "owner/repo"])?;
    assert!(stdout(&typed).contains("src/lines.txt:2:line2"));

    let global_ref = run_wit(&fx, &["--ref", "v1.0", "cat", "owner/repo", "VERSION"])?;
    assert_eq!(stdout(&global_ref), "1\n");

    let scoped = run_wit(&fx, &["rg", "-n", "line2", "owner/repo", "src", "VERSION"])?;
    assert_eq!(stdout(&scoped), "src/lines.txt:2:line2\n");
    let scoped = run_wit(&fx, &["rg", "line2", "-r", "owner/repo", "src/lines.txt"])?;
    assert_eq!(stdout(&scoped), "src/lines.txt:2:line2\n");
    let outside = run_wit(&fx, &["rg", "line2", "owner/repo", "VERSION"])?;
    assert_eq!(stdout(&outside), "");
    let missing = wit_command(&fx, &["rg", "line2", "owner/repo", "lines.txt"]).output()?;
    assert!(!missing.status.success());
    let stderr = String::from_utf8_lossy(&missing.stderr);
    assert!(
        stderr.contains("File not found: lines.txt. Did you mean: src/lines.txt?"),
        "{stderr}"
    );

    let overview = wit_command(&fx, &["tree", "owner/repo"])
        .env("WIT_TREE_MAX_LINES", "3")
        .output()?;
    assert!(overview.status.success());
    let text = stdout(&overview);
    assert!(text.contains("src/ (1 file)"), "{text}");
    assert!(!text.contains("lines.txt"), "{text}");
    assert!(
        text.contains("[wit tree: 3 files, more than 3 lines; showing depth 1"),
        "{text}"
    );
    let full = wit_command(&fx, &["tree", "--full", "owner/repo"])
        .env("WIT_TREE_MAX_LINES", "3")
        .output()?;
    assert!(stdout(&full).contains("lines.txt"));
    let fits = run_wit(&fx, &["tree", "owner/repo"])?;
    assert!(stdout(&fits).contains("lines.txt"));

    let grep = wit_command(&fx, &["grep", "-rn", "line2", "owner/repo"]).output()?;
    assert_eq!(stdout(&grep), "src/lines.txt:2:line2\n");
    let grouped = run_wit(
        &fx,
        &["rg", "--heading", "-C", "1", "^line2$", "owner/repo"],
    )?;
    assert_eq!(
        stdout(&grouped),
        "src/lines.txt\n1-line1\n2:line2\n3-line3\n"
    );
    Ok(())
}

fn assert_provenance(output: &Output, resolved_ref: &str, commit: &str, cache: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let line = stderr
        .lines()
        .find(|line| line.starts_with("snapshot: backend=disk "))
        .unwrap_or_else(|| panic!("missing provenance line in stderr: {stderr}"));
    assert!(line.contains("repo=owner/repo"), "{line}");
    assert!(line.contains(&format!(" ref={resolved_ref} ")), "{line}");
    assert!(line.ends_with(&format!(" cache={cache}")), "{line}");
    if !commit.is_empty() {
        assert!(line.contains(&format!(" commit={commit} ")), "{line}");
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn run_wit(fx: &Fixture, args: &[&str]) -> anyhow::Result<Output> {
    let output = wit_command(fx, args).output()?;
    if !output.status.success() {
        anyhow::bail!(
            "wit {:?} failed with status {} stdout: {} stderr: {}",
            args,
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(output)
}

fn wit_command(fx: &Fixture, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_wit"));
    command
        .args(args)
        .env("WIT_CACHE_DIR", &fx.cache_dir)
        .env("WIT_CACHE_URL", "off")
        .env("GIT_CONFIG_GLOBAL", &fx.git_config)
        .env("GIT_CONFIG_NOSYSTEM", "1");
    command
}

fn fixture() -> anyhow::Result<Fixture> {
    fixture_with_text("line1\nline2\nline3\nline4\nline5\n")
}

fn fixture_with_text(text: &str) -> anyhow::Result<Fixture> {
    fixture_with_files(text, &[])
}

fn fixture_with_files(text: &str, files: &[(&str, &str)]) -> anyhow::Result<Fixture> {
    fixture_with_links(text, files, &[])
}

fn fixture_with_links(
    text: &str,
    files: &[(&str, &str)],
    links: &[(&str, &str)],
) -> anyhow::Result<Fixture> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let worktree = root.join("worktree");
    let remote = root.join("remote.git");

    run_git(&["init", worktree.to_str().unwrap()], None)?;
    run_git(&["checkout", "-b", "main"], Some(&worktree))?;
    std::fs::write(worktree.join("VERSION"), "1\n")?;
    commit_all(&worktree, "v1")?;
    let v1_sha = git_stdout(&["rev-parse", "HEAD"], &worktree)?;
    run_git(
        &[
            "-c",
            "user.name=wit-test",
            "-c",
            "user.email=wit-test@example.com",
            "tag",
            "-a",
            "v1.0",
            "-m",
            "release 1.0",
        ],
        Some(&worktree),
    )?;
    run_git(&["tag", "light"], Some(&worktree))?;

    std::fs::write(worktree.join("VERSION"), "2\n")?;
    std::fs::write(worktree.join("NEW_IN_2"), "later\n")?;
    std::fs::create_dir_all(worktree.join("src"))?;
    std::fs::write(worktree.join("src/lines.txt"), text)?;
    for (path, body) in files {
        std::fs::write(worktree.join(path), body)?;
    }
    run_git(&["add", "."], Some(&worktree))?;
    symlinks::stage(&worktree, links)?;
    commit(&worktree, "v2")?;
    let main_sha = git_stdout(&["rev-parse", "HEAD"], &worktree)?;

    run_git(&["checkout", "-b", "feature/x"], Some(&worktree))?;
    std::fs::write(worktree.join("VERSION"), "feature\n")?;
    commit_all(&worktree, "feature")?;

    run_git(&["init", "--bare", remote.to_str().unwrap()], None)?;
    run_git(
        &[
            "push",
            remote.to_str().unwrap(),
            "main",
            "feature/x",
            "--tags",
        ],
        Some(&worktree),
    )?;
    run_git(&["symbolic-ref", "HEAD", "refs/heads/main"], Some(&remote))?;

    let git_config = root.join("gitconfig");
    std::fs::write(
        &git_config,
        format!(
            "[url \"file://{}\"]\n\tinsteadOf = https://github.com/owner/repo\n",
            remote.display()
        ),
    )?;

    Ok(Fixture {
        cache_dir: root.join("cache"),
        git_config,
        v1_sha,
        main_sha,
        _temp: temp,
    })
}

fn commit_all(worktree: &Path, message: &str) -> anyhow::Result<()> {
    run_git(&["add", "."], Some(worktree))?;
    commit(worktree, message)
}

fn commit(worktree: &Path, message: &str) -> anyhow::Result<()> {
    run_git(
        &[
            "-c",
            "user.name=wit-test",
            "-c",
            "user.email=wit-test@example.com",
            "commit",
            "-m",
            message,
        ],
        Some(worktree),
    )
}

fn git_stdout(args: &[&str], workdir: &Path) -> anyhow::Result<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(workdir)
        .output()?;
    anyhow::ensure!(output.status.success(), "git {args:?} failed");
    Ok(String::from_utf8(output.stdout)?.trim().to_string())
}

fn run_git(args: &[&str], workdir: Option<&Path>) -> anyhow::Result<()> {
    let mut command = Command::new("git");
    command.args(args);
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
    Ok(())
}

#[test]
fn cat_ranges_preserve_order_and_share_the_pinned_commit() -> anyhow::Result<()> {
    let fx = fixture()?;
    let output = run_wit(
        &fx,
        &[
            "cat",
            "--ranges",
            "--ref",
            &fx.main_sha,
            "owner/repo/src/lines.txt:4-",
            "VERSION:1",
            "./src/lines.txt:2-3",
            "owner/repo/NEW_IN_2:1-99",
        ],
    )?;
    assert_eq!(
        stdout(&output),
        concat!(
            "src/lines.txt:4-5\nline4\nline5\n",
            "VERSION:1-1\n2\n",
            "src/lines.txt:2-3\nline2\nline3\n",
            "NEW_IN_2:1-1\nlater\n",
        )
    );
    assert_provenance(&output, &fx.main_sha, &fx.main_sha, "pinned");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr)
            .matches("snapshot:")
            .count(),
        1
    );

    let branch = run_wit(
        &fx,
        &[
            "cat",
            "-nE",
            "--ranges",
            "-r",
            "owner/repo",
            "src/lines.txt:3-4",
            "VERSION:1",
            "--ref",
            "feature/x",
        ],
    )?;
    assert_eq!(
        stdout(&branch),
        "src/lines.txt:3-4\n     3  line3$\n     4  line4$\nVERSION:1-1\n     1  feature$\n"
    );
    assert_provenance(&branch, "refs/heads/feature/x", "", "branch");
    Ok(())
}

#[test]
fn cat_ranges_never_print_partial_evidence() -> anyhow::Result<()> {
    let fx = fixture()?;
    for (tail, expected) in [
        ("src/lines.txt:5-2", "ends before"),
        ("src/lines.txt:0", "expected line numbers"),
        ("src/lines.txt:6", "has 5 lines"),
        ("src/lines.txt", "expected PATH:START-END"),
        ("src:1", "Not a file"),
        ("lines.txt:2", "Did you mean: src/lines.txt?"),
    ] {
        let output =
            wit_command(&fx, &["cat", "--ranges", "owner/repo", "VERSION:1", tail]).output()?;
        assert!(!output.status.success(), "{tail}");
        assert!(output.stdout.is_empty(), "{tail}");
        let diagnostic = String::from_utf8_lossy(&output.stderr);
        assert!(diagnostic.contains(expected), "{tail}: {diagnostic}");
        assert!(!diagnostic.contains("panicked"), "{tail}: {diagnostic}");
    }
    for flags in [["--ignore", "src/**"], ["--lines", "1-2"]] {
        let args = [
            "cat",
            "--ranges",
            "owner/repo",
            "VERSION:1",
            "src/lines.txt:1",
            flags[0],
            flags[1],
        ];
        let output = wit_command(&fx, &args).output()?;
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            error.contains(flags[0]) && !error.contains("snapshot:"),
            "{error}"
        );
    }
    Ok(())
}

#[test]
fn cat_ranges_limit_is_shared_across_requested_windows() -> anyhow::Result<()> {
    let fx = fixture()?;
    let args = [
        "cat",
        "--ranges",
        "owner/repo",
        "src/lines.txt:5",
        "VERSION:1",
        "src/lines.txt:2-3",
    ];
    let over = wit_command(&fx, &args)
        .env("WIT_CAT_MAX_LINES", "3")
        .output()?;
    assert!(!over.status.success());
    assert!(over.stdout.is_empty());
    assert!(String::from_utf8_lossy(&over.stderr).contains("--full"));
    let fits = wit_command(&fx, &args)
        .env("WIT_CAT_MAX_LINES", "4")
        .output()?;
    let full = wit_command(&fx, &args)
        .arg("--full")
        .env("WIT_CAT_MAX_LINES", "1")
        .output()?;
    assert!(fits.status.success() && full.status.success());
    assert_eq!(stdout(&fits), stdout(&full));
    assert!(stdout(&fits).ends_with("src/lines.txt:2-3\nline2\nline3\n"));
    Ok(())
}

#[test]
fn line_commands_preserve_source_boundaries_and_numbering() -> anyhow::Result<()> {
    let source = "α\r\n\n\nlast";
    let fx = fixture_with_text(source)?;
    for (args, expected) in [
        (vec!["head", "-n", "0"], ""),
        (vec!["tail", "-n", "0"], ""),
        (vec!["tail", "-p", "5"], ""),
        (vec!["tail", "-n", "1"], "last"),
        (vec!["head", "-n", "2"], "α\r\n\n"),
        (
            vec!["tail", "-p", "0", "-N"],
            "     1  α\r\n     2  \n     3  \n     4  last",
        ),
        (vec!["cat"], source),
        (vec!["cat", "-ns"], "     1  α\r\n     2  \n     4  last"),
        (vec!["cat", "-nbs"], "     1  α\r\n\n     2  last"),
        (vec!["cat", "--lines", "2-4"], "\n\nlast"),
    ] {
        let mut cmd = args.clone();
        cmd.extend(["owner/repo", "src/lines.txt"]);
        assert_eq!(stdout(&run_wit(&fx, &cmd)?), expected, "{args:?}");
    }
    let all = run_wit(&fx, &["cat", "-bA", "owner/repo", "src/lines.txt"])?;
    let separate = run_wit(&fx, &["cat", "-bET", "owner/repo", "src/lines.txt"])?;
    assert_eq!(all.stdout, separate.stdout);
    let empty = fixture_with_text("")?;
    for name in ["head", "tail", "cat"] {
        assert_eq!(
            stdout(&run_wit(&empty, &[name, "owner/repo", "src/lines.txt"])?),
            ""
        );
    }
    Ok(())
}

#[test]
fn directory_commands_require_directories_and_accept_relative_paths() -> anyhow::Result<()> {
    let fx = fixture()?;
    for cmd in ["ls", "tree"] {
        for path in ["src", "./src/", "/src/"] {
            let result = stdout(&run_wit(&fx, &[cmd, "owner/repo", path])?);
            assert!(
                result.contains("lines.txt") && !result.contains("VERSION"),
                "{result}"
            );
        }
        let file = wit_command(&fx, &[cmd, "owner/repo", "VERSION"]).output()?;
        assert!(!file.status.success());
        assert!(String::from_utf8_lossy(&file.stderr).contains("not a directory"));
    }
    Ok(())
}

#[test]
fn rg_caps_hits_but_keeps_disjoint_context_and_trailing_whitespace() -> anyhow::Result<()> {
    let fx = fixture_with_text("one \nHIT  \nthree\t\nHIT\nfive\nsix\nseven\nHIT\neof")?;
    for (options, expected) in [
        (vec!["-m", "1", "-A", "2"], "2:HIT  \n3-three\t\n4-HIT\n"),
        (
            vec!["-C", "1"],
            "1-one \n2:HIT  \n3-three\t\n4:HIT\n5-five\n--\n7-seven\n8:HIT\n9-eof\n",
        ),
        (vec!["-m", "0"], ""),
    ] {
        let mut args = vec!["rg", "--heading"];
        args.extend(options);
        args.extend(["HIT", "owner/repo", "src"]);
        let result = stdout(&run_wit(&fx, &args)?);
        assert_eq!(
            result.strip_prefix("src/lines.txt\n").unwrap_or(&result),
            expected,
            "{args:?}"
        );
    }
    Ok(())
}

#[test]
fn search_evidence_and_coverage_are_separate_from_match_output() -> anyhow::Result<()> {
    let fx = fixture_with_files(
        "",
        &[
            (
                "src/command.go",
                "package cmd\nfunc (c *Command) suggest() string {\n    if c.disabled { return \"\" }\n    return \"Did you mean this?\"\n}\nfunc other() {}\n",
            ),
            (
                "src/__init__.py",
                "from .helpers import redirect as redirect\n",
            ),
            (
                "src/helpers.py",
                "class App:\n    def redirect(self): pass\n\ndef redirect():\n    return 1\n",
            ),
            ("src/bin.rs", "\0"),
        ],
    )?;
    let context = run_wit(
        &fx,
        &[
            "rg",
            "-W",
            "Did you mean this",
            "owner/repo",
            "src/command.go",
        ],
    )?;
    let output = stdout(&context);
    assert!(output.contains("src/command.go:2-5 suggest"), "{output}");
    assert!(output.contains("if c.disabled") && output.contains("src/command.go:4:"));
    assert!(!output.contains("other"));
    let quiet = run_wit(&fx, &["rg", "absent", "owner/repo", "src"])?;
    assert!(stdout(&quiet).is_empty());
    let warning = String::from_utf8_lossy(&quiet.stderr);
    assert!(
        warning.contains("incomplete search") && !warning.contains("bin.rs"),
        "{warning}"
    );
    let detail = run_wit(
        &fx,
        &["rg", "--show-skipped", "absent", "owner/repo", "src"],
    )?;
    assert!(String::from_utf8_lossy(&detail.stderr).contains("src/bin.rs"));
    let filtered = run_wit(
        &fx,
        &[
            "rg",
            "--ignore",
            "src/bin.rs",
            "absent",
            "owner/repo",
            "src",
        ],
    )?;
    assert!(!String::from_utf8_lossy(&filtered.stderr).contains("incomplete"));
    let export = run_wit(
        &fx,
        &[
            "ast",
            "symbols",
            "--export",
            "redirect",
            "--json",
            "owner/repo",
            "src/__init__.py",
        ],
    )?;
    let sites: serde_json::Value = serde_json::from_slice(&export.stdout)?;
    assert_eq!(sites[0]["path"], "src/__init__.py");
    assert_eq!(sites[1]["path"], "src/helpers.py");
    assert_eq!(sites[1]["start_line"], 4);
    assert_provenance(&export, "refs/heads/main", &fx.main_sha, "branch");
    Ok(())
}

#[test]
fn git_links_select_and_cite_destination_without_following_unrequested_aliases()
-> anyhow::Result<()> {
    let fx = fixture_with_links(
        "start\nFOUND\n",
        &[("src/lib.rs", "pub fn target() {}\n")],
        &[
            ("alias", "./src"),
            ("entry", "alias/lib.rs"),
            ("pointer", "alias/lines.txt"),
            ("src/read", "../pointer"),
            ("broken", "src/missing"),
            ("outside", "../sibling"),
            ("loop", "loop"),
        ],
    )?;
    let output = run_wit(
        &fx,
        &["cat", "--ref", &fx.main_sha, "owner/repo", "src/read"],
    )?;
    assert_eq!(stdout(&output), "start\nFOUND\n");
    assert_provenance(&output, &fx.main_sha, &fx.main_sha, "pinned");
    assert!(String::from_utf8_lossy(&output.stderr).contains("src/read -> src/lines.txt"));
    let ranged = run_wit(
        &fx,
        &[
            "cat",
            "--ranges",
            "owner/repo",
            "pointer:2-2",
            "alias/lib.rs:1",
        ],
    )?;
    assert!(
        stdout(&ranged).contains("src/lines.txt:2") && stdout(&ranged).contains("src/lib.rs:1"),
        "{}",
        stdout(&ranged)
    );
    assert_eq!(
        stdout(&run_wit(
            &fx,
            &["head", "-n", "1", "owner/repo", "pointer"]
        )?),
        "start\n"
    );
    assert_eq!(
        stdout(&run_wit(
            &fx,
            &["tail", "-n", "1", "owner/repo", "pointer"]
        )?),
        "FOUND\n"
    );
    for paths in [
        &[][..],
        &["pointer"],
        &["alias"],
        &["pointer", "src/lines.txt"],
    ] {
        let mut args = vec!["rg", "FOUND", "owner/repo"];
        args.extend_from_slice(paths);
        assert_eq!(stdout(&run_wit(&fx, &args)?), "src/lines.txt:2:FOUND\n");
    }
    let symbols = run_wit(&fx, &["ast", "symbols", "owner/repo", "alias/lib.rs"])?;
    assert!(stdout(&symbols).contains("src/lib.rs"));
    let query = run_wit(
        &fx,
        &[
            "ast",
            "query",
            "(function_item name: (identifier) @fn)",
            "owner/repo",
            "entry",
        ],
    )?;
    assert!(
        stdout(&query).contains("src/lib.rs") && stdout(&query).contains("target"),
        "{}",
        stdout(&query)
    );
    let listed = run_wit(&fx, &["ls", "owner/repo", "alias"])?;
    assert!(stdout(&listed).contains("lines.txt"));
    assert!(stdout(&listed).contains("[symlink]"), "{}", stdout(&listed));
    assert_eq!(
        stdout(&run_wit(&fx, &["rg", "alias/lines", "owner/repo"])?),
        ""
    );
    for path in ["broken", "outside", "loop"] {
        let output = wit_command(&fx, &["rg", "FOUND", "owner/repo", path]).output()?;
        assert!(
            !output.status.success() && output.stdout.is_empty(),
            "{path}"
        );
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("symlink"),
            "{:?}",
            output.stderr
        );
    }
    for ignored in ["pointer", "alias", "src/lines.txt"] {
        let output = wit_command(
            &fx,
            &["rg", "--ignore", ignored, "FOUND", "owner/repo", "pointer"],
        )
        .output()?;
        assert!(
            !output.status.success() && output.stdout.is_empty(),
            "{ignored}"
        );
    }
    Ok(())
}
