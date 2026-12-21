//! Native `wit cat` formatting and ordered, single-commit excerpt reads.

use super::{
    open_disk_repo, parse_line_range, print_memory_provenance, resolve_repo, split_repo_and_path,
    strip_repo_prefix,
};
use anyhow::{Context, ensure};
use futures_util::{StreamExt, stream};
use std::collections::BTreeMap;
use wit::gitops::ops::{CacheAcquisitionMode, IgnoreMatcher, read_file};
use wit::snapshot::CliSnapshotBackend;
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
    pub(super) fn print(&self, first: usize, text: &str, section: bool) {
        let mut nonblank = first - 1;
        let mut previous_blank = false;
        for (index, raw) in text.split_inclusive('\n').enumerate() {
            let (line, ending) = if let Some(body) = raw.strip_suffix("\r\n") {
                (body, "\r\n")
            } else if let Some(body) = raw.strip_suffix('\n') {
                (body, "\n")
            } else {
                (raw, "")
            };
            let blank = line.is_empty();
            let (emit, numbered) = wit_contracts::lines::cat_action(
                blank,
                previous_blank,
                self.squeeze_blank,
                self.number,
                self.number_nonblank,
            );
            previous_blank = blank;
            if !emit {
                continue;
            }
            let mut output = String::new();
            if numbered {
                nonblank += 1;
                let line_num = if self.number_nonblank {
                    nonblank
                } else {
                    first + index
                };
                output = format!("{line_num:>6}  ");
            } else if self.number_nonblank && (self.show_ends || self.show_all) {
                output.push_str("        ");
            }
            if self.show_tabs || self.show_all {
                output.push_str(&line.replace('\t', "^I"));
            } else {
                output.push_str(line);
            }
            if (self.show_ends || self.show_all) && !ending.is_empty() {
                output.push('$');
            }
            // A range header starts a new record even after a file without LF.
            output.push_str(if section { "\n" } else { ending });
            print!("{output}");
        }
    }
}

pub(super) async fn traceback(
    repo: &str,
    reference: Option<&str>,
    ignore: &[String],
    backend: CliSnapshotBackend,
    mode: CacheAcquisitionMode,
) -> anyhow::Result<Vec<wit::evidence::Snippet>> {
    use std::io::{IsTerminal, Read};
    use wit::traceback::{MAX_INPUT, Traceback};
    split_owner_repo(repo)?;
    let mut input = String::new();
    ensure!(
        !std::io::stdin().is_terminal(),
        "pipe a Python traceback on stdin"
    );
    std::io::stdin()
        .lock()
        .take(MAX_INPUT as u64 + 1)
        .read_to_string(&mut input)?;
    let mut trace = Traceback::parse(&input, repo, reference).map_err(anyhow::Error::msg)?;
    let ignore = IgnoreMatcher::new(ignore)?;
    eprintln!("traceback: ref={}", trace.reference);
    match backend {
        CliSnapshotBackend::Disk => {
            let disk = open_disk_repo(repo, Some(&trace.reference), mode).await?;
            for (path, _) in wit::gitops::ops::sorted_blob_paths(&disk)? {
                if !ignore.is_ignored(&path) {
                    trace.consider(&path, "");
                }
            }
            trace
                .resolve(|path, _| {
                    std::future::ready(read_file(&disk, &path).map_err(|e| e.to_string()))
                })
                .await
        }
        CliSnapshotBackend::Memory => {
            let snap = super::Memory::Once
                .open(repo, Some(&trace.reference), &[], true)
                .await?;
            for entry in snap.walk_entries() {
                if entry.kind == wit_snapshot::EntryKind::File && !ignore.is_ignored(&entry.path) {
                    trace.consider(&entry.path, &entry.sha);
                }
            }
            let snap = &snap;
            trace
                .resolve(|path, _| async move {
                    snap.read(&path)
                        .await
                        .map(|f| f.text)
                        .map_err(|e| e.to_string())
                })
                .await
        }
    }
    .map_err(anyhow::Error::msg)
}

struct Excerpt {
    path: String,
    first: usize,
    last: usize,
    text: String,
}

pub(super) struct Batch {
    repo: String,
    ignore: IgnoreMatcher,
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
            ignore,
            files,
            excerpts,
        })
    }

    fn cite(&mut self, path: &str, resolved: &str) {
        if path != resolved {
            eprintln!("symlink: {path} -> {resolved}");
            for &index in &self.files[path] {
                self.excerpts[index].path = resolved.to_owned();
            }
        }
    }

    /// Retain only selected lines. Validate the whole batch before writing
    /// stdout so a failed read can't masquerade as a complete set of excerpts.
    fn select(&mut self, path: &str, content: &str, remaining: &mut usize) -> anyhow::Result<()> {
        // Index line ends once, even for many disjoint windows of one file.
        let offsets = wit_contracts::lines::offsets(content.as_bytes());
        let total = offsets.len() - 1;
        let indices = &self.files[path];
        let requests: Vec<_> = indices
            .iter()
            .map(|&i| (self.excerpts[i].first, self.excerpts[i].last))
            .collect();
        use wit_contracts::lines::BatchError;
        let (intervals, left) = wit_contracts::lines::batch(total, &requests, *remaining).map_err(
            |error| match error {
                BatchError::Address(i) => anyhow::anyhow!(
                    "{path} has {total} lines, range starts at {}",
                    requests[i].0
                ),
                BatchError::Limit => anyhow::anyhow!(
                    "cat --ranges exceeds WIT_CAT_MAX_LINES. Narrow the ranges or pass --full"
                ),
            },
        )?;
        *remaining = left;
        for (&index, (start, stop)) in indices.iter().zip(intervals) {
            let excerpt = &mut self.excerpts[index];
            excerpt.last = stop;
            excerpt.text = content[offsets[start]..offsets[stop]].to_owned();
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
                    wit_contracts::refs::same_commit(
                        snap.provenance().commit_sha.as_bytes(),
                        commit.as_bytes()
                    ),
                    "commit changed during cat --ranges, expected {commit}"
                );
            }
            self.read_group(&snap, group, remaining).await?;
        }
        Ok(())
    }

    async fn read_group<C: GitHubHttpClient + 'static>(
        &mut self,
        snapshot: &wit_snapshot::MemorySnapshot<C>,
        group: &[String],
        remaining: &mut usize,
    ) -> anyhow::Result<()> {
        let mut paths = BTreeMap::<String, (usize, Vec<_>)>::new();
        for path in group {
            let resolved = snapshot
                .resolve_path_filtered(path, |p| !self.ignore.is_ignored(p))
                .await?;
            self.cite(path, &resolved);
            let (through, aliases) = paths.entry(resolved).or_default();
            for &i in &self.files[path] {
                *through = (*through).max(self.excerpts[i].last);
            }
            aliases.push(path);
        }
        let entries = paths
            .keys()
            .filter_map(|p| snapshot.entry(p))
            .collect::<Vec<_>>();
        // Avoid retaining several large raw bodies at once.
        let large = entries.iter().any(|entry| {
            entry
                .size
                .is_some_and(|n| n > snapshot.limits().max_blob_bytes)
        });
        snapshot.prefetch_files(&entries).await?;
        let mut reads = stream::iter(paths)
            .map(|(path, (through, aliases))| async move {
                let content = snapshot.source_for_lines(&path, through).await;
                (path, aliases, content)
            })
            .buffered(if large { 1 } else { 4 });
        while let Some((path, aliases, result)) = reads.next().await {
            let content = result.with_context(|| format!("could not read {path}"))?;
            for alias in aliases {
                self.select(alias, &content, remaining)?;
            }
        }
        Ok(())
    }

    pub(super) async fn run(
        mut self,
        memory: &super::Memory,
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
                    let file = wit::gitops::links::read_file_at(&repo, path, &self.ignore)?;
                    self.cite(path, &file.path);
                    self.select(path, &file.text, &mut remaining)?;
                }
            }
            CliSnapshotBackend::Memory if !matches!(memory, super::Memory::Once) => {
                let snapshot = memory.open(&self.repo, reference, &paths, false).await?;
                for group in paths.chunks(MAX_SCOPED_PATHS) {
                    self.read_group(&snapshot, group, &mut remaining).await?;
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
            format.print(excerpt.first, &excerpt.text, true);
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
    async fn symlink_ranges_cite_one_destination_and_honor_intermediate_exclusions() {
        use std::sync::Arc;
        use wit_snapshot::{ReqwestGitHubClient, snapshot_from_tree_json};

        let snap = snapshot_from_tree_json(
            Arc::new(ReqwestGitHubClient::new("http://127.0.0.1:9", None).unwrap()),
            "o/r",
            "main",
            "commit",
            "root",
            r#"{"tree":[
                {"path":"Makefile","type":"blob","mode":"120000","sha":"a"},
                {"path":"via","type":"blob","mode":"120000","sha":"b"},
                {"path":"build/root/Makefile","type":"blob","mode":"100644","sha":"c"}
            ]}"#,
            Default::default(),
        )
        .unwrap();
        for (oid, text) in [
            ("a", "via"),
            ("b", "build/root/Makefile"),
            ("c", "test:\n\thack/make-rules/test.sh\n"),
        ] {
            snap.preload_blob(oid, text.as_bytes().to_vec()).unwrap();
        }
        let parse = |ignore: &[String]| {
            Batch::parse(
                None,
                ["o/r", "Makefile:2", "build/root/Makefile:1", "Makefile:1"]
                    .map(String::from)
                    .to_vec(),
                ignore,
            )
            .unwrap()
        };
        let mut batch = parse(&[]);
        let paths = batch.files.keys().cloned().collect::<Vec<_>>();
        let mut remaining = 3;
        batch
            .read_group(&snap, &paths, &mut remaining)
            .await
            .unwrap();
        assert_eq!(remaining, 0);
        assert!(
            batch
                .excerpts
                .iter()
                .all(|e| e.path == "build/root/Makefile")
        );
        assert_eq!(batch.excerpts[0].text, "\thack/make-rules/test.sh\n");
        let mut batch = parse(&["via".into()]);
        let error = batch
            .read_group(&snap, &paths, &mut remaining)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("excluded"));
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
