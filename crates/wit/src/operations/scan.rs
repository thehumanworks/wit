//! One pass over the selected blobs. A query's first hit precedes all repeat
//! hits. Within each group the order is path, line, then input query order.
//! The cursor counts delivered items in that order, even after byte clipping.
use super::*;
use crate::excerpt;
use wit_contracts::mcp::repeat_in_window;

pub(super) struct SearchWindow<'a> {
    pub queries: &'a [(String, Regex)],
    pub filters: SearchPathFilters,
    pub context_lines: usize,
    pub function_context: bool,
    /// Only search pages promote first hits and stop at the byte budget.
    /// Context ranking requires the complete candidate set up to its cap.
    pub page_bytes: Option<usize>,
    pub offset: usize,
    pub limit: usize,
}

impl SearchPathFilters {
    pub(super) fn accepts(&self, path: &str) -> bool {
        path_has_prefix(path, &self.prefix)
            && self.go_target.is_none_or(|target| target.candidate(path))
            && self.includes.as_ref().is_none_or(|set| set.is_match(path))
            && self.excludes.as_ref().is_none_or(|set| !set.is_match(path))
    }

    pub(super) async fn scan(
        &self,
        context: &OperationContext,
        snapshot: &SnapshotHandle,
        report: &mut ScanReport,
        max_files: usize,
        accepts: impl Fn(&str) -> bool,
        mut visit: impl FnMut(&str, &str, &str, &mut ScanReport) -> Result<bool, String>,
    ) -> Result<(), String> {
        let limit = |file| {
            wit_contracts::cache::text_limit(
                usize::from(!self.prefix.is_empty()),
                self.text_search && file,
                ast::MAX_AST_SOURCE_BYTES as u64,
            )
        };
        if let Some(memory) = snapshot.memory() {
            let exact = memory
                .entry(&self.prefix)
                .is_some_and(|e| e.kind == EntryKind::File);
            let entries = memory.walk_entries().into_iter().filter(|entry| {
                entry.kind == EntryKind::File && self.accepts(&entry.path) && accepts(&entry.path)
            });
            // Share CLI batching and prefetch, including the in-flight limit
            // and indexed path lookup. Cancellation drops the whole batch.
            let stopped = context
                .wait(crate::snapshot::scan_text(
                    memory,
                    entries,
                    max_files,
                    limit(exact),
                    self.go_target,
                    report,
                    |path, oid, text, report| {
                        context.check().map_err(anyhow::Error::msg)?;
                        visit(path, oid, text, report).map_err(anyhow::Error::msg)
                    },
                ))
                .await?
                .map_err(|e| format!("{e:#}"))?;
            report.stopped |= stopped;
        } else {
            let mut scanned = 0;
            let mut blobs = BlobBatch::open(snapshot)?;
            walk_tree(context, snapshot, |entry| {
                if entry.kind != "blob" || !self.accepts(&entry.path) || !accepts(&entry.path) {
                    return Ok(true);
                }
                let max_bytes = limit(entry.path == self.prefix);
                if entry.size.is_some_and(|size| size > max_bytes) {
                    report.skip(&entry.path, SkipReason::Oversized);
                    return Ok(true);
                }
                if !wit_contracts::ast::fits(scanned, 1, 0, max_files) {
                    report.stopped = true;
                    return Ok(false);
                }
                let Some(text) =
                    blobs.text(context, &entry.oid, max_bytes as usize, &entry.path, report)?
                else {
                    return Ok(true);
                };
                if self
                    .go_target
                    .is_some_and(|target| !target.accepts(&entry.path, &text, report))
                {
                    return Ok(true);
                }
                scanned += 1;
                visit(&entry.path, &entry.oid, &text, report)
            })?;
        }

        Ok(())
    }
}

#[derive(Default)]
struct Hits {
    first: Vec<SearchItem>,
    repeats: Vec<(usize, SearchItem)>,
    repeat_count: usize,
    repeat_bytes: usize,
    full: bool,
}

impl SearchWindow<'_> {
    pub async fn scan(
        &self,
        context: &OperationContext,
        snapshot: &SnapshotHandle,
        report: &mut ScanReport,
    ) -> Result<Vec<SearchItem>, String> {
        let mut hits = Hits::default();
        if self.page_bytes.is_some() {
            report.first_hits = vec![None; self.queries.len()];
        }
        self.filters
            .scan(
                context,
                snapshot,
                report,
                usize::MAX,
                |_| true,
                |path, oid, text, report| {
                    self.collect(context, snapshot, path, oid, text, report, &mut hits)
                },
            )
            .await?;

        let first = hits.first.len();
        let repeats = hits
            .repeats
            .into_iter()
            .filter(|(index, _)| repeat_in_window(*index, first, first, self.offset, self.limit))
            .map(|(_, item)| item);
        Ok(hits
            .first
            .into_iter()
            .skip(self.offset)
            .chain(repeats)
            .take(self.limit)
            .collect())
    }

    #[allow(clippy::too_many_arguments)]
    fn collect(
        &self,
        context: &OperationContext,
        snapshot: &SnapshotHandle,
        path: &str,
        oid: &str,
        text: &str,
        report: &mut ScanReport,
        hits: &mut Hits,
    ) -> Result<bool, String> {
        let lines = text.lines().collect::<Vec<_>>();
        let mut functions = None;
        let mut excerpts = HashMap::new();
        let stop = self.offset.saturating_add(self.limit);
        for (i, line) in lines.iter().enumerate() {
            if i % 1024 == 0 {
                context.check()?;
            }
            for (q, (query, regex)) in self.queries.iter().enumerate() {
                let first = report.first_hits.get(q) == Some(&None);
                // Once enough repeats have been seen, only a new term can
                // change this page. Do not materialize or test more repeats.
                if !first && hits.full {
                    continue;
                }
                let Some(found) = regex.find(line) else {
                    continue;
                };
                let index = hits.repeat_count;
                if first {
                    for (slot, (term, _)) in report.first_hits.iter_mut().zip(self.queries) {
                        if term == query {
                            *slot = Some(hits.first.len());
                        }
                    }
                } else {
                    hits.repeat_count += 1;
                }
                if first
                    || repeat_in_window(
                        index,
                        hits.first.len(),
                        report.first_hits.len(),
                        self.offset,
                        self.limit,
                    )
                {
                    let function = if self.function_context {
                        functions
                            .get_or_insert_with(|| ast::Functions::for_file(path, text))
                            .enclosing(i, found.start())
                    } else {
                        None
                    };
                    let (start, end) = match &function {
                        Some(f) => f.window(i),
                        None => wit_contracts::lines::around(
                            lines.len(),
                            i,
                            self.context_lines,
                            self.context_lines,
                        ),
                    };
                    let item = SearchItem {
                        snapshot_id: snapshot.snapshot_id().to_owned(),
                        repo: snapshot.repo().to_owned(),
                        commit_sha: snapshot.commit_sha().to_owned(),
                        path: path.to_owned(),
                        blob_sha: oid.to_owned(),
                        query: query.clone(),
                        match_line: i + 1,
                        start_line: start + 1,
                        end_line: end,
                        function,
                        lines: (start..end)
                            .map(|n| {
                                if lines[n].len() <= excerpt::WIDTH {
                                    return SourceLine::new(n + 1, lines[n].to_owned());
                                }
                                // A context line can later become the hit in an
                                // overlapping window. Render both identically
                                // before the ranker or text view deduplicates.
                                let key = self.page_bytes.map(|_| q);
                                excerpts
                                    .entry((n, key))
                                    .or_insert_with(|| {
                                        let queries = if key.is_some() {
                                            &self.queries[q..=q]
                                        } else {
                                            self.queries
                                        };
                                        SourceLine::search(n + 1, lines[n], queries)
                                    })
                                    .clone()
                            })
                            .collect(),
                    };
                    if first {
                        hits.first.push(item);
                    } else {
                        // Count only repeats that cannot be skipped by this cursor.
                        // Once their raw source exceeds the whole page, retain one
                        // lookahead so narrowing the first item still leaves a cursor.
                        if let Some(bytes) = self.page_bytes
                            && hits.first.len() + index >= self.offset
                        {
                            hits.full = hits.repeat_bytes > bytes;
                            hits.repeat_bytes +=
                                item.lines.iter().map(|line| line.text.len()).sum::<usize>();
                        }
                        hits.repeats.push((index, item));
                    }
                }
                hits.full |= hits.first.len() + hits.repeat_count >= stop;
                if hits.full && report.first_hits.iter().all(Option::is_some) {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}

/// Only long lines need a tighter budget fallback. Keep it and the
/// original literal hit set across overlapping windows, never whole blobs.
#[derive(Debug)]
pub(super) struct Excerpt {
    compact: String,
    exact: Vec<usize>,
}

impl SourceLine {
    pub fn new(line_number: usize, text: String) -> Self {
        Self {
            line_number,
            text,
            excerpt: None,
        }
    }

    fn search(line_number: usize, line: &str, queries: &[(String, Regex)]) -> Self {
        let mut anchors = Vec::new();
        let mut exact = Vec::new();
        for (i, (query, regex)) in queries.iter().enumerate() {
            if let Some(found) = regex.find(line) {
                anchors.push((found.start(), found.end()));
            }
            if line.contains(query) {
                exact.push(i);
            }
        }
        Self::with_matches(line_number, line, &anchors, exact)
    }

    pub(super) fn with_matches(
        line_number: usize,
        line: &str,
        anchors: &[(usize, usize)],
        exact: Vec<usize>,
    ) -> Self {
        if line.len() <= excerpt::WIDTH {
            return Self::new(line_number, line.to_owned());
        }
        // Tight pages can spend less on padding, but should still show
        // any hit that fit in the ordinary excerpt whole.
        let compact_width = anchors
            .iter()
            .map(|(start, end)| end - start)
            .filter(|&len| len <= excerpt::WIDTH)
            .fold(48, usize::max);
        let compact = excerpt::render(line.as_bytes(), anchors, compact_width);
        Self {
            line_number,
            text: excerpt::render(line.as_bytes(), anchors, excerpt::WIDTH),
            excerpt: Some(Arc::new(Excerpt { compact, exact })),
        }
    }

    // Ranking must not score inserted markers or lose literal hits outside
    // the displayed bounds of a regex match.
    pub(super) fn exact(&self, index: usize, query: &str) -> bool {
        match &self.excerpt {
            Some(excerpt) => excerpt.exact.contains(&index),
            None => self.text.contains(query),
        }
    }

    pub(super) fn narrow(lines: &mut [Self]) -> bool {
        let mut changed = false;
        for line in lines {
            if let Some(excerpt) = line.excerpt.take() {
                line.text.clone_from(&excerpt.compact);
                changed = true;
            }
        }
        changed
    }
}

impl SearchItem {
    /// A large enclosing definition need not prevent the actual hit from
    /// fitting. Re-measure the full envelope after each cut.
    pub(super) fn narrow(&mut self) -> bool {
        if SourceLine::narrow(&mut self.lines) {
            return true;
        }
        let Some(function) = &mut self.function else {
            return false;
        };
        if self.lines.len() <= 1 {
            return false;
        }
        let (lo, hi) = wit_contracts::ast::function_window(
            self.start_line,
            self.end_line,
            self.match_line,
            self.lines.len() / 2,
        )
        .expect("a function excerpt always contains its hit");
        function.truncated = true;
        self.lines
            .retain(|line| (lo..=hi).contains(&line.line_number));
        self.start_line = lo;
        self.end_line = hi;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coverage::QueryStatus::*;

    fn fixture(files: &[(&str, &str)]) -> (WitOperations, String) {
        let tree = files
            .iter()
            .enumerate()
            .map(|(i, (path, text))| {
                json!({
                    "type":"blob", "path":path, "sha":format!("blob-{i}"),
                    "size":if path.starts_with("large") { 5_000_000 } else { text.len() }
                })
            })
            .collect::<Vec<_>>();
        let snap = snapshot_from_tree_json(
            Arc::new(ReqwestGitHubClient::new("http://127.0.0.1:9", None).unwrap()),
            "o/r",
            "main",
            "abc",
            "tree",
            &json!({"tree":tree}).to_string(),
            MemoryBackendLimits::default(),
        )
        .unwrap();
        for (i, (path, text)) in files.iter().enumerate() {
            if !path.starts_with("large") {
                snap.preload_blob(format!("blob-{i}"), text.as_bytes().to_vec())
                    .unwrap();
            }
        }
        with_snapshot(snap)
    }

    fn with_snapshot(snap: MemorySnapshot<ReqwestGitHubClient>) -> (WitOperations, String) {
        let ops = WitOperations::with_backend(CliSnapshotBackend::Memory);
        let id = snapshot_id("o/r", &snap.provenance().commit_sha);
        ops.publish_snapshot(
            &OperationContext::default(),
            id.clone(),
            SnapshotRecord::Memory {
                snapshot: Arc::new(wit_snapshot::MemoryPin::from_snapshot(snap)),
                snapshot_id: id.clone(),
            },
        )
        .unwrap();
        (ops, id)
    }

    mod investigation {
        include!("../../tests/fixtures/investigation.rs");
    }

    #[tokio::test]
    async fn navigation_evidence_keeps_distinct_roles_and_pins_across_pages() {
        let (ops, id) = fixture(investigation::FILES);
        let ctx = OperationContext::default();
        let mut args = ContextArgs {
            snapshot_id: id.clone(),
            pair_tests: true,
            queries: vec!["TRAP".into()],
            max_results: Some(1),
            max_bytes: Some(1600),
            ..Default::default()
        };
        for (i, (role, path)) in [
            ("assignment", "pkg/rule.py"),
            ("guard", "pkg/rule.py"),
            ("test", "tests/test_rule.py"),
        ]
        .iter()
        .enumerate()
        {
            let page = ops.context(&ctx, args.clone()).await.unwrap();
            assert_eq!(page.items.len(), 1);
            let item = &page.items[0];
            assert_eq!(item.ranking_reasons, [*role]);
            assert_eq!(item.path, *path);
            assert_eq!(item.snapshot_id, id);
            assert_eq!(item.blob_sha, if i == 2 { "blob-1" } else { "blob-0" });
            assert!(serde_json::to_vec(&page).unwrap().len() <= 1600);
            args.cursor = page.next_cursor;
            assert_eq!(args.cursor.is_some(), i < 2);
            if i == 0 {
                let ordinary = ContextArgs {
                    pair_tests: false,
                    ..args.clone()
                };
                assert!(
                    ops.context(&ctx, ordinary)
                        .await
                        .unwrap_err()
                        .contains("cursor")
                );
            }
        }
        let args = ContextArgs {
            snapshot_id: id,
            traceback: Some(investigation::TRACE.into()),
            include_rendered_text: true,
            ..Default::default()
        };
        let page = ops.context(&ctx, args.clone()).await.unwrap();
        assert_eq!(page.items.len(), 2);
        let value = json!(page);
        let text = crate::mcp_text::agent_text(&value);
        for role in ["last repo frame, line 5", "caller, line 9"] {
            assert!(text.contains(role), "{text}");
            assert!(value["rendered_text"].as_str().unwrap().contains(role));
        }
        assert!(!value.to_string().contains("/home/"));
        assert!(
            ops.context(
                &ctx,
                ContextArgs {
                    queries: vec!["x".into()],
                    ..args.clone()
                }
            )
            .await
            .is_err()
        );
        assert!(
            ops.context(
                &ctx,
                ContextArgs {
                    snapshot_id: "o/r".into(),
                    ..args
                }
            )
            .await
            .unwrap_err()
            .contains("release tag")
        );
    }

    #[tokio::test]
    async fn platform_filters_before_charging_the_parse_limit_and_tracks_uncertainty() {
        let (ops, id) = fixture(investigation::FILES);
        let ctx = OperationContext::default();
        let args = AstArgs {
            snapshot_id: id.clone(),
            go_target: Some("linux/amd64".to_owned()),
            show_skipped: true,
            max_files: Some(1),
            ..Default::default()
        };
        let page = ops.ast(&ctx, args).await.unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].path, "platform/open_unix.go");
        let coverage = page.coverage.unwrap();
        assert_eq!(coverage.unknown_build, 1);
        assert_eq!(coverage.skipped_paths[0].path, "platform/feature.go");
        assert!(!coverage.complete);
        let mut search = SearchCodeArgs {
            snapshot_id: id,
            queries: vec!["OpenFile".into(), "missing".into()],
            go_target: Some("windows".into()),
            show_skipped: true,
            ..Default::default()
        };
        let page = ops.search_code(&ctx, search.clone()).await.unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].path, "platform/open_windows.go");
        assert!(page.coverage.unwrap().complete);
        search.go_target = Some("linux".to_owned());
        let page = ops.search_code(&ctx, search).await.unwrap();
        let value = json!(page);
        assert_eq!(
            value["coverage"]["query_status"],
            json!(["matched", "unknown"])
        );
        assert!(crate::mcp_text::agent_text(&value).contains("unresolved Go build"));
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].path, "platform/open_unix.go");
    }

    #[tokio::test]
    async fn every_first_hit_precedes_repeats_across_item_and_byte_boundaries() {
        let (ops, id) = fixture(&[
            ("a", &"timeout\n".repeat(25)),
            ("b", "retry timeout\nretry\n"),
        ]);
        let context = OperationContext::default();
        for (count, bytes) in [(20, 65536), (1, 4096), (10, 1200)] {
            let mut args = SearchCodeArgs {
                snapshot_id: id.clone(),
                queries: vec!["timeout".into(), "retry".into(), "absent".into()],
                max_results: Some(count),
                max_bytes: Some(bytes),
                context_lines: Some(0),
                ..Default::default()
            };
            let mut hits = Vec::new();
            loop {
                let page = ops.search_code(&context, args.clone()).await.unwrap();
                assert_eq!(
                    serde_json::to_vec(&page).unwrap().len(),
                    page.budget.serialized_bytes
                );
                assert!(page.budget.serialized_bytes <= bytes);
                assert!(!page.items.is_empty());
                let coverage = page.coverage.unwrap();
                assert_eq!(coverage.complete, !page.has_more);
                if hits.is_empty() {
                    let second = if page.returned_items > 1 {
                        Matched
                    } else {
                        Pending
                    };
                    assert_eq!(coverage.query_status, [Matched, second, NoMatch]);
                    if count == 20 {
                        assert_eq!(page.returned_items, 20);
                    }
                    if bytes == 1200 {
                        assert!(page.returned_items < count);
                    }
                }
                hits.extend(
                    page.items
                        .into_iter()
                        .map(|i| (i.path, i.match_line, i.query)),
                );
                assert!(hits.len() <= 28);
                if !page.has_more {
                    break;
                }
                args.cursor = page.next_cursor;
                assert!(args.cursor.is_some());
                let mut changed = args.clone();
                changed.function_context = true;
                assert!(
                    ops.search_code(&context, changed)
                        .await
                        .unwrap_err()
                        .contains("cursor")
                );
            }
            let mut expected = (1..=25)
                .map(|line| ("a".into(), line, "timeout".into()))
                .collect::<Vec<_>>();
            expected.insert(1, ("b".into(), 1, "retry".into()));
            expected.extend([
                ("b".into(), 1, "timeout".into()),
                ("b".into(), 2, "retry".into()),
            ]);
            assert_eq!(hits, expected);
        }
    }

    #[tokio::test]
    async fn a_full_repeat_buffer_still_finds_late_terms_and_resumes_in_order() {
        let text = format!("timeout {}\n", "x".repeat(350)).repeat(15);
        let (ops, id) = fixture(&[("a", &text), ("b", "retry")]);
        let mut args = SearchCodeArgs {
            snapshot_id: id,
            queries: vec!["timeout".into(), "retry".into()],
            max_bytes: Some(1800),
            max_results: Some(1000),
            context_lines: Some(0),
            ..Default::default()
        };
        let mut hits = Vec::new();
        loop {
            let page = ops
                .search_code(&OperationContext::default(), args.clone())
                .await
                .unwrap();
            if hits.is_empty() {
                assert_eq!(page.items[1].query, "retry");
                assert!(page.has_more);
            }
            hits.extend(
                page.items
                    .into_iter()
                    .map(|item| (item.path, item.match_line)),
            );
            assert!(hits.len() <= 16);
            args.cursor = page.next_cursor;
            if args.cursor.is_none() {
                break;
            }
        }
        let mut expected = (1..=15)
            .map(|line| ("a".to_string(), line))
            .collect::<Vec<_>>();
        expected.insert(1, ("b".to_string(), 1));
        assert_eq!(hits, expected);
    }

    #[tokio::test]
    async fn exhausting_an_ast_file_limit_is_distinct_from_finishing_a_page() {
        let (ops, id) = fixture(&[("a.rs", "fn one() {}"), ("b.rs", "fn two() {}")]);
        for (limit, stopped) in [(1, true), (2, false)] {
            let args = AstArgs {
                snapshot_id: id.clone(),
                name: Some("missing".into()),
                max_files: Some(limit),
                ..Default::default()
            };
            let page = ops.ast(&OperationContext::default(), args).await.unwrap();
            assert!(!page.has_more && page.items.is_empty());
            let coverage = page.coverage.unwrap();
            assert_eq!(coverage.complete, !stopped);
            assert_eq!(coverage.file_limit_reached, stopped);
        }
    }

    #[tokio::test]
    async fn declared_member_rejects_mixed_selectors_instead_of_ignoring_them() {
        let (ops, id) = fixture(&[("a.py", "class A:\n    def go(self): pass")]);
        for (key, value) in [
            ("mode", "query"),
            ("query", "(identifier) @id"),
            ("name", "^go$"),
            ("export", "A"),
            ("member", "A.*"),
        ] {
            let mut args = json!({"snapshot_id":id,"member":"A.go"});
            args[key] = json!(value);
            let err = ops
                .dispatch(&OperationContext::default(), "wit_ast", args)
                .await
                .unwrap_err();
            assert!(err.message.contains("member"), "{err:?}");
        }
    }

    #[tokio::test]
    async fn declared_member_filters_before_pagination_and_binds_the_cursor() {
        let (ops, id) = fixture(&[
            (
                "a.py",
                "class Other:\n    def run(self): pass\nclass Job:\n    def run(self): pass\n",
            ),
            ("b.py", "class Job:\n    def run(self): pass\n"),
            ("large.py", ""),
        ]);
        let ctx = OperationContext::default();
        let mut args = json!({"snapshot_id":id,"member":"Job.run","max_items":1,"max_bytes":1400,"show_skipped":true});
        let page = ops.dispatch(&ctx, "wit_ast", args.clone()).await.unwrap();
        assert!(serde_json::to_vec(&page).unwrap().len() <= 1400);
        let first = &page["items"][0];
        assert_eq!(first["parent"], "Job");
        assert_eq!(first["start_line"], 4);
        assert_eq!(first["blob_sha"], "blob-0");
        assert_eq!(first["commit_sha"], "abc");
        assert_eq!(page["has_more"], true);
        args["cursor"] = page["next_cursor"].clone();
        let mut different = args.clone();
        different["member"] = json!("Other.run");
        assert!(
            ops.dispatch(&ctx, "wit_ast", different)
                .await
                .unwrap_err()
                .message
                .contains("cursor")
        );
        let second = ops.dispatch(&ctx, "wit_ast", args).await.unwrap();
        assert_eq!(second["items"][0]["path"], "b.py");
        assert_eq!(second["has_more"], false);
        assert_eq!(second["coverage"]["complete"], false);
        assert_eq!(second["coverage"]["oversized"], 1);
    }

    #[tokio::test]
    async fn named_large_file_pages_retain_the_lookahead_and_blob_identity() {
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};
        let server = MockServer::start().await;
        let commit = "0123456789abcdef0123456789abcdef01234567";
        let blob = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let data = format!("one\nα\r\n\nthree\nfour\nfive\n{}last", ".".repeat(1 << 20));
        let snap = snapshot_from_tree_json(
            Arc::new(ReqwestGitHubClient::new(server.uri(), None).unwrap()),
            "o/r",
            "main",
            commit,
            "tree",
            &json!({"tree":[{"type":"blob","path":"data.txt","sha":blob,"size":data.len()}]})
                .to_string(),
            MemoryBackendLimits::default(),
        )
        .unwrap();
        let (ops, id) = with_snapshot(snap);
        let ctx = OperationContext::default();
        let mut request = json!({"snapshot_id":id,"path":"data.txt","start_line":2,"max_lines":2,"end_line":5,"format":"lines"});
        // A cancellation while the raw GET is pending must not advance
        // the cursor or supply a stale prefix to the next operation.
        {
            let cancelled = OperationContext::default();
            let signal = cancelled.cancellation();
            let _once = Mock::given(path(format!("/repos/o/r/git/blobs/{blob}")))
                .respond_with(move |_: &wiremock::Request| {
                    signal.cancel();
                    ResponseTemplate::new(503)
                })
                .expect(1)
                .mount_as_scoped(&server)
                .await;
            let err = ops
                .dispatch(&cancelled, "wit_read", request.clone())
                .await
                .unwrap_err();
            assert_eq!(err.message, crate::operation_context::OPERATION_CANCELLED);
        }
        Mock::given(path(format!("/repos/o/r/git/blobs/{blob}")))
            .respond_with(ResponseTemplate::new(200).set_body_string(data))
            .expect(2)
            .mount(&server)
            .await;
        for (first, expected, more) in [(2, ["α", ""], true), (4, ["three", "four"], false)] {
            let page = ops
                .dispatch(&ctx, "wit_read", request.clone())
                .await
                .unwrap();
            assert_eq!(
                page["lines"],
                json!([
                    {"line_number":first,"text":expected[0]},
                    {"line_number":first+1,"text":expected[1]}
                ])
            );
            assert_eq!(page["commit_sha"], commit);
            assert_eq!(page["blob_sha"], blob);
            assert_eq!(page["start_line"], first);
            assert_eq!(page["end_line"], first + 1);
            assert_eq!(page["has_more"], more);
            request["cursor"] = page["next_cursor"].clone();
        }
    }

    #[tokio::test]
    async fn named_large_file_search_preserves_cursors_filters_and_ast_limits() {
        let path = "src/spec.rs";
        let text = format!("{}\nfn first() {{}}\nfn second() {{}}", " ".repeat(4 << 20));
        let (ops, id) = fixture(&[(path, &text)]);
        let ctx = OperationContext::default();
        let mut args = SearchCodeArgs {
            snapshot_id: id.clone(),
            queries: vec!["fn ".into()],
            context_lines: Some(0),
            max_results: Some(1),
            path_prefix: Some(path.into()),
            ..Default::default()
        };
        let page = ops.search_code(&ctx, args.clone()).await.unwrap();
        assert!(page.has_more);
        assert_eq!(page.items[0].match_line, 2);
        args.cursor = page.next_cursor;
        let next = ops.search_code(&ctx, args.clone()).await.unwrap();
        assert_eq!(next.items[0].match_line, 3);
        assert!(next.coverage.unwrap().complete);
        args.cursor = None;
        args.exclude = vec![path.into()];
        assert!(
            ops.search_code(&ctx, args.clone())
                .await
                .unwrap()
                .items
                .is_empty()
        );
        args.exclude.clear();
        args.path_prefix = Some("src".into());
        let scope = ops.search_code(&ctx, args).await.unwrap();
        assert_eq!(scope.coverage.unwrap().oversized, 1);
        let ast = ops
            .ast(
                &ctx,
                AstArgs {
                    snapshot_id: id,
                    path: Some(path.into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(ast.coverage.unwrap().oversized, 1);
    }

    #[tokio::test]
    async fn scoped_gaps_distinguish_unknown_from_absent_without_fetching_large_blobs() {
        let (ops, id) = fixture(&[
            ("large.rs", ""),
            ("binary.rs", "x\0"),
            ("src.rs", "fn hit() {}"),
            ("large.py", ""),
        ]);
        let context = OperationContext::default();
        let mut args = SearchCodeArgs {
            snapshot_id: id.clone(),
            queries: vec!["absent".into(), "gone".into()],
            glob: Some("*.rs".into()),
            ..Default::default()
        };
        let page = ops.search_code(&context, args.clone()).await.unwrap();
        assert!(!page.has_more && page.items.is_empty());
        let text = crate::mcp_text::agent_text(&json!(page));
        assert!(text.contains("incomplete search") && text.contains("show_skipped"));
        assert!(!text.contains("large.rs"));
        let coverage = page.coverage.unwrap();
        assert!(!coverage.complete);
        assert_eq!(coverage.query_status, [Unknown, Unknown]);
        assert_eq!((coverage.oversized, coverage.binary), (1, 1));
        args.show_skipped = true;
        let page = ops.search_code(&context, args.clone()).await.unwrap();
        let details = &page.coverage.as_ref().unwrap().skipped_paths;
        assert_eq!(
            details.iter().map(|p| p.path.as_str()).collect::<Vec<_>>(),
            ["binary.rs", "large.rs"]
        );
        assert!(
            crate::mcp_text::agent_text(&json!(page)).contains("skipped (oversized): large.rs")
        );
        args.exclude = vec!["binary.rs".into(), "large.rs".into()];
        let coverage = ops
            .search_code(&context, args)
            .await
            .unwrap()
            .coverage
            .unwrap();
        assert!(coverage.complete);
        assert_eq!(coverage.query_status, [NoMatch, NoMatch]);
        let page = ops
            .ast(
                &context,
                AstArgs {
                    snapshot_id: id.clone(),
                    language: Some("rust".into()),
                    show_skipped: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(page.coverage.unwrap().skipped_files, 2);
        let page = ops
            .context(
                &context,
                ContextArgs {
                    snapshot_id: id,
                    queries: vec!["absent".into()],
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(page.coverage.unwrap().skipped_files, 3);
    }

    #[tokio::test]
    async fn path_details_cannot_overrun_an_empty_page() {
        let names = (0..25)
            .map(|n| format!("large-{n}-{}", "a".repeat(120)))
            .collect::<Vec<_>>();
        let (ops, id) = fixture(&names.iter().map(|s| (s.as_str(), "")).collect::<Vec<_>>());
        for bytes in [1024, 65536] {
            let page = ops
                .search_code(
                    &OperationContext::default(),
                    SearchCodeArgs {
                        snapshot_id: id.clone(),
                        queries: vec!["x".into()],
                        show_skipped: true,
                        max_bytes: Some(bytes),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            assert!(serde_json::to_vec(&page).unwrap().len() <= bytes);
            let coverage = page.coverage.unwrap();
            assert!(coverage.paths_truncated && !coverage.complete);
            assert_eq!(coverage.skipped_files, 25);
            assert!((1..=20).contains(&coverage.skipped_paths.len()));
        }
    }

    #[tokio::test]
    async fn function_context_keeps_the_match_and_marks_both_kinds_of_cut() {
        let source = format!(
            "def outer():\n    def inner():\n{}        return 'needle'\n    return inner()\n",
            "        pass\n".repeat(70)
        );
        let (ops, id) = fixture(&[("f.py", &source), ("x.txt", "needle")]);
        for bytes in [1200, 65536] {
            let page = ops
                .search_code(
                    &OperationContext::default(),
                    SearchCodeArgs {
                        snapshot_id: id.clone(),
                        queries: vec!["needle".into()],
                        function_context: true,
                        max_bytes: Some(bytes),
                        include_rendered_text: true,
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            let item = &page.items[0];
            let f = item.function.as_ref().unwrap();
            assert_eq!((&*f.name, f.start_line, f.end_line), ("inner", 2, 73));
            assert!(f.truncated && page.rendered_text.as_ref().unwrap().contains("truncated"));
            assert!(
                item.lines
                    .iter()
                    .any(|l| l.line_number == 73 && l.text.contains("needle"))
            );
            assert_eq!(item.end_line, 73);
            if bytes == 1200 {
                assert!(item.lines.len() < 60 && page.has_more);
            } else {
                assert_eq!(item.lines.len(), 60);
                assert!(page.items[1].function.is_none());
            }
        }
    }

    #[tokio::test]
    async fn export_pages_keep_both_citations_at_one_pin_and_honor_exclusions() {
        let (ops, id) = fixture(&[
            (
                "pkg/__init__.py",
                "\nfrom .helpers import send as redirect\n",
            ),
            (
                "pkg/helpers.py",
                "class App:\n    def redirect(self): pass\n\ndef send():\n    return 1\n",
            ),
        ]);
        let context = OperationContext::default();
        let mut args = AstArgs {
            snapshot_id: id,
            export: Some("redirect".into()),
            path: Some("pkg/__init__.py".into()),
            max_items: Some(1),
            ..Default::default()
        };
        let first = ops.ast(&context, args.clone()).await.unwrap();
        assert!(first.has_more);
        assert_eq!(first.items[0].start_line, 2);
        assert_eq!(first.items[0].kind, "export");
        args.cursor = first.next_cursor;
        let second = ops.ast(&context, args.clone()).await.unwrap();
        assert!(!second.has_more);
        let item = &second.items[0];
        assert_eq!(item.commit_sha, first.items[0].commit_sha);
        assert_ne!(item.blob_sha, first.items[0].blob_sha);
        assert_eq!(
            (&*item.path, &*item.name, item.start_line, item.end_line),
            ("pkg/helpers.py", "send", 4, 5)
        );
        args.exclude = vec!["**/helpers.py".into()];
        assert!(
            ops.ast(&context, args.clone())
                .await
                .unwrap_err()
                .contains("cursor")
        );
        args.cursor = None;
        let page = ops.ast(&context, args).await.unwrap();
        assert_eq!(page.items[0].unresolved.as_deref(), Some("excluded module"));
        assert!(!page.has_more);
    }

    #[tokio::test]
    async fn long_line_excerpts_carry_source_answers_through_every_search_view() {
        let pad = "🪴λ".repeat(19_000);
        let line = format!("{pad}--bs-backdrop-zindex:1050;{pad}");
        let source = format!("/*! header */\n{line}\n{pad}\n");
        let (ops, id) = fixture(&[("bootstrap.min.css", &source)]);
        let ctx = OperationContext::default();
        for max_bytes in [None, Some(1024)] {
            let search = ops
                .search_code(
                    &ctx,
                    SearchCodeArgs {
                        snapshot_id: id.clone(),
                        queries: vec!["backdrop-zindex".into()],
                        max_bytes,
                        include_rendered_text: max_bytes.is_none(),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            assert_eq!(search.items[0].match_line, 2);
            let context = ops
                .context(
                    &ctx,
                    ContextArgs {
                        snapshot_id: id.clone(),
                        queries: vec!["backdrop-zindex".into()],
                        max_bytes,
                        include_rendered_text: max_bytes.is_none(),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            for value in [json!(search), json!(context)] {
                let item = &value["items"][0];
                assert_eq!(item["snapshot_id"], id);
                assert_eq!(item["repo"], "o/r");
                assert_eq!(item["commit_sha"], "abc");
                assert_eq!(item["blob_sha"], "blob-0");
                assert_eq!(item["path"], "bootstrap.min.css");
                assert_eq!(item["start_line"], 1);
                assert_eq!(item["end_line"], 3);
                assert_eq!(item["lines"][0]["text"], "/*! header */");
                assert_eq!(item["lines"][1]["line_number"], 2);
                let text = item["lines"][1]["text"].as_str().unwrap();
                assert!(text.starts_with("[…]") && text.ends_with("[…]"));
                assert!(text.contains("--bs-backdrop-zindex:1050;") && !text.contains('�'));
                assert!(item["lines"][2]["text"].as_str().unwrap().ends_with("[…]"));
                assert_eq!(value["coverage"]["complete"], true);
                let bytes = serde_json::to_vec(&value).unwrap().len();
                assert_eq!(value["budget"]["serialized_bytes"], bytes);
                assert!(bytes <= max_bytes.unwrap_or(2048));
                assert!(crate::mcp_text::agent_text(&value).contains(text));
                if max_bytes.is_none() {
                    assert!(value["rendered_text"].as_str().unwrap().contains(text));
                }
            }
        }
        let read = ops
            .read(
                &ctx,
                ReadArgs {
                    snapshot_id: id,
                    path: "bootstrap.min.css".into(),
                    start_line: Some(2),
                    end_line: Some(2),
                    format: ReadFormat::Lines,
                    max_bytes: Some(MAX_BUDGET_BYTES),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(json!(read)["lines"][0]["text"], line);
    }

    #[tokio::test]
    async fn long_line_excerpts_survive_merged_windows_and_tight_cursors() {
        let pad = "_".repeat(70_000);
        let source = format!("first\n{pad}first=1;near=2;{pad}last=3;{pad}\n");
        let (ops, id) = fixture(&[("bundle.js", &source)]);
        let ctx = OperationContext::default();
        let queries = vec!["first".into(), "near".into(), "last".into()];
        let context = ops
            .context(
                &ctx,
                ContextArgs {
                    snapshot_id: id.clone(),
                    queries: queries.clone(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let line = &context.items[0].lines[1].text;
        assert_eq!(context.items.len(), 1);
        assert_eq!(line.matches("[…]").count(), 3);
        assert_eq!(line.matches("first=1;near=2;").count(), 1);
        assert!(line.contains("last=3;"));
        assert!(crate::mcp_text::agent_text(&json!(context)).contains(line));

        let mut args = SearchCodeArgs {
            snapshot_id: id.clone(),
            queries,
            max_bytes: Some(1200),
            ..Default::default()
        };
        for (index, expected) in ["first", "near=2;", "last=3;", "first=1;"]
            .iter()
            .enumerate()
        {
            let page = ops.search_code(&ctx, args.clone()).await.unwrap();
            assert_eq!(page.items.len(), 1);
            let line = &page.items[0].lines[1].text;
            assert!(line.contains(expected));
            assert!(page.budget.serialized_bytes <= 1200);
            args.cursor = page.next_cursor;
            assert_eq!(args.cursor.is_some(), index != 3);
        }
        let full = ops
            .search_code(
                &ctx,
                SearchCodeArgs {
                    snapshot_id: id,
                    queries: vec!["first".into()],
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let text = crate::mcp_text::agent_text(&json!(full));
        assert_eq!(text.matches("first=1;").count(), 1);
    }

    #[tokio::test]
    async fn long_line_excerpts_keep_the_matching_function_and_oversize_regex_ends() {
        let pad = "x".repeat(70_000);
        let file = format!("function demo() {{\nreturn '{pad}START{pad}FINISH{pad}';\n}}");
        let (ops, id) = fixture(&[("bundle.js", &file)]);
        let page = ops
            .search_code(
                &OperationContext::default(),
                SearchCodeArgs {
                    snapshot_id: id,
                    queries: vec!["START.*FINISH".into()],
                    function_context: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let item = &page.items[0];
        assert_eq!(item.function.as_ref().unwrap().name, "demo");
        assert_eq!((item.start_line, item.match_line, item.end_line), (1, 2, 3));
        assert!(item.lines[1].text.starts_with("[…]START"));
        assert!(item.lines[1].text.ends_with("FINISH[…]"));
        assert!(item.lines[1].text.len() < 300);
    }

    #[tokio::test]
    async fn long_line_excerpts_anchor_pairing_at_the_ast_reference() {
        let pad = "x".repeat(70_000);
        let source = format!("/* TRAP {pad} */ const TRAP = 42;");
        let mut pair = Pair::new("TRAP").unwrap();
        pair.observe("app.js", "blob", &source);
        let snippets = pair.finish();
        let display = snippets[0].display_lines(false).next().unwrap();
        assert!(display.starts_with("[…]") && display.ends_with("const TRAP = 42;"));
        assert_eq!(snippets[0].display_lines(true).next().unwrap(), source);
        let (ops, id) = fixture(&[("app.js", &source)]);
        let context = ops
            .context(
                &OperationContext::default(),
                ContextArgs {
                    snapshot_id: id,
                    pair_tests: true,
                    queries: vec!["TRAP".into()],
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(context.items[0].lines[0].text, display);
    }

    #[test]
    fn long_line_excerpts_tightening_keeps_fitting_hits_and_original_ranking() {
        let hit = "λ".repeat(80);
        let line = format!("{}{}{}λ+", "_".repeat(500), hit, "_".repeat(500));
        let queries = compile_queries(&["λ+".into(), "[…]".into()]).unwrap();
        let mut row = SourceLine::search(1, &line, &queries);
        assert!(row.exact(0, "λ+"));
        assert!(!row.exact(1, "[…]"));
        assert!(SourceLine::narrow(std::slice::from_mut(&mut row)));
        assert_eq!(row.text, format!("[…]{hit}[…]"));
    }
}
