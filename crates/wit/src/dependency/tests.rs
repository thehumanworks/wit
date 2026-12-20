use super::*;
use crate::operations::{
    Freshness, OpenArgs, OperationContext, ReadArgs, ReadFormat, ReadResponse, WitOperations,
};
use serde_json::json;
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";
const FORK: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const LOCK: &str = r#"version = 4

[[package]]
name = "consumer"
version = "0.1.0"
dependencies = ["shared-lib 0.9.3"]

[[package]]
name = "shared-lib"
version = "0.8.6"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "shared-lib"
version = "0.9.3"
source = "git+https://github.com/fork/repo.git?rev=old#aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"

[[package]]
name = "shared-lib"
version = "0.10.1"
source = "git+https://example.org/another/git#bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
"#;

fn select(name: &str, lock: &str, consumer: Option<&Consumer>) -> Result<Candidate> {
    let query = Query::parse(name)?;
    choose(
        &query,
        cargo::candidates(&query, "Cargo.lock", lock, consumer)?,
    )
}

#[test]
fn locked_fragment_wins_over_the_requested_reference() {
    let row = select("shared_lib::foo@0.9.3", LOCK, None).unwrap();
    assert_eq!(row.package, "shared-lib");
    assert_eq!(row.line, 16);
    assert!(LOCK.lines().nth(row.line - 1).unwrap().contains(FORK));
    let pin = git(row.source.strip_prefix("git+").unwrap()).unwrap();
    assert_eq!(pin.repo, "fork/repo");
    assert_eq!(pin.revision, FORK);
    let ssh = git(&format!("ssh://git@github.com/o/r.git?branch=next#{SHA}")).unwrap();
    assert_eq!(ssh.repo, "o/r");
    assert_eq!(ssh.revision, SHA);
}

#[test]
fn unsupported_local_and_duplicate_sources_still_count_as_competitors() {
    let error = select("shared_lib", LOCK, None).unwrap_err().to_string();
    for expected in ["ambiguous", "0.9.3", "0.10.1", "0.8.6"] {
        assert!(error.contains(expected));
    }
    assert!(select("shared-lib@0.9.3", &LOCK.replace("0.10.1", "0.9.3"), None).is_err());
    assert!(
        select(
            "shared-lib@0.9.3",
            &LOCK
                .replace("consumer", "shared-lib")
                .replace("0.1.0", "0.9.3"),
            None
        )
        .is_err()
    );
    assert!(select("shared-lib@0.7.3", LOCK, None).is_err());
    assert!(select("unknown", LOCK, None).is_err());
    assert!(select("a", "[[package]]\nname = 'a'", None).is_err());
    let query = Query::parse("shared_lib@0.9.3").unwrap();
    let mut rows = cargo::candidates(&query, "lib/Cargo.lock", LOCK, None).unwrap();
    rows.extend(cargo::candidates(&query, "test/Cargo.lock", LOCK, None).unwrap());
    assert!(choose(&query, rows).is_err());
}

#[test]
fn use_the_consumers_own_edge_even_when_multiple_versions_satisfy_the_manifest() {
    let text = r#"[package]
name = "consumer"
[target.'cfg(unix)'.dependencies]
renamed = { workspace = true }
"#;
    let root = r#"[workspace.dependencies]
renamed = { package = "shared-lib", version = "*" }
"#;
    let context = Consumer::parse("renamed", "app/Cargo.toml", text, Some(root)).unwrap();
    assert_eq!(
        select("renamed", LOCK, Some(&context)).unwrap().version,
        "0.9.3"
    );
    assert!(select("renamed@0.8.6", LOCK, Some(&context)).is_err());
    assert!(Consumer::parse("renamed", "app/Cargo.toml", text, None).is_err());
    assert!(Consumer::parse("not_a_dependency", "app/Cargo.toml", text, Some(root)).is_err());
    let stale = LOCK.replace(
        "dependencies = [\"shared-lib 0.9.3\"]",
        "dependencies = [\"unrelated\"]",
    );
    assert!(select("renamed", &stale, Some(&context)).is_err());
}

#[test]
fn only_exact_public_github_sources_and_safe_names_are_accepted() {
    for bad in [
        "https://github.com/o/r",
        "https://github.com/o/r#branch",
        "https://github.com/o/r#abcd123",
        "https://github.com/o/r#deadbeef#other",
    ] {
        assert!(git(bad).is_err());
    }
    for url in [
        "http://github.com/o/r",
        "https://github.com.example/o/r",
        "https://github.com@host/o/r",
        "https://token@github.com/o/r",
        "https://github.com/../repo",
        "https://github.com/o/r/more",
        "https://github.com/org/%2F",
        "ssh://evil/o/r",
    ] {
        assert!(git(&format!("{url}#{SHA}")).is_err());
    }
    for name in [
        "",
        "::name",
        "a::",
        "name@",
        "name@latest",
        "../x",
        "x y",
        "x@1.0.0/other",
    ] {
        assert!(Query::parse(name).is_err());
    }
    for path in [
        "../Cargo.lock",
        "/tmp/Cargo.lock",
        "x//y",
        "a\nb",
        "a/./b",
        "a\\b",
    ] {
        assert!(!valid_path(path));
    }
}

fn options(name: &str) -> OpenArgs {
    OpenArgs {
        repo: "user/consumer".into(),
        reference: Some(SHA.into()),
        freshness: Freshness::AllowStale,
        dependency: Some(name.into()),
        from: Some("Cargo.lock".into()),
    }
}

async fn fixture(sha: &str) -> (MockServer, WitOperations) {
    let server = MockServer::start().await;
    let target = format!("/repos/fork/repo/commits/{FORK}");
    let parent = format!("/repos/user/consumer/commits/{SHA}");
    for (route, body) in [
        (
            "/repos/user/consumer",
            json!({"private":false,"default_branch":"main"}),
        ),
        (&parent, json!({"sha":SHA,"commit":{"tree":{"sha":"tree"}}})),
        (
            "/repos/user/consumer/git/trees/tree",
            json!({"truncated":false,"tree":[
                {"type":"blob","path":"Cargo.lock","sha":"lock","size":LOCK.len()}
            ]}),
        ),
        (
            "/repos/user/consumer/git/blobs/lock",
            json!({"encoding":"utf-8","size":LOCK.len(),"content":LOCK}),
        ),
        (
            "/repos/fork/repo",
            json!({"private":false,"default_branch":"main"}),
        ),
        (&target, json!({"sha":sha,"commit":{"tree":{"sha":"root"}}})),
        (
            "/repos/fork/repo/git/trees/root",
            json!({"truncated":false,"tree":[
                {"type":"blob","path":"file","sha":"source","size":3}
            ]}),
        ),
        (
            "/repos/fork/repo/git/blobs/source",
            json!({"encoding":"utf-8","size":3,"content":"ok\n"}),
        ),
    ] {
        Mock::given(path(route))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
    }
    let client = ReqwestGitHubClient::new(server.uri(), None).unwrap();
    (server, WitOperations::with_memory_github_client(client))
}

#[tokio::test]
async fn open_returns_reusable_target_snapshot_and_consumer_evidence() {
    let (server, ops) = fixture(FORK).await;
    let ctx = OperationContext::default();
    let result = ops.open(&ctx, options("shared_lib@0.9.3")).await.unwrap();
    assert_eq!(result.repo, "fork/repo");
    assert_eq!(result.snapshot_id, format!("fork/repo@{FORK}"));
    let text = crate::mcp_text::agent_text(&json!(result));
    assert_eq!(
        text,
        format!(
            "snapshot_id: fork/repo@{FORK}\nlocked by user/consumer@{SHA}:Cargo.lock:16 shared-lib@0.9.3"
        )
    );
    let proof = result.dependency.unwrap();
    assert_eq!(proof.consumer, format!("user/consumer@{SHA}"));
    assert_eq!((proof.lockfile.as_str(), proof.line), ("Cargo.lock", 16));
    let ReadResponse::Text(file) = ops
        .read(
            &ctx,
            ReadArgs {
                snapshot_id: result.snapshot_id,
                path: "file".into(),
                format: ReadFormat::Text,
                ..Default::default()
            },
        )
        .await
        .unwrap()
    else {
        panic!("expected a text read")
    };
    assert_eq!(file.text, "ok");
    assert_eq!(file.commit_sha, FORK);
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 8);
    assert!(requests.iter().all(|req| req.url.query().is_none()));
}

#[tokio::test]
async fn no_guess_or_repin_on_ambiguous_or_mismatched_sources() {
    let (server, ops) = fixture(SHA).await;
    let ctx = OperationContext::default();
    let mut invalid = options("shared_lib");
    invalid.dependency = None;
    assert!(ops.open(&ctx, invalid).await.is_err());
    assert!(server.received_requests().await.unwrap().is_empty());
    for name in [
        "shared_lib",
        "shared-lib@0.10.1",
        "shared-lib@0.8.6",
        "consumer",
    ] {
        assert!(ops.open(&ctx, options(name)).await.is_err());
    }
    assert!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .all(|r| r.url.path().starts_with("/repos/user/consumer"))
    );
    let error = ops
        .open(&ctx, options("shared_lib@0.9.3"))
        .await
        .unwrap_err();
    assert!(error.contains("could not verify"), "{error}");
}
