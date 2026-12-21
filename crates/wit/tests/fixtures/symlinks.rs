//! Stage real mode-120000 Git objects without relying on host link permissions.
use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

pub fn stage(worktree: &Path, links: &[(&str, &str)]) -> anyhow::Result<()> {
    for &(path, target) in links {
        let mut git = Command::new("git")
            .current_dir(worktree)
            .args(["hash-object", "-w", "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        git.stdin.take().unwrap().write_all(target.as_bytes())?;
        let blob = git.wait_with_output()?;
        anyhow::ensure!(blob.status.success(), "hash-object failed for {path}");
        let oid = String::from_utf8(blob.stdout)?;
        let entry = format!("120000,{},{}", oid.trim(), path);
        let output = Command::new("git")
            .current_dir(worktree)
            .args(["update-index", "--add", "--cacheinfo", &entry])
            .output()?;
        anyhow::ensure!(
            output.status.success(),
            "cannot stage {path}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(())
}
