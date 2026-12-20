//! No HTTP server or filesystem needed. Any unexpected request fails the test.
#![cfg(feature = "http")]

use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use wit_snapshot::{
    EntryKind, GitHubHttpClient, MemoryBackend, MemoryBackendLimits, RepoSnapshot, SnapshotError,
    SnapshotResult,
};

const REPO: &str = "o/repo";
const COMMIT: &str = "1111111111111111111111111111111111111111";
const ROOT: &str = "2222222222222222222222222222222222222222";
const SRC: &str = "3333333333333333333333333333333333333333";
const BLOB: &str = "4444444444444444444444444444444444444444";

struct Client {
    rest: Arc<Mutex<Vec<String>>>,
    root: Value,
    graph: Option<Value>,
}

impl GitHubHttpClient for Client {
    async fn get_json(&self, path: &str) -> SnapshotResult<(u16, String)> {
        let path = path.strip_prefix("/repos/o/repo").unwrap();
        self.rest.lock().unwrap().push(path.to_owned());
        let response = match path {
            "" => json!({"private":false,"default_branch":"main"}),
            "/commits/main" => json!({"sha":COMMIT,"commit":{"tree":{"sha":ROOT}}}),
            _ if path == format!("/git/trees/{ROOT}") => self.root.clone(),
            _ if path == format!("/git/trees/{ROOT}?recursive=1") => {
                json!({"sha":ROOT,"truncated":true,"tree":[]})
            }
            _ if path == format!("/git/trees/{SRC}")
                || path == format!("/git/trees/{SRC}?recursive=1") =>
            {
                json!({"sha":SRC,"truncated":false,"tree":[{"type":"blob","path":"lib.rs","sha":BLOB,"size":3}]})
            }
            _ if path == format!("/git/blobs/{BLOB}") => {
                json!({"encoding":"utf-8","sha":BLOB,"size":3,"content":"ok\n"})
            }
            _ => panic!("unexpected request {path}"),
        };
        Ok((200, response.to_string()))
    }

    async fn file_batch(&self, _: &str, _: &str, _: &[String], _: bool, _: usize) -> Option<Value> {
        self.graph.clone()
    }
}

fn root() -> Value {
    json!({"sha":ROOT,"truncated":false,"tree":[
        {"type":"tree","path":"src","sha":SRC},
        {"type":"blob","path":"src.rs","sha":BLOB,"size":3},
        {"type":"tree","path":"z","sha":ROOT},
        {"type":"commit","path":"tools","sha":COMMIT}
    ]})
}

type Requests = Arc<Mutex<Vec<String>>>;

fn backend(root: Value, graph: Option<Value>, cap: usize) -> (MemoryBackend<Client>, Requests) {
    let rest = Requests::default();
    let client = Client {
        root,
        graph,
        rest: rest.clone(),
    };
    (
        MemoryBackend::new(
            client,
            MemoryBackendLimits {
                max_tree_entries: cap,
                ..Default::default()
            },
        ),
        rest,
    )
}

#[tokio::test]
async fn browse_read_then_scan_never_confuses_a_directory_with_the_full_index() {
    let (backend, rest) = backend(root(), None, 20);
    let pin = backend.pin(REPO, None).await.unwrap();
    assert_eq!(rest.lock().unwrap().len(), 2);
    let shallow = pin.listing("", 1, 100).await.unwrap();
    assert_eq!(shallow.list(None).unwrap().len(), 4);
    assert!(shallow.entry("src/lib.rs").is_none());
    assert_eq!(shallow.entry("tools").unwrap().kind, EntryKind::Submodule);
    assert!(pin.listing("tools", 1, 100).await.is_err());
    assert!(pin.listing("src.rs", 1, 100).await.is_err());
    assert!(pin.listing("missing", 1, 100).await.is_err());
    let prefix = pin.listing("", 4, 1).await.unwrap();
    assert_eq!(prefix.walk_entries()[0].path, "src");
    assert_eq!(
        rest.lock().unwrap().len(),
        3,
        "stop at depth and page boundaries"
    );
    let prefix = pin.listing("", 4, 4).await.unwrap();
    assert_eq!(
        prefix
            .walk_entries()
            .iter()
            .map(|e| e.path.as_str())
            .collect::<Vec<_>>(),
        ["src", "src.rs", "src/lib.rs", "tools"]
    );
    let src = pin.listing("src", 1, 5).await.unwrap();
    assert_eq!(src.list(Some("src")).unwrap()[0].name, "lib.rs");
    assert!(src.entry("src.rs").is_none());
    for path in ["src/lib.rs", "src.rs"] {
        let file = pin.index(&[path.to_owned()]).await.unwrap();
        assert_eq!(file.read(path).await.unwrap().text, "ok\n");
        assert_eq!(file.provenance(), pin.provenance());
    }
    assert_eq!(
        rest.lock().unwrap().len(),
        5,
        "2 metadata, 2 directories and 1 shared blob"
    );
    assert!(matches!(
        pin.index(&[]).await,
        Err(SnapshotError::OversizedTree(_))
    ));
    let subtree = pin.index(&["src".into()]).await.unwrap();
    assert_eq!(subtree.read("src/lib.rs").await.unwrap().text, "ok\n");
    assert!(subtree.entry("src.rs").is_none());
    assert_eq!(rest.lock().unwrap().len(), 7);
}

#[tokio::test]
async fn anonymous_known_files_use_only_their_ancestors() {
    let (backend, rest) = backend(root(), None, 10);
    let index = backend
        .open_paths(REPO, None, &["src/lib.rs".into(), "src.rs".into()])
        .await
        .unwrap();
    assert_eq!(index.read("src/lib.rs").await.unwrap().text, "ok\n");
    assert_eq!(index.read("src.rs").await.unwrap().text, "ok\n");
    let requests = rest.lock().unwrap();
    assert!(requests.iter().all(|p| !p.contains('?')));
    assert_eq!(requests.len(), 5);
}

#[tokio::test]
async fn incomplete_or_inconsistent_directory_is_never_a_successful_empty_listing() {
    let mut duplicate = root();
    duplicate["tree"][1]["path"] = json!("src");
    for (body, cap) in [
        (json!({"truncated":true,"tree":[]}), 10),
        (json!({"tree":[]}), 10),
        (json!({"sha":SRC,"truncated":false,"tree":[]}), 10),
        (
            json!({"truncated":false,"tree":[{"type":"tree","path":"../escape","sha":SRC}]}),
            10,
        ),
        (
            json!({"truncated":false,"tree":[{"type":"blob","path":"private","sha":"x/y"}]}),
            10,
        ),
        (duplicate, 10),
        (root(), 3),
    ] {
        let (backend, _) = backend(body, None, cap);
        let pin = backend.pin(REPO, None).await.unwrap();
        assert!(pin.listing("", 1, 100).await.is_err());
    }
    let (backend, _) = backend(json!({"truncated":false,"tree":[]}), None, 0);
    let empty = backend
        .pin(REPO, None)
        .await
        .unwrap()
        .listing("", 1, 100)
        .await
        .unwrap();
    assert!(empty.list(None).unwrap().is_empty());
}

fn graph() -> Value {
    json!({"data":{"repository":{"isPrivate":false,"object":{
        "oid":COMMIT,"tree":{"oid":ROOT,"entries":[{"type":"tree","name":"src","oid":SRC}]},
        "f0":{"object":{"oid":SRC,"entries":[{"type":"blob","name":"lib.rs","oid":BLOB,"size":3}]}}
    }}}})
}

#[tokio::test]
async fn authenticated_root_and_deep_folder_each_take_one_round_trip() {
    for (path, name) in [("", "src"), ("path/to/src", "lib.rs")] {
        let (backend, rest) = backend(root(), Some(graph()), 10);
        let pin = backend.pin_at(REPO, None, path).await.unwrap();
        let view = pin.listing(path, 1, 100).await.unwrap();
        assert_eq!(view.list(Some(path)).unwrap()[0].name, name);
        assert!(rest.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn ambiguous_graphql_size_is_rechecked_at_the_pinned_tree() {
    let mut value = graph();
    value["data"]["repository"]["object"]["tree"]["entries"] = json!(
        (0..1000)
            .map(|i| json!({"type":"blob","name":format!("f{i}"),"oid":BLOB}))
            .collect::<Vec<_>>()
    );
    let (backend, rest) = backend(root(), Some(value), 50000);
    let pin = backend.pin(REPO, None).await.unwrap();
    assert_eq!(
        pin.listing("", 1, 10)
            .await
            .unwrap()
            .list(None)
            .unwrap()
            .len(),
        4
    );
    assert_eq!(*rest.lock().unwrap(), [format!("/git/trees/{ROOT}")]);
}
