//! Native `wit cat` formatting and ordered, single-commit excerpt reads.

use super::{
    open_disk_repo, parse_line_range, print_memory_provenance, resolve_repo, split_repo_and_path,
    strip_repo_prefix,
};
use anyhow::{Context, ensure};
use futures_util::{StreamExt, stream};
use std::collections::BTreeMap;
use wit::gitops::ops::{CacheAcquisitionMode, IgnoreMatcher, read_file};
use wit::snapshot::{CliSnapshotBackend, read_memory_text};
use wit_snapshot::{
    GitHubHttpClient, MemoryBackend, RepoSnapshot, memory::MAX_SCOPED_PATHS, normalize_repo_path,
    split_owner_repo,
};

#[derive(clap::Args)]
pub(super) struct Format {
    /// Number all output lines
    #[arg(short = 'n', long = "number")]
    number: bool,

    /// Number non-blank output lines only (overrides -n)
    #[arg(short = 'b', long = "number-nonblank")]
    number_nonblank: bool,

    /// Suppress repeated empty output lines
    #[arg(short = 's', long = "squeeze-blank")]
    squeeze_blank: bool,

    /// Display $ at end of each line
    #[arg(short = 'E', long = "show-ends")]
    show_ends: bool,

    /// Display TAB characters as ^I
    #[arg(short = 'T', long = "show-tabs")]
    show_tabs: bool,

    /// Equivalent to -ET (show ends and tabs)
    #[arg(short = 'A', long = "show-all")]
    show_all: bool,
}

impl Format {
    pub(super) fn print<'a>(&self, first: usize, lines: impl Iterator<Item = &'a str>) {
        let mut line_num = first - 1;
        let mut prev_blank = false;
        for line in lines {
            let blank = line.is_empty();
            if self.squeeze_blank && blank && prev_blank {
                continue;
            }
            prev_blank = blank;
            let mut output = line.to_string();
            if self.show_tabs || self.show_all {
                output = output.replace('\t', "^I");
            }
            if self.show_ends || self.show_all {
                output.push('$');
            }
            if self.number_nonblank && blank {
                println!("        {output}");
            } else if self.number || self.number_nonblank {
                line_num += 1;
                println!("{line_num:>6}  {output}");
            } else {
                println!("{output}");
            }
        }
    }
}

struct Excerpt {
    path: String,
    first: usize,
    last: usize,
    text: String,
}

pub(super) struct Batch {
    repo: String,
    // Group reads by file, but retain operand order for rendering.
    files: BTreeMap<String, Vec<usize>>,
    excerpts: Vec<Excerpt>,
}

impl Batch {
    pub(super) fn parse(
        repo: Option<String>,
        args: Vec<String>,
        ignore: &[String],
    ) -> anyhow::Result<Self> {
        // The colon makes a path unambiguous even with -r and nested paths.
        // Keep ordinary cat's operands literal, including files named "x:3".
        let mut operands = args;
        let first = operands.first().context("--ranges needs PATH:START-END")?;
        let repo = if let Some(flag) = repo {
            if !first.contains(':') && operands.len() > 1 {
                resolve_repo(Some(flag), Some(operands.remove(0)))?
            } else {
                flag
            }
        } else if let Some((repo, path)) = split_repo_and_path(first) {
            operands[0] = path;
            repo
        } else {
            operands.remove(0)
        };
        split_owner_repo(&repo)?;
        ensure!(
            !operands.is_empty(),
            "--ranges needs PATH:START-END after the repository"
        );
        let ignore = IgnoreMatcher::new(ignore)?;
        let mut files = BTreeMap::<String, Vec<usize>>::new();
        let mut excerpts = Vec::new();
        for operand in operands {
            let (path, range) = operand.rsplit_once(':').with_context(|| {
                format!("expected PATH:START-END with --ranges, got '{operand}'")
            })?;
            let path = strip_repo_prefix(&repo, path).unwrap_or_else(|| normalize_repo_path(path));
            ensure!(
                !path.is_empty() && !path.split('/').any(|p| matches!(p, "" | "." | "..")),
                "invalid repository path in '{operand}'"
            );
            ensure!(
                !ignore.is_ignored(&path),
                "File '{path}' is excluded by --ignore"
            );
            let (first, last) = parse_line_range(range)
                .map_err(|err| anyhow::anyhow!("invalid range '{operand}': {err}"))?;
            files.entry(path.clone()).or_default().push(excerpts.len());
            excerpts.push(Excerpt {
                path,
                first,
                last,
                text: String::new(),
            });
        }
        Ok(Self {
            repo,
            files,
            excerpts,
        })
    }

    /// Retain only selected lines. Validate the whole batch before writing
    /// stdout so a failed read can't masquerade as a complete set of excerpts.
    fn select(&mut self, path: &str, content: &str, remaining: &mut usize) -> anyhow::Result<()> {
        // Index line ends once, even for many disjoint windows of one file.
        let mut offsets = vec![0];
        offsets.extend(content.match_indices('\n').map(|(i, _)| i + 1));
        if !content.is_empty() && !content.ends_with('\n') {
            offsets.push(content.len());
        }
        let total = offsets.len() - 1;
        for &index in &self.files[path] {
            let excerpt = &mut self.excerpts[index];
            let first = excerpt.first;
            ensure!(
                first <= total,
                "{path} has {total} lines, range starts at {first}"
            );
            excerpt.last = excerpt.last.min(total);
            let count = excerpt.last - first + 1;
            *remaining = remaining.checked_sub(count).context(
                "cat --ranges exceeds WIT_CAT_MAX_LINES. Narrow the ranges or pass --full",
            )?;
            excerpt.text = content[offsets[first - 1]..offsets[excerpt.last]].to_owned();
        }
        Ok(())
    }

    /// Each scoped open uses one bounded set of files. Pin subsequent
    /// requests to the resolved commit even when the caller supplied a branch.
    async fn read_memory<C: GitHubHttpClient + 'static>(
        &mut self,
        backend: &MemoryBackend<C>,
        reference: Option<&str>,
        paths: &[String],
        remaining: &mut usize,
    ) -> anyhow::Result<()> {
        let first = &paths[..paths.len().min(MAX_SCOPED_PATHS)];
        let mut snap = backend.open_paths(&self.repo, reference, first).await?;
        print_memory_provenance(snap.provenance());
        let commit = snap.provenance().commit_sha.clone();
        for (i, group) in paths.chunks(MAX_SCOPED_PATHS).enumerate() {
            // REST fallback loads a full index. Reuse it across groups.
            if i > 0 && !group.iter().all(|path| snap.entry(path).is_some()) {
                snap = backend.open_paths(&self.repo, Some(&commit), group).await?;
                ensure!(
                    snap.provenance().commit_sha == commit,
                    "commit changed during cat --ranges, expected {commit}"
                );
            }
            let snapshot = &snap;
            let mut reads = stream::iter(group)
                .map(|path| async move { (path, read_memory_text(snapshot, path, &[]).await) })
                .buffered(4);
            while let Some((path, result)) = reads.next().await {
                let content = result.with_context(|| format!("could not read {path}"))?;
                self.select(path, &content, remaining)?;
            }
        }
        Ok(())
    }

    pub(super) async fn run(
        mut self,
        backend: CliSnapshotBackend,
        reference: Option<&str>,
        mode: CacheAcquisitionMode,
        format: &Format,
        limit: usize,
    ) -> anyhow::Result<()> {
        let paths: Vec<_> = self.files.keys().cloned().collect();
        let mut remaining = if limit == 0 { usize::MAX } else { limit };
        match backend {
            CliSnapshotBackend::Disk => {
                let repo = open_disk_repo(&self.repo, reference, mode).await?;
                for path in &paths {
                    let content = read_file(&repo, path)?;
                    self.select(path, &content, &mut remaining)?;
                }
            }
            CliSnapshotBackend::Memory => {
                self.read_memory(
                    &MemoryBackend::from_env()?,
                    reference,
                    &paths,
                    &mut remaining,
                )
                .await?;
            }
        }
        for excerpt in self.excerpts {
            println!("{}:{}-{}", excerpt.path, excerpt.first, excerpt.last);
            format.print(excerpt.first, excerpt.text.lines());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_file_lookup_serves_multiple_preserved_ranges() {
        let args = [
            "owner/repo",
            "dir/a:4-",
            "./dir/a:1-2",
            "dir/a:2",
            "dir/a:1-2",
        ];
        let mut batch = Batch::parse(None, args.map(String::from).to_vec(), &[]).unwrap();
        assert_eq!(batch.files.len(), 1);
        let mut remaining = 6;
        batch
            .select("dir/a", "λ\r\n\r\nline three\nlast", &mut remaining)
            .unwrap();
        assert_eq!(remaining, 0);
        let values: Vec<_> = batch.excerpts.iter().map(|e| e.text.as_str()).collect();
        assert_eq!(values, ["last", "λ\r\n\r\n", "\r\n", "λ\r\n\r\n"]);
    }

    #[test]
    fn path_syntax_and_flags_do_not_guess_the_repository() {
        let args = vec!["owner/repo".into(), "dir/a:b:17".into()];
        let parsed = Batch::parse(Some("owner/repo".into()), args.clone(), &[]).unwrap();
        assert!(parsed.files.contains_key("dir/a:b"));
        assert!(Batch::parse(Some("other/repo".into()), args, &[]).is_err());
        for invalid in [
            ":1", "x:1-no", "x:0-2", "x:2-1", "x:", "x:2:", "../x:1", ".",
        ] {
            assert!(
                Batch::parse(None, vec!["o/r".into(), invalid.into()], &[]).is_err(),
                "{invalid}"
            );
        }
    }

    #[tokio::test]
    async fn more_than_eight_files_use_pinned_batches_without_reopening_the_branch() {
        use serde_json::json;
        use std::sync::{Arc, Mutex};
        use wit_snapshot::{MemoryBackendLimits, SnapshotResult};

        const SHA: &str = "1111111111111111111111111111111111111111";
        type Calls = Arc<Mutex<Vec<(String, Vec<String>)>>>;
        #[derive(Default)]
        struct Client {
            calls: Calls,
        }

        impl GitHubHttpClient for Client {
            async fn get_json(&self, path: &str) -> SnapshotResult<(u16, String)> {
                panic!("unexpected tree or blob read {path}")
            }

            async fn file_batch(
                &self,
                _repo: &str,
                reference: &str,
                paths: &[String],
                include_text: bool,
                _limit: usize,
            ) -> Option<serde_json::Value> {
                assert!(include_text);
                let mut calls = self.calls.lock().unwrap();
                let sha = if calls.is_empty() || reference == SHA {
                    SHA
                } else {
                    "2222222222222222222222222222222222222222"
                };
                calls.push((reference.to_owned(), paths.to_vec()));
                let mut commit =
                    json!({"oid":sha, "tree":{"oid": "3333333333333333333333333333333333333333"}});
                for (i, path) in paths.iter().enumerate() {
                    let id = path.parse::<usize>().unwrap();
                    commit[format!("f{i}")] = json!({"object":{
                        "oid": format!("{id:040x}"), "byteSize":path.len(), "text":path, "isTruncated":false
                    }});
                }
                Some(json!({"data":{"repository":{"isPrivate":false,"object":commit}}}))
            }
        }
        let client = Client::default();
        let calls = Arc::clone(&client.calls);
        let backend = MemoryBackend::new(client, MemoryBackendLimits::default());
        let args = [
            "o/r", "9:1", "1:1", "2:1", "3:1", "4:1", "5:1", "6:1", "7:1", "8:1", "1:1",
        ];
        let mut batch = Batch::parse(None, args.map(String::from).to_vec(), &[]).unwrap();
        let paths: Vec<_> = batch.files.keys().cloned().collect();
        let mut remaining = 10;
        batch
            .read_memory(&backend, Some("main"), &paths, &mut remaining)
            .await
            .unwrap();
        assert_eq!(remaining, 0);
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0], ("main".into(), paths[..8].to_vec()));
        assert_eq!(calls[1], (SHA.into(), vec!["9".into()]));
        assert_eq!(
            batch
                .excerpts
                .iter()
                .map(|e| e.text.as_str())
                .collect::<Vec<_>>(),
            ["9", "1", "2", "3", "4", "5", "6", "7", "8", "1"]
        );
    }
}
