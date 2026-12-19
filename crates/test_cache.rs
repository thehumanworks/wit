//! Test-only process isolation shared by the snapshot and CLI suites.
//! Git children in unrelated tests must never inherit another fixture's config.

use std::{path::Path, process::Command};
use tempfile::TempDir;

/// Run just the current test under its own cache and optional Git fixture.
/// The parent keeps both directories alive and can inspect the cache after
/// the child exits. No test thread mutates the process-wide environment.
pub fn run<T>(
    setup: impl FnOnce(&mut Command, &Path) -> anyhow::Result<T>,
) -> anyhow::Result<Option<TempDir>> {
    const CHILD: &str = "WIT_CACHE_FIXTURE_TEST";
    let thread = std::thread::current();
    let test = thread.name().expect("libtest names each test thread");
    if let Some(child) = std::env::var_os(CHILD) {
        anyhow::ensure!(child == test, "unexpected isolated test {test}");
        return Ok(None);
    }

    let cache = tempfile::tempdir()?;
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.args(["--exact", test, "--color", "never"])
        .env(CHILD, test)
        .env("WIT_CACHE_DIR", cache.path())
        .env("WIT_CACHE_URL", "off");
    let _fixture = setup(&mut cmd, cache.path())?;
    let output = cmd.output()?;
    let report = String::from_utf8_lossy(&output.stdout);
    // libtest also exits successfully if a filter matches zero tests.
    anyhow::ensure!(
        output.status.success() && report.contains("1 passed; 0 failed; 0 ignored"),
        "isolated test {test} failed or did not run\n{report}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(Some(cache))
}

/// In the child, continue with the actual test body. In the parent, make
/// sure the memory backend did not create any files in its assigned cache.
pub fn memory_child() -> bool {
    let Some(cache) = run(|_, _| Ok(())).unwrap() else {
        return true;
    };
    assert!(
        std::fs::read_dir(cache.path()).unwrap().next().is_none(),
        "memory operations must not write WIT_CACHE_DIR"
    );
    false
}
