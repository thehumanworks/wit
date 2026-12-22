//! End-to-end tests through the shared direct MCP / Code Mode operation.
use super::*;
use serde_json::Value;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{path, query_param},
};

const PIN: &str = "0123456789abcdef0123456789abcdef01234567";
const ROOT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const FILE: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const OTHER: &str = "cccccccccccccccccccccccccccccccccccccccc";
const DIR: &str = "dddddddddddddddddddddddddddddddddddddddd";
const LARGE: u64 = 1_000_000;

async fn response(server: &MockServer, suffix: &str, body: Value) {
    Mock::given(path(format!("/repos/o/r{suffix}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .expect(1)
        .mount(server)
        .await;
}

async fn setup(size: u64) -> (MockServer, WitOperations) {
    let server = MockServer::start().await;
    response(
        &server,
        "",
        json!({"private":false,"default_branch":"master","size":size}),
    )
    .await;
    response(
        &server,
        &format!("/commits/{PIN}"),
        json!({"sha":PIN,"commit":{"tree":{"sha":ROOT}}}),
    )
    .await;
    let client = ReqwestGitHubClient::new(server.uri(), Some("fixture-credential".into())).unwrap();
    (server, WitOperations::with_memory_github_client(client))
}

async fn tree(server: &MockServer, oid: &str, entries: Value) {
    response(
        server,
        &format!("/git/trees/{oid}"),
        json!({"sha":oid,"tree":entries,"truncated":false}),
    )
    .await;
}

async fn file(server: &MockServer, oid: &str, text: &str) {
    response(
        server,
        &format!("/git/blobs/{oid}"),
        json!({"sha":oid,"encoding":"utf-8","content":text,"size":text.len()}),
    )
    .await;
}

async fn search(server: &MockServer, term: &str, reply: ResponseTemplate) {
    Mock::given(path("/search/code"))
        .and(query_param("q", format!("{term} repo:o/r")))
        .and(query_param("per_page", "16"))
        .respond_with(reply)
        .expect(1)
        .mount(server)
        .await;
}

fn candidates(paths: &[&str]) -> ResponseTemplate {
    let rows: Vec<_> = paths
        .iter()
        .map(|path| {
            json!({
                "path":path,"repository":{"full_name":"O/R"},
                "sha":OTHER,"url":"https://example.invalid/wrong","html_url":"untrusted"
            })
        })
        .collect();
    ResponseTemplate::new(200).set_body_json(json!({"items":rows,"incomplete_results":false}))
}

fn args(name: &str) -> AstArgs {
    AstArgs {
        snapshot_id: format!("o/r@{PIN}"),
        name: Some(name.into()),
        ..Default::default()
    }
}

#[test]
fn only_bare_or_fully_anchored_ascii_identifiers_can_supply_a_hint() {
    for (pattern, expected) in [
        ("_foo_42", Some("_foo_42")),
        ("^_foo_42$", Some("_foo_42")),
        ("^foo", None),
        ("foo$", None),
        ("f.o", None),
        ("(?i)foo", None),
        ("^(foo|bar)$", None),
        ("foo repo:other/repo", None),
        ("foo.*", None),
    ] {
        let filter = SymbolFilter {
            name: Some(Regex::new(pattern).unwrap()),
            ..Default::default()
        };
        assert_eq!(filter.hint_name(), expected);
    }
}

#[tokio::test]
async fn large_repository_uses_only_valid_paths_and_pinned_tree_sitter_ranges() {
    let (server, ops) = setup(LARGE).await;
    let name = "tcp_sendmsg_locked";
    let mut hits: Vec<_> = [
        "alert/../x.c",
        "./bad.c",
        "unsafe\\x.c",
        "/bad.c",
        "http://bad/x.c",
        "a//x.c",
        "bad\nfile.c",
        "unused.rs",
        "tests/excluded.c",
        "gone.c",
        "net/tcp.c",
        "net/tcp.c",
    ]
    .iter()
    .map(|p| {
        json!({"path":p,"repository":{"full_name":"o/r"},"sha":OTHER,
        "url":"https://example.invalid/other", "text_matches":[{"fragment":"int wrong(void) {}"}]})
    })
    .collect();
    hits.insert(
        0,
        json!({"path":"elsewhere/f.c","repository":{"full_name":"different/repo"}}),
    );
    hits.insert(1, json!({"path":"incomplete/f.c"}));
    search(
        &server,
        name,
        ResponseTemplate::new(200).set_body_json(json!({"items":hits,"incomplete_results":true})),
    )
    .await;
    tree(
        &server,
        ROOT,
        json!([{"path":"net","type":"tree","sha":DIR}]),
    )
    .await;
    tree(
        &server,
        DIR,
        json!([{"path":"tcp.c","type":"blob","sha":FILE}]),
    )
    .await;
    let text = format!(
        "int {name}(void);\n// {name}\n{}int {name}(void) {{\n  return 0;\n}}\n",
        "\n".repeat(1119)
    );
    file(&server, FILE, &text).await;
    let result = ops.dispatch(&OperationContext::default(), "wit_ast", json!({
        "snapshot_id":format!("o/r@{PIN}"), "name":format!("^{name}$"), "kinds":["function"],
        "language":"c", "exclude":["tests/**"], "max_files":1
    })).await.unwrap();
    assert_eq!(result["returned_items"], 1);
    let item = &result["items"][0];
    assert_eq!(item["commit_sha"], PIN);
    assert_eq!(item["blob_sha"], FILE);
    assert_eq!(item["path"], "net/tcp.c");
    assert_eq!(item["start_line"], 1122);
    assert_eq!(item["end_line"], 1124);
    assert_eq!(item["name"], name);
    assert_eq!(result["coverage"]["complete"], false);
    assert_eq!(result["coverage"]["candidates_only"], true);
    let rendered = crate::mcp_text::agent_text(&result);
    assert!(rendered.contains("inconclusive") && rendered.contains("Narrow by path"));
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 6);
    assert!(
        requests
            .iter()
            .all(|r| !r.url.as_str().contains("recursive"))
    );
}

#[tokio::test]
async fn bare_regex_prefers_exact_definition_and_pages_without_repeating_search() {
    let (server, ops) = setup(LARGE).await;
    search(&server, "parse_fn_params", candidates(&["function.rs"])).await;
    tree(
        &server,
        ROOT,
        json!([{"path":"function.rs","type":"blob","sha":FILE}]),
    )
    .await;
    let source = format!(
        "fn parse_fn_params_more() {{ ParserCall(); }}\n{}impl Parser {{\n fn parse_fn_params(&mut self) {{}}\n}}",
        "\n".repeat(684)
    );
    file(&server, FILE, &source).await;
    let ctx = OperationContext::default();
    let mut request = args("parse_fn_params");
    request.max_items = Some(1);
    let first = ops.ast(&ctx, request.clone()).await.unwrap();
    assert_eq!(first.items[0].name, "parse_fn_params");
    assert_eq!(first.items[0].start_line, 687);
    assert_eq!(first.items[0].parent.as_deref(), Some("Parser"));
    assert!(first.has_more && !first.coverage.unwrap().complete);
    request.cursor = first.next_cursor;
    let second = ops.ast(&ctx, request.clone()).await.unwrap();
    assert_eq!(second.items[0].name, "parse_fn_params_more");
    assert!(!second.has_more && !second.coverage.unwrap().complete);
    // A new owner changes the search, but only the syntax at the pin
    // can decide which type actually declares the method.
    for (owner, count) in [("Parser", 1), ("Unrelated", 0)] {
        search(
            &server,
            &format!("{owner} parse_fn_params"),
            candidates(&["function.rs"]),
        )
        .await;
        let lookup = AstArgs {
            snapshot_id: request.snapshot_id.clone(),
            member: Some(format!("{owner}::parse_fn_params")),
            ..Default::default()
        };
        let page = ops.ast(&ctx, lookup).await.unwrap();
        assert_eq!(page.items.len(), count);
        let coverage = page.coverage.unwrap();
        assert!(coverage.candidates_only && !coverage.complete);
    }
    // A typed name that appears only in a comment or at a call site is
    // inconclusive. Candidate views must never become a complete index.
    search(&server, "ParserCall", candidates(&["function.rs"])).await;
    let empty = ops.ast(&ctx, args("^ParserCall$")).await.unwrap();
    assert!(empty.items.is_empty() && !empty.coverage.unwrap().complete);

    // Even the same request and immutable pin cannot continue in a changed
    // set of candidate files after the default branch moves.
    let (changed, fresh) = setup(LARGE).await;
    search(&changed, "parse_fn_params", candidates(&["other.rs"])).await;
    tree(
        &changed,
        ROOT,
        json!([{"path":"other.rs","type":"blob","sha":FILE}]),
    )
    .await;
    assert!(
        fresh
            .ast(&ctx, request)
            .await
            .unwrap_err()
            .contains("cursor")
    );
}

#[tokio::test]
async fn cancellation_drops_the_search_before_any_file_access() {
    let (server, ops) = setup(LARGE).await;
    let context = OperationContext::default();
    let stop = context.cancellation();
    Mock::given(path("/search/code"))
        .respond_with(move |_: &wiremock::Request| {
            stop.cancel();
            candidates(&["wrong.rs"])
        })
        .expect(1)
        .mount(&server)
        .await;
    let error = ops.ast(&context, args("needle")).await.unwrap_err();
    assert!(error.contains("cancelled"));
    assert_eq!(server.received_requests().await.unwrap().len(), 3);
}

#[tokio::test]
async fn scan_fitting_the_filtered_budget_is_exhaustive_and_larger_walk_uses_hints() {
    let (server, ops) = setup(100).await;
    tree(
        &server,
        ROOT,
        json!([
            {"path":"a.rs","type":"blob","sha":OTHER},
            {"path":"z.rs","type":"blob","sha":FILE}
        ]),
    )
    .await;
    file(&server, FILE, "fn needle() {}").await;
    let ctx = OperationContext::default();
    let mut request = args("^needle$");
    request.max_files = Some(1);
    request.globs = vec!["z.rs".into()];
    let full = ops.ast(&ctx, request.clone()).await.unwrap();
    assert!(full.coverage.unwrap().complete);
    search(&server, "needle", candidates(&["z.rs"])).await;
    request.globs.clear();
    let partial = ops.ast(&ctx, request).await.unwrap();
    assert!(partial.coverage.unwrap().candidates_only);
    assert_eq!(partial.items[0].path, "z.rs");
}

#[tokio::test]
async fn unavailable_or_malformed_hints_cannot_turn_truncation_into_absence() {
    for (reply, expected) in [
        (
            ResponseTemplate::new(429).set_body_string("secret"),
            "rate limited",
        ),
        (
            ResponseTemplate::new(200).set_body_string("<bad>"),
            "invalid",
        ),
        (candidates(&[]), "no usable paths"),
    ] {
        let (server, ops) = setup(0).await;
        response(
            &server,
            &format!("/git/trees/{ROOT}"),
            json!({"truncated":true,"tree":[]}),
        )
        .await;
        search(&server, "needle", reply).await;
        let error = ops
            .ast(&OperationContext::default(), args("needle"))
            .await
            .unwrap_err();
        assert!(
            error.contains("inconclusive") && error.contains(expected) && !error.contains("secret"),
            "{error}"
        );
    }
}

#[tokio::test]
async fn search_outage_on_a_large_repository_can_still_leave_an_exhaustive_walk() {
    let (server, ops) = setup(LARGE).await;
    search(&server, "missing", ResponseTemplate::new(403)).await;
    tree(
        &server,
        ROOT,
        json!([{"path":"f.rs","type":"blob","sha":FILE}]),
    )
    .await;
    file(&server, FILE, "fn present() {}").await;
    let page = ops
        .ast(&OperationContext::default(), args("missing"))
        .await
        .unwrap();
    assert!(page.items.is_empty() && page.coverage.unwrap().complete);
}
