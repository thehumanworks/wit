//! Resolve links using only Git trees and blobs at a single pinned commit.
use serde_json::json;
use std::sync::Arc;
use wit_snapshot::{
    EntryKind, GitHubHttpClient, MemorySnapshot, RepoSnapshot, SnapshotResult,
    snapshot_from_tree_json,
};

struct Offline;

impl GitHubHttpClient for Offline {
    async fn get_json(&self, path: &str) -> SnapshotResult<(u16, String)> {
        panic!("unexpected request outside the supplied tree: {path}")
    }
}

fn fixture() -> MemorySnapshot<Offline> {
    let blobs = [
        ("Makefile", "120000", "build/root/Makefile"),
        (
            "build/root/Makefile",
            "100644",
            "test:\n\thack/make-rules/test.sh\n",
        ),
        ("RelNotes", "120000", "Documentation/RelNotes/2.98.0.adoc"),
        (
            "Documentation/RelNotes/2.98.0.adoc",
            "100644",
            "Git v2.98 Release Notes\n",
        ),
        ("sub/rust/CMakeLists.txt", "120000", "../CMakeLists.txt"),
        (
            "sub/CMakeLists.txt",
            "100644",
            "cmake_minimum_required(...)\n",
        ),
        ("sub/out", "120000", "../Makefile"),
        ("sub/root", "120000", ".."),
        ("folder", "120000", "./build//root"),
        ("via", "120000", "folder/../root/Makefile"),
        ("chain", "120000", "via"),
        ("absolute", "120000", "/build/root/Makefile"),
        ("escape", "120000", "../Makefile"),
        ("backslash", "120000", r"build\root\Makefile"),
        ("missing", "120000", "absent"),
        ("cycle", "120000", "peer"),
        ("peer", "120000", "cycle"),
        ("bad", "120000", "Makefile/../Makefile"),
        ("submodule", "120000", "vendor/lib.rs"),
        ("empty", "120000", ""),
        ("binary", "120000", "Makefile\0"),
    ];
    let mut tree: Vec<_> = blobs.iter().enumerate().map(|(i, (path, mode, text))| {
        json!({"path":path,"type":"blob","mode":mode,"size":text.len(),"sha":i.to_string()})
    }).collect();
    tree.push(json!({"path":"vendor","type":"commit","mode":"160000","sha":"other"}));
    tree.push(json!({"path":"huge","type":"blob","mode":"120000","size":4097,"sha":"large"}));
    let snapshot = snapshot_from_tree_json(
        Arc::new(Offline),
        "o/r",
        "main",
        "commit",
        "tree",
        &json!({"tree":tree}).to_string(),
        Default::default(),
    )
    .unwrap();
    for (index, (_, _, text)) in blobs.iter().enumerate() {
        snapshot
            .preload_blob(index.to_string(), text.as_bytes().to_vec())
            .unwrap();
    }
    snapshot
}

#[tokio::test]
async fn links_use_destination_path_content_and_blob_id() {
    let snap = fixture();
    assert_eq!(snap.entry("Makefile").unwrap().kind, EntryKind::Symlink);
    for (alias, destination) in [
        ("Makefile", "build/root/Makefile"),
        ("folder/Makefile", "build/root/Makefile"),
        ("chain", "build/root/Makefile"),
        ("RelNotes", "Documentation/RelNotes/2.98.0.adoc"),
        ("sub/rust/CMakeLists.txt", "sub/CMakeLists.txt"),
    ] {
        let file = snap.read(alias).await.unwrap();
        assert_eq!(file.path, destination);
        assert_eq!(file, snap.read(destination).await.unwrap());
    }
    assert!(snap.read_limited("Makefile", 3).await.is_err());
    for excluded in [
        "chain",
        "via",
        "folder",
        "build/root",
        "build/root/Makefile",
    ] {
        assert!(
            snap.resolve_path_filtered("chain", |p| p != excluded)
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn unreachable_or_unsafe_targets_are_errors_and_never_escape_the_index() {
    let mut snap = fixture();
    for alias in [
        "absolute",
        "escape",
        "backslash",
        "missing",
        "cycle",
        "bad",
        "submodule",
        "empty",
        "binary",
        "huge",
    ] {
        assert!(snap.read(alias).await.is_err(), "{alias}");
    }
    snap.restrict_to_directory("sub").unwrap();
    assert!(snap.read("sub/out").await.is_err());
    assert!(snap.resolve_path("sub/root").await.is_err());
    assert_eq!(
        snap.read("sub/rust/CMakeLists.txt").await.unwrap().path,
        "sub/CMakeLists.txt"
    );
}

#[cfg(feature = "http")]
mod native {
    use super::*;
    use serde_json::Value;
    use wit_snapshot::{MemoryBackend, SnapshotBackend};

    const COMMIT: &str = "1111111111111111111111111111111111111111";
    const ROOT: &str = "2222222222222222222222222222222222222222";
    const DIR: &str = "3333333333333333333333333333333333333333";
    const LINK: &str = "4444444444444444444444444444444444444444";
    const FILE: &str = "5555555555555555555555555555555555555555";
    const FOLDER: &str = "6666666666666666666666666666666666666666";
    const SUB: &str = "7777777777777777777777777777777777777777";
    struct Client {
        graph: bool,
    }
    impl GitHubHttpClient for Client {
        async fn file_batch(
            &self,
            _: &str,
            reference: &str,
            paths: &[String],
            _: bool,
            _: usize,
        ) -> Option<Value> {
            if !self.graph {
                return None;
            }
            if paths == ["build/Makefile"] {
                assert_eq!(reference, COMMIT);
                return Some(json!({"data":{"repository":{"isPrivate":false,"object":{
                    "oid":COMMIT, "tree":{"oid":ROOT}, "f0":{"mode":33188,"object":{
                        "oid":FILE,"byteSize":5,"text":"test\n","isTruncated":false
                    }}
                }}}}));
            }
            assert_eq!(reference, "main");
            let mut commit = json!({"oid":COMMIT,"tree":{"oid":ROOT}});
            if paths == ["Makefile"] {
                commit["f0"] = json!({"mode":40960, "object":{
                    "oid":LINK,"byteSize":14,"text":"build/Makefile","isTruncated":false
                }});
            }
            Some(json!({"data":{"repository":{"isPrivate":false,"object":commit}}}))
        }
        async fn get_json(&self, path: &str) -> SnapshotResult<(u16, String)> {
            let body = match path.strip_prefix("/repos/o/r").unwrap() {
                "" if !self.graph => json!({"private":false,"default_branch":"main"}),
                "/commits/main" if !self.graph => {
                    json!({"sha":COMMIT,"commit":{"tree":{"sha":ROOT}}})
                }
                p if p == format!("/git/trees/{ROOT}") => {
                    json!({"sha":ROOT,"truncated":false,"tree":[
                        {"path":"Makefile","mode":"120000","type":"blob","sha":LINK},
                        {"path":"alias","mode":"120000","type":"blob","sha":FOLDER},
                        {"path":"build","type":"tree","sha":DIR}
                    ]})
                }
                p if p == format!("/git/trees/{DIR}")
                    || p == format!("/git/trees/{DIR}?recursive=1") =>
                {
                    json!({"sha":DIR,"truncated":false,"tree":[
                        {"path":"Makefile","type":"blob","sha":FILE},
                        {"path":"sub","type":"tree","sha":SUB}
                    ]})
                }
                p if p == format!("/git/trees/{SUB}?recursive=1") => {
                    json!({"sha":SUB,"truncated":false,"tree":[{"path":"test","type":"blob","sha":FILE}]})
                }
                p if p == format!("/git/blobs/{FOLDER}") => {
                    json!({"encoding":"utf-8","size":5,"content":"build"})
                }
                p if !self.graph && p == format!("/git/blobs/{LINK}") => {
                    json!({"encoding":"utf-8","size":14,"content":"build/Makefile"})
                }
                p if p == format!("/git/blobs/{FILE}") => {
                    json!({"encoding":"utf-8","size":5,"content":"test\n"})
                }
                p if p == format!("/git/trees/{ROOT}?recursive=1") && !self.graph => {
                    json!({"sha":ROOT,"truncated":false,"tree":[
                        {"path":"Makefile","mode":"120000","type":"blob","sha":LINK},
                        {"path":"build/Makefile","type":"blob","sha":FILE}
                    ]})
                }
                _ => panic!("unexpected request {path}"),
            };
            Ok((200, body.to_string()))
        }
    }

    #[tokio::test]
    async fn rest_and_graphql_resolve_shallow_paths_without_reopening_the_branch() {
        for graph in [false, true] {
            let backend = MemoryBackend::new(Client { graph }, Default::default());
            for path in ["Makefile", "alias/Makefile"] {
                let snap = backend
                    .open_paths("o/r", Some("main"), &[path.into()])
                    .await
                    .unwrap();
                assert_eq!(snap.provenance().commit_sha, COMMIT);
                let file = snap.read(path).await.unwrap();
                assert_eq!(file.path, "build/Makefile");
                assert_eq!(file.blob_sha, FILE);
                assert_eq!(file.text, "test\n");
                assert!(
                    snap.resolve_path_filtered(path, |p| p != "build/Makefile")
                        .await
                        .is_err()
                );
            }
        }
    }

    #[tokio::test]
    async fn directory_selection_and_recursive_index_agree_with_pinned_reads() {
        let backend = MemoryBackend::new(Client { graph: false }, Default::default());
        let pin = backend.pin("o/r", None).await.unwrap();
        let list = pin.listing("alias", 1, 100).await.unwrap();
        let path = list.resolve_path("alias").await.unwrap();
        assert_eq!(path, "build");
        assert!(
            list.list(Some(&path))
                .unwrap()
                .iter()
                .any(|e| e.path == "build/Makefile")
        );
        let parent = pin
            .index(&["build/sub".into(), "alias".into()])
            .await
            .unwrap();
        assert!(parent.entry("build/Makefile").is_some());
        let view = pin
            .index(&["alias".into(), "Makefile".into()])
            .await
            .unwrap();
        assert_eq!(view.read("Makefile").await.unwrap().path, "build/Makefile");
        let full = backend.open("o/r", None).await.unwrap();
        assert_eq!(
            full.read("Makefile").await.unwrap(),
            view.read("Makefile").await.unwrap()
        );
    }
}
