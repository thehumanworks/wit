//! Memory-backend helpers for CLI rg/sed/head/tail and branch listing.
//!
//! These operate on an in-RAM [`MemorySnapshot`] and never write `WIT_CACHE_DIR`.

use crate::coverage::{ScanReport, SkipReason};
use crate::gitops::ops::{
    BlobWalkOptions, GrepMatch, GrepOptions, GrepResult, IgnoreMatcher, path_glob,
    path_under_prefix, search_with_matcher,
};
use futures_util::{StreamExt, stream};
use wit_snapshot::{EntryKind, GitHubHttpClient, MemorySnapshot, RepoSnapshot};

fn missing_path<C>(snap: &MemorySnapshot<C>, path: &str, dirs: bool) -> anyhow::Error {
    let candidates = snap
        .walk_entries()
        .into_iter()
        .filter(|entry| (entry.kind == EntryKind::Dir) == dirs)
        .map(|entry| entry.path);
    let suggestions = crate::gitops::ops::rank_path_suggestions(candidates, path);
    anyhow::anyhow!(crate::gitops::ops::path_error(path, dirs, suggestions))
}

/// A typo must not look like an exhaustive search with no matches.
pub fn ensure_memory_paths_exist<C>(
    snap: &MemorySnapshot<C>,
    paths: &[String],
) -> anyhow::Result<()> {
    for path in paths {
        if snap.entry(path).is_none() {
            return Err(missing_path(
                snap,
                path,
                !path.rsplit('/').next().unwrap_or("").contains('.'),
            ));
        }
    }
    Ok(())
}

/// Ripgrep-style search over an in-memory snapshot (async blob fetches).
pub async fn grep_memory_snapshot<C: GitHubHttpClient + 'static>(
    snap: &MemorySnapshot<C>,
    pattern: &str,
    opts: &GrepOptions,
) -> anyhow::Result<GrepResult> {
    grep_memory_with_report(snap, pattern, opts, &mut ScanReport::default()).await
}

pub async fn grep_memory_with_report<C: GitHubHttpClient + 'static>(
    snap: &MemorySnapshot<C>,
    pattern: &str,
    opts: &GrepOptions,
    report: &mut ScanReport,
) -> anyhow::Result<GrepResult> {
    let ignore_matcher = IgnoreMatcher::new(&opts.ignore)?;
    let mut resolved = opts.clone();
    for path in &mut resolved.paths {
        *path = snap
            .resolve_path_filtered(path, |p| !ignore_matcher.is_ignored(p))
            .await?;
    }
    let opts = &resolved;
    let selects = opts.selector()?;
    let matcher = opts.matcher(pattern)?;
    let mut file_matches: Vec<String> = Vec::new();
    let mut file_counts: Vec<(String, usize)> = Vec::new();
    let mut all_matches: Vec<GrepMatch> = Vec::new();
    let mut total_match_count = 0usize;

    let entries = snap.walk_entries().into_iter().filter(|entry| {
        entry.kind == EntryKind::File
            && selects(&entry.path)
            && !ignore_matcher.is_ignored(&entry.path)
    });
    if opts.max_count != Some(0) {
        let file = opts
            .paths
            .first()
            .and_then(|p| snap.entry(p))
            .is_some_and(|e| e.kind == EntryKind::File);
        let limit =
            wit_contracts::cache::text_limit(opts.paths.len(), file, snap.limits().max_blob_bytes);
        scan_text(
            snap,
            entries,
            usize::MAX,
            limit,
            opts.go_target,
            report,
            |path, _, text, _| {
                let remaining = opts
                    .max_count
                    .map_or(usize::MAX, |max| max - total_match_count);
                let file_match_list =
                    search_with_matcher(path, text.as_bytes(), &matcher, opts, remaining)?;
                let match_count = file_match_list.iter().filter(|m| !m.is_context).count();
                if match_count == 0 {
                    return Ok(true);
                }
                if opts.files_with_matches {
                    file_matches.push(path.to_owned());
                } else if opts.count {
                    file_counts.push((path.to_owned(), match_count));
                } else {
                    all_matches.extend(file_match_list);
                }
                total_match_count += match_count;
                Ok(opts.max_count != Some(total_match_count))
            },
        )
        .await?;
    }
    report.stopped = opts.max_count == Some(total_match_count);

    if opts.files_with_matches {
        Ok(GrepResult::Files(file_matches))
    } else if opts.count {
        Ok(GrepResult::Counts(file_counts))
    } else {
        Ok(GrepResult::Matches(all_matches))
    }
}

pub async fn read_memory_text<C: GitHubHttpClient + 'static>(
    snap: &MemorySnapshot<C>,
    path: &str,
    ignore_patterns: &[String],
) -> anyhow::Result<String> {
    let ignore_matcher = IgnoreMatcher::new(ignore_patterns)?;
    let normalized = wit_snapshot::normalize_repo_path(path);
    if ignore_matcher.is_ignored(&normalized) {
        anyhow::bail!("File '{path}' is excluded by --ignore");
    }
    let read = async {
        let path = snap
            .resolve_path_filtered(&normalized, |p| !ignore_matcher.is_ignored(p))
            .await?;
        snap.read(&path).await
    };
    match read.await {
        Ok(file) => Ok(file.text),
        Err(wit_snapshot::SnapshotError::MissingPath(_)) => {
            Err(missing_path(snap, &normalized, false))
        }
        Err(wit_snapshot::SnapshotError::NotAFile(_)) => anyhow::bail!("Not a file: {path}"),
        Err(err @ wit_snapshot::SnapshotError::OversizedBlob(_))
            if snap
                .entry(path)
                .and_then(|e| e.size)
                .is_some_and(|n| n <= wit_contracts::cache::NAMED_TEXT_BYTES) =>
        {
            anyhow::bail!("{err}. Use wit cat --lines START-END or wit rg with this file path")
        }
        Err(err) => Err(err.into()),
    }
}

/// Memory-backend twin of [`crate::gitops::ops::walk_text_blobs`]: visit every
/// text blob under the filters in path order; `visit` returns `false` to stop.
pub async fn walk_memory_text_blobs<C: GitHubHttpClient + 'static>(
    snap: &MemorySnapshot<C>,
    opts: &BlobWalkOptions,
    visit: impl FnMut(&str, &str) -> anyhow::Result<bool>,
) -> anyhow::Result<()> {
    walk_memory_text_blobs_filtered(snap, opts, |_| true, usize::MAX, visit).await?;
    Ok(())
}

/// Apply type/language filters before issuing requests. Returns true if the
/// file limit prevented examining additional eligible paths.
pub async fn walk_memory_text_blobs_filtered<C: GitHubHttpClient + 'static>(
    snap: &MemorySnapshot<C>,
    opts: &BlobWalkOptions,
    accepts: impl Fn(&str) -> bool,
    limit: usize,
    visit: impl FnMut(&str, &str) -> anyhow::Result<bool>,
) -> anyhow::Result<bool> {
    walk_memory_with_report(
        snap,
        opts,
        accepts,
        limit,
        &mut ScanReport::default(),
        visit,
    )
    .await
}

/// Apply the same path restrictions when selecting candidates and when
/// scanning them. Rejected paths do not consume the file budget.
pub fn memory_path_filter(opts: &BlobWalkOptions) -> anyhow::Result<impl Fn(&str) -> bool + '_> {
    let ignore = IgnoreMatcher::new(&opts.ignore)?;
    let matches = path_glob(opts.glob.as_deref())?;
    Ok(move |path: &str| {
        path_under_prefix(path, opts.path_prefix.as_deref().unwrap_or(""))
            && !ignore.is_ignored(path)
            && matches(path)
            && opts.go_target.is_none_or(|target| target.candidate(path))
    })
}

pub async fn walk_memory_with_report<C: GitHubHttpClient + 'static>(
    snap: &MemorySnapshot<C>,
    opts: &BlobWalkOptions,
    accepts: impl Fn(&str) -> bool,
    limit: usize,
    report: &mut ScanReport,
    mut visit: impl FnMut(&str, &str) -> anyhow::Result<bool>,
) -> anyhow::Result<bool> {
    let ignore = IgnoreMatcher::new(&opts.ignore)?;
    let prefix = snap
        .resolve_path_filtered(opts.path_prefix.as_deref().unwrap_or(""), |p| {
            !ignore.is_ignored(p)
        })
        .await?;
    let scoped = BlobWalkOptions {
        path_prefix: Some(prefix),
        ..opts.clone()
    };
    let allowed = memory_path_filter(&scoped)?;
    let entries = snap.walk_entries().into_iter().filter(|entry| {
        entry.kind == EntryKind::File && allowed(&entry.path) && accepts(&entry.path)
    });
    let mut max = snap.limits().max_blob_bytes;
    if opts.max_bytes > 0 {
        max = max.min(opts.max_bytes as u64);
    }
    scan_text(
        snap,
        entries,
        limit,
        max,
        opts.go_target,
        report,
        |path, _, text, _| visit(path, text),
    )
    .await
}

/// Bound in-flight requests, preserve path order, and drop pending futures
/// on early exit. Apply target constraints before charging the parse limit.
pub(crate) async fn scan_text<C: GitHubHttpClient + 'static>(
    snap: &MemorySnapshot<C>,
    entries: impl Iterator<Item = wit_snapshot::WalkEntry>,
    mut remaining: usize,
    max: u64,
    go_target: Option<crate::go_target::GoTarget>,
    report: &mut ScanReport,
    mut visit: impl FnMut(&str, &str, &str, &mut ScanReport) -> anyhow::Result<bool>,
) -> anyhow::Result<bool> {
    use wit_snapshot::SnapshotError;
    let mut entries = entries.peekable();
    while entries.peek().is_some() {
        if remaining == 0 {
            return Ok(true);
        }
        let mut batch = Vec::new();
        let mut budget = snap.limits().memory_budget_bytes.min(2 * 1024 * 1024);
        while let Some(entry) = entries.peek() {
            if entry.size.is_some_and(|size| size > max) {
                // Earlier reads may be binary or stop the scan. Report skips
                // in traversal order and never beyond the last visited path.
                if !batch.is_empty() {
                    break;
                }
                report.skip(&entry.path, SkipReason::Oversized);
                entries.next();
                continue;
            }
            let size = entry.size.unwrap_or(max) as usize;
            if !batch.is_empty() && (batch.len() >= remaining.min(32) || size > budget) {
                break;
            }
            budget = budget.saturating_sub(size);
            batch.push(entries.next().unwrap());
        }
        snap.prefetch_files(&batch).await?;
        let mut reads = stream::iter(batch)
            .map(|entry| async move {
                // Look up by indexed path. Looking up each size by SHA
                // would rescan the full tree once per file.
                let text = snap.read_limited(&entry.path, max).await;
                (entry.path, text)
            })
            .buffered(4);
        while let Some((path, text)) = reads.next().await {
            let file = match text {
                Ok(file) => file,
                Err(SnapshotError::BinaryFile(_)) => {
                    report.skip(&path, SkipReason::Binary);
                    continue;
                }
                Err(SnapshotError::OversizedBlob(_)) => {
                    report.skip(&path, SkipReason::Oversized);
                    continue;
                }
                Err(error) => {
                    return Err(anyhow::Error::new(error).context(format!("could not read {path}")));
                }
            };
            if go_target.is_some_and(|target| !target.accepts(&path, &file.text, report)) {
                continue;
            }
            remaining -= 1;
            if !visit(&path, &file.blob_sha, &file.text, report)? {
                return Ok(false);
            }
        }
    }
    Ok(false)
}

/// Preserve exact source terminators for CLI output. In particular, a
/// single blank line and no lines at all are different results.
pub fn preview_text(
    content: &str,
    count: usize,
    tail: bool,
    from: Option<usize>,
    number: bool,
) -> String {
    use std::fmt::Write;
    let preview = wit_contracts::lines::preview(content.as_bytes(), tail, count, from);
    let selected = &content[preview.start..preview.stop];
    if !number {
        return selected.to_string();
    }
    let mut output = String::new();
    for (index, line) in selected.split_inclusive('\n').enumerate() {
        write!(output, "{:>6}  {line}", preview.skipped + index + 1).unwrap();
    }
    output
}

// The public text helpers historically omit the final line terminator.
fn preview_body(mut text: String) -> String {
    if text.ends_with('\n') {
        text.pop();
        if text.ends_with('\r') {
            text.pop();
        }
    }
    text
}

pub fn head_from_text(content: &str, count: usize, number: bool) -> String {
    preview_body(preview_text(content, count, false, None, number))
}

pub fn tail_from_text(
    content: &str,
    count: usize,
    from_line: Option<usize>,
    number: bool,
) -> String {
    preview_body(preview_text(content, count, true, from_line, number))
}

/// Filter snapshot list/tree paths by `--ignore` (same semantics as disk).
pub fn filter_ignored_paths<I, S>(paths: I, ignore_patterns: &[String]) -> anyhow::Result<Vec<S>>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let ignore_matcher = IgnoreMatcher::new(ignore_patterns)?;
    Ok(paths
        .into_iter()
        .filter(|path| !ignore_matcher.is_ignored(path.as_ref()))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gitops::ops::GrepOptions;
    use std::sync::Arc;
    use wit_snapshot::{
        MemoryBackendLimits, ReqwestGitHubClient, SnapshotResult, snapshot_from_tree_json,
    };

    fn fixture_snapshot() -> MemorySnapshot<ReqwestGitHubClient> {
        let tree = serde_json::json!({
            "sha": "treesha",
            "truncated": false,
            "tree": [
                {"path": "README.md", "mode": "100644", "type": "blob", "sha": "blob-readme", "size": 24},
                {"path": "src/lib.rs", "mode": "100644", "type": "blob", "sha": "blob-lib", "size": 28},
                {"path": "ignored/tmp.log", "mode": "100644", "type": "blob", "sha": "blob-log", "size": 8}
            ]
        })
        .to_string();
        let client = ReqwestGitHubClient::new("http://127.0.0.1:9", None).unwrap();
        let snap = snapshot_from_tree_json(
            Arc::new(client),
            "owner/repo",
            "main",
            "abc123",
            "treesha",
            &tree,
            MemoryBackendLimits::default(),
        )
        .unwrap();
        snap.preload_blob(
            "blob-readme",
            b"Hello World\nSecond line\nThird line\n".to_vec(),
        )
        .unwrap();
        snap.preload_blob("blob-lib", b"pub fn answer() -> u8 {\n    42\n}\n".to_vec())
            .unwrap();
        snap.preload_blob("blob-log", b"noise\n".to_vec()).unwrap();
        snap
    }

    #[test]
    fn head_and_tail_from_text_number_lines() {
        let text = "a\nb\nc\nd\n";
        assert_eq!(head_from_text(text, 2, false), "a\nb");
        assert_eq!(head_from_text(text, 2, true), "     1  a\n     2  b");
        assert_eq!(tail_from_text(text, 2, None, false), "c\nd");
        assert_eq!(tail_from_text(text, 2, None, true), "     3  c\n     4  d");
        assert_eq!(tail_from_text(text, 10, Some(2), false), "b\nc\nd");
    }

    #[tokio::test]
    async fn grep_memory_snapshot_finds_matches_and_respects_ignore() {
        let snap = fixture_snapshot();
        let opts = GrepOptions::new()
            .ignore_case(true)
            .ignore(vec!["ignored/**".to_string()]);
        let result = grep_memory_snapshot(&snap, "hello", &opts).await.unwrap();
        match result {
            GrepResult::Matches(matches) => {
                assert!(!matches.is_empty());
                assert!(matches.iter().all(|m| m.path == "README.md"));
                assert!(matches.iter().any(|m| m.content.contains("Hello")));
            }
            other => panic!("expected matches, got {other:?}"),
        }

        let files = grep_memory_snapshot(
            &snap,
            "answer",
            &GrepOptions::new().files_with_matches(true),
        )
        .await
        .unwrap();
        match files {
            GrepResult::Files(paths) => assert_eq!(paths, vec!["src/lib.rs".to_string()]),
            other => panic!("expected files, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn symlink_search_finds_the_command_once_at_the_destination_without_a_retry() {
        let snap = snapshot_from_tree_json(
            Arc::new(ReqwestGitHubClient::new("http://127.0.0.1:9", None).unwrap()),
            "o/r",
            "main",
            "commit",
            "root",
            r#"{"tree":[
                {"path":"Makefile","type":"blob","mode":"120000","sha":"link"},
                {"path":"build/root/Makefile","type":"blob","mode":"100644","sha":"target"}
            ]}"#,
            Default::default(),
        )
        .unwrap();
        let destination = "build/root/Makefile";
        snap.preload_blob("link", destination.as_bytes().to_vec())
            .unwrap();
        snap.preload_blob(
            "target",
            format!("{}\thack/make-rules/test.sh\n", "\n".repeat(191)).into_bytes(),
        )
        .unwrap();
        for paths in [
            vec![],
            vec!["Makefile".into()],
            vec!["Makefile".into(), destination.into()],
        ] {
            let opts = GrepOptions::new().paths(paths);
            let GrepResult::Matches(hits) =
                grep_memory_snapshot(&snap, "hack/make-rules/test", &opts)
                    .await
                    .unwrap()
            else {
                panic!()
            };
            assert_eq!(hits.len(), 1);
            assert_eq!(
                (hits[0].path.as_str(), hits[0].line_number),
                (destination, 192)
            );
        }
        for excluded in ["Makefile", "build/root"] {
            let ignore = vec![excluded.into()];
            let opts = GrepOptions::new()
                .paths(vec!["Makefile".into()])
                .ignore(ignore.clone());
            assert!(grep_memory_snapshot(&snap, "test", &opts).await.is_err());
            assert!(read_memory_text(&snap, "Makefile", &ignore).await.is_err());
        }
    }

    #[tokio::test]
    async fn named_large_file_search_is_opted_into_by_path_not_matching_tree_size() {
        let file = "src/source.txt";
        let body = format!("{}\nneedle\n", "x".repeat(1 << 20));
        let snap = snapshot_from_tree_json(
            Arc::new(ReqwestGitHubClient::new("http://127.0.0.1:9", None).unwrap()),
            "o/r",
            "main",
            "abc",
            "tree",
            &serde_json::json!({"tree":[
                {"type":"tree","path":"src","sha":"directory"},
                {"type":"blob","path":file,"sha":"large","size":body.len()},
                {"type":"blob","path":"alias","mode":"120000","sha":"link","size":file.len()}
            ]})
            .to_string(),
            Default::default(),
        )
        .unwrap();
        snap.preload_blob("large", body.into_bytes()).unwrap();
        snap.preload_blob("link", file.as_bytes().to_vec()).unwrap();
        for (paths, expected) in [
            (vec![], false),
            (vec!["src".into()], false),
            (vec!["src".into(), file.into()], false),
            (vec![file.into()], true),
            (vec!["alias".into()], true),
        ] {
            let mut report = ScanReport::new(true);
            let opts = GrepOptions::new().paths(paths);
            let hits = grep_memory_with_report(&snap, "needle", &opts, &mut report)
                .await
                .unwrap();
            let GrepResult::Matches(items) = hits else {
                panic!()
            };
            let coverage = report.coverage(false, items.len());
            assert_eq!(coverage.complete, expected, "{:?}", opts.paths);
            if expected {
                assert_eq!(items.len(), 1);
                assert_eq!((items[0].path.as_str(), items[0].line_number), (file, 2));
            } else {
                assert!(items.is_empty());
                assert_eq!(coverage.oversized, 1);
            }
        }
    }

    #[tokio::test]
    async fn read_memory_text_honors_ignore() {
        let snap = fixture_snapshot();
        let err = read_memory_text(&snap, "ignored/tmp.log", &["ignored/**".to_string()])
            .await
            .expect_err("ignored path must fail");
        assert!(err.to_string().contains("excluded by --ignore"));
        let text = read_memory_text(&snap, "README.md", &[]).await.unwrap();
        assert!(text.starts_with("Hello World"));
    }

    #[derive(Default)]
    struct MockReads {
        calls: std::sync::Mutex<Vec<String>>,
        active: std::sync::atomic::AtomicUsize,
        peak: std::sync::atomic::AtomicUsize,
    }

    impl GitHubHttpClient for MockReads {
        async fn get_json(&self, path: &str) -> SnapshotResult<(u16, String)> {
            use std::sync::atomic::Ordering::SeqCst;
            let sha = path.rsplit('/').next().unwrap();
            self.calls.lock().unwrap().push(sha.into());
            let active = self.active.fetch_add(1, SeqCst) + 1;
            self.peak.fetch_max(active, SeqCst);
            tokio::task::yield_now().await;
            self.active.fetch_sub(1, SeqCst);
            match sha {
                "fail" => Ok((429, "rate limit".into())),
                "bin" => Ok((
                    200,
                    r#"{"size":1,"encoding":"base64","content":"AA=="}"#.into(),
                )),
                _ => Ok((
                    200,
                    r#"{"size":3,"encoding":"utf-8","content":"hit"}"#.into(),
                )),
            }
        }
    }

    fn read_fixture(paths: &[&str]) -> (Arc<MockReads>, MemorySnapshot<MockReads>) {
        let client = Arc::new(MockReads::default());
        let tree: Vec<_> = paths
            .iter()
            .map(|path| {
                serde_json::json!({
                    "type":"blob", "path":path, "sha":path.split('.').next().unwrap(),
                    "size": if path.starts_with("large") { 2_000_000 } else { 3 }
                })
            })
            .collect();
        let snap = snapshot_from_tree_json(
            Arc::clone(&client),
            "o/r",
            "main",
            "abc",
            "tree",
            &serde_json::json!({"tree":tree}).to_string(),
            MemoryBackendLimits::default(),
        )
        .unwrap();
        (client, snap)
    }

    #[tokio::test]
    async fn bounded_ordered_reads_and_real_failures() {
        let (client, snap) =
            read_fixture(&["large.rs", "e.rs", "d.rs", "bin.rs", "a.rs", "c.rs", "b.rs"]);
        let result =
            grep_memory_snapshot(&snap, "hit", &GrepOptions::new().files_with_matches(true))
                .await
                .unwrap();
        let GrepResult::Files(paths) = result else {
            panic!()
        };
        assert_eq!(paths, ["a.rs", "b.rs", "c.rs", "d.rs", "e.rs"]);
        assert_eq!(client.peak.load(std::sync::atomic::Ordering::SeqCst), 4);
        assert_eq!(client.calls.lock().unwrap().len(), 6);

        let (_, snap) = read_fixture(&["a.rs", "fail.rs"]);
        let err = grep_memory_snapshot(&snap, "hit", &GrepOptions::new())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("fail.rs"));
        assert!(matches!(
            err.downcast_ref::<wit_snapshot::SnapshotError>(),
            Some(wit_snapshot::SnapshotError::RateLimited(_))
        ));
        let err = walk_memory_text_blobs(&snap, &BlobWalkOptions::default(), |_, _| Ok(true))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("fail.rs"));
    }

    #[tokio::test]
    async fn no_false_skips_after_an_early_stop_or_downloads_of_other_targets() {
        let (client, snap) = read_fixture(&["a_windows.go", "b_test.go", "c_linux.go", "large.go"]);
        let mut opts = GrepOptions::new().max_count(1);
        opts.go_target = Some("linux".parse().unwrap());
        let mut report = ScanReport::new(true);
        grep_memory_with_report(&snap, "hit", &opts, &mut report)
            .await
            .unwrap();
        assert!(report.stopped);
        assert_eq!(report.coverage(false, 1).skipped_files, 0);
        assert_eq!(client.calls.lock().unwrap().as_slice(), &["c_linux"]);
    }

    #[tokio::test]
    async fn report_eligible_skips_only_and_do_not_fetch_large_files() {
        let (client, snap) = read_fixture(&["large.rs", "large.md", "bin.rs", "ok.rs"]);
        let mut report = ScanReport::new(true);
        let result = grep_memory_with_report(
            &snap,
            "absent",
            &GrepOptions::new().glob(Some("*.rs".into())),
            &mut report,
        )
        .await
        .unwrap();
        assert!(matches!(result, GrepResult::Matches(hits) if hits.is_empty()));
        let coverage = report.coverage(false, 0);
        assert!(!coverage.complete);
        assert_eq!((coverage.oversized, coverage.binary), (1, 1));
        let paths = coverage
            .skipped_paths
            .iter()
            .map(|p| p.path.as_str())
            .collect::<Vec<_>>();
        assert!(paths.contains(&"large.rs") && paths.contains(&"bin.rs"));
        assert_eq!(client.calls.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn filters_and_limits_are_applied_before_fetching() {
        let (client, snap) = read_fixture(&["a.md", "b.rs", "c.rs", "fail.rs", "src/lib.rs"]);
        grep_memory_snapshot(&snap, "hit", &GrepOptions::new().max_count(0))
            .await
            .unwrap();
        assert!(client.calls.lock().unwrap().is_empty());
        let walk = BlobWalkOptions {
            ignore: vec!["b.rs".into()],
            ..Default::default()
        };
        let truncated = walk_memory_text_blobs_filtered(
            &snap,
            &walk,
            |p| p.ends_with(".rs"),
            1,
            |path, _| {
                assert_eq!(path, "c.rs");
                Ok(true)
            },
        )
        .await
        .unwrap();
        assert!(truncated);
        assert_eq!(*client.calls.lock().unwrap(), ["c"]);
        let err = ensure_memory_paths_exist(&snap, &["lib.rs".into()]).unwrap_err();
        assert!(err.to_string().contains("Did you mean: src/lib.rs?"));
    }

    #[tokio::test]
    async fn long_line_excerpts_in_memory_keep_flags_line_numbers_and_context() {
        let (_, snap) = read_fixture(&["bundle.js"]);
        let pad = "x".repeat(80_000);
        let line = format!("{pad} minimumResultsForSearch:17; {pad}");
        let content = format!("{pad}\r\n{line}\r\nshort\r\n");
        snap.preload_blob("bundle", content.into_bytes()).unwrap();
        let mut opts = GrepOptions::new()
            .ignore_case(true)
            .word_regexp(true)
            .context(1);
        for full_lines in [false, true] {
            opts.full_lines = full_lines;
            let GrepResult::Matches(rows) =
                grep_memory_snapshot(&snap, "minimumresultsforsearch", &opts)
                    .await
                    .unwrap()
            else {
                panic!("expected source lines")
            };
            assert_eq!(rows.len(), 3);
            assert!(rows[0].is_context && !rows[1].is_context && rows[2].is_context);
            assert_eq!(rows[1].line_number, 2);
            assert_eq!(rows[2].content, "short");
            if full_lines {
                assert_eq!(rows[0].content, pad);
                assert_eq!(rows[1].content, line);
            } else {
                assert!(rows[0].content.ends_with("[…]"));
                assert!(rows[1].content.contains("minimumResultsForSearch:17;"));
                assert!(rows[1].content.len() < 300);
            }
        }
    }
}
