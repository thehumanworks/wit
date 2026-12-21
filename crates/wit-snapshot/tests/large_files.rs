//! Native raw Git blob reads. The test repository has no worktree.
#![cfg(feature = "http")]

use serde_json::json;
use std::sync::Arc;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{header, method, path},
};
use wit_snapshot::{
    MemorySnapshot, RepoSnapshot, ReqwestGitHubClient, SnapshotError, snapshot_from_tree_json,
};

const OID: &str = "1111111111111111111111111111111111111111";
const PATH: &str = "src/big.txt";
const MIB: usize = 1 << 20;

fn named(base: String, size: usize) -> MemorySnapshot<ReqwestGitHubClient> {
    let tree = json!({"tree":[
        {"type":"blob","path":PATH,"mode":"100644","sha":OID,"size":size},
        {"type":"blob","path":"small.txt","mode":"100644","sha":"small","size":2}
    ]});
    let snap = snapshot_from_tree_json(
        Arc::new(ReqwestGitHubClient::new(base, None).unwrap()),
        "owner/project",
        "branch",
        "2222222222222222222222222222222222222222",
        "3333333333333333333333333333333333333333",
        &tree.to_string(),
        Default::default(),
    )
    .unwrap();
    snap.preload_blob("small", b"ok".to_vec()).unwrap();
    snap
}

async fn fixture(
    size: usize,
    body: ResponseTemplate,
    count: u64,
) -> (MockServer, MemorySnapshot<ReqwestGitHubClient>) {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/api/v3/repos/owner/project/git/blobs/{OID}")))
        .and(header("accept", "application/vnd.github.raw+json"))
        .and(header("accept-encoding", "identity"))
        .respond_with(body)
        .expect(count)
        .mount(&server)
        .await;
    let snap = named(format!("{}/api/v3", server.uri()), size);
    (server, snap)
}

#[tokio::test]
async fn a_prefix_never_poisons_a_later_read_and_only_whole_files_are_reused() {
    let data = format!("α\r\n\n{}end", "z".repeat(MIB));
    let (_server, snap) = fixture(
        data.len(),
        ResponseTemplate::new(200).set_body_string(&data),
        2,
    )
    .await;
    assert_eq!(snap.source_for_lines(PATH, 2).await.unwrap(), "α\r\n\n");
    let full = snap.read_limited(PATH, 16 * MIB as u64).await.unwrap();
    assert_eq!(full.blob_sha, OID);
    assert_eq!(full.text, data);
    assert_eq!(snap.source_for_lines(PATH, usize::MAX).await.unwrap(), data);
    // Even a cache hit must respect the caller's ordinary limit.
    assert!(matches!(
        snap.read(PATH).await,
        Err(SnapshotError::OversizedBlob(_))
    ));
}

#[tokio::test]
async fn an_uncacheable_file_does_not_evict_a_small_file_or_require_a_larger_cache() {
    let data = "pattern\n".repeat(2 * MIB);
    let (_server, snap) = fixture(
        data.len(),
        ResponseTemplate::new(200).set_body_raw(data, "application/octet-stream"),
        2,
    )
    .await;
    assert_eq!(
        snap.source_for_lines(PATH, usize::MAX).await.unwrap().len(),
        16 * MIB
    );
    assert_eq!(snap.read("small.txt").await.unwrap().text, "ok");
    assert_eq!(snap.source_for_lines(PATH, 1).await.unwrap(), "pattern\n");
}

#[tokio::test]
async fn exceeding_the_named_file_limit_makes_no_request() {
    let server = MockServer::start().await;
    let snap = named(server.uri(), 16 * MIB + 1);
    assert!(matches!(
        snap.source_for_lines(PATH, 1).await,
        Err(SnapshotError::OversizedBlob(_))
    ));
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn raw_reads_fail_closed_on_inconsistent_or_non_text_bodies() {
    let size = MIB + 1;
    for response in [
        ResponseTemplate::new(200).set_body_string("short\n"),
        ResponseTemplate::new(200).set_body_raw(vec![b'x'; size + 1], "application/octet-stream"),
        ResponseTemplate::new(200).set_body_raw(vec![b' '; size], "application/json"),
        ResponseTemplate::new(206).set_body_string("wrong offset\n"),
        ResponseTemplate::new(200)
            .insert_header("content-range", "bytes 0-11/12")
            .set_body_string("x".repeat(size)),
        ResponseTemplate::new(302).insert_header("Location", "/other"),
    ] {
        let (server, snap) = fixture(size, response, 1).await;
        assert!(snap.source_for_lines(PATH, 1).await.is_err());
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }
    for byte in [0, 0xff] {
        let (_server, snap) = fixture(
            size,
            ResponseTemplate::new(200).set_body_raw(vec![byte; size], "application/octet-stream"),
            1,
        )
        .await;
        assert!(matches!(
            snap.source_for_lines(PATH, 1).await,
            Err(SnapshotError::BinaryFile(_))
        ));
    }
    let (_server, snap) = fixture(
        size,
        ResponseTemplate::new(403)
            .insert_header("x-ratelimit-remaining", "0")
            .set_body_string("untrusted content"),
        1,
    )
    .await;
    let err = snap.source_for_lines(PATH, 1).await.unwrap_err();
    assert!(matches!(err, SnapshotError::RateLimited(_)));
    assert!(!err.to_string().contains("untrusted"));
}

#[tokio::test]
async fn finite_source_does_not_wait_for_the_rest_of_a_large_response() {
    use std::io::{BufRead, BufReader, Write};
    use std::sync::mpsc;
    use std::time::Duration;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let snap = named(
        format!("http://{}", listener.local_addr().unwrap()),
        MIB + 1,
    );
    let (tx, rx) = mpsc::channel();
    let server = std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().unwrap();
        let mut request = BufReader::new(&conn);
        let mut line = String::new();
        while request.read_line(&mut line).unwrap() > 0 && line != "\r\n" {
            line.clear();
        }
        write!(conn,"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\nfirst\r\nsecond\n",MIB+1).unwrap();
        // Hold the rest of the response until the client returns. A reader
        // that waits for EOF will instead get an incomplete body error.
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
    });
    let result = snap.source_for_lines(PATH, 2).await;
    tx.send(()).unwrap();
    server.join().unwrap();
    assert_eq!(result.unwrap(), "first\r\nsecond\n");
}

#[tokio::test]
async fn raw_body_must_agree_with_the_tree_even_without_a_length_header() {
    use std::io::{BufRead, BufReader, Write};
    for amount in [MIB, MIB + 2] {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let snap = named(
            format!("http://{}", listener.local_addr().unwrap()),
            MIB + 1,
        );
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            for line in BufReader::new(&stream).lines() {
                if line.unwrap().is_empty() {
                    break;
                }
            }
            // EOF frames the response, so the transport considers it valid.
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
            stream.write_all(&vec![b'a'; amount]).unwrap();
        });
        let error = snap.source_for_lines(PATH, usize::MAX).await.unwrap_err();
        server.join().unwrap();
        assert!(
            error.to_string().contains(if amount == MIB {
                "incomplete"
            } else {
                "exceeds"
            }),
            "{error}"
        );
    }
}
