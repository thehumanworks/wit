//! Scoped GitHub reads. Commit.file binds all paths to the same revision.
//! A scoped index only covers the requested paths, never its siblings.
use super::*;
use serde_json::{Value, json};
use std::fmt::Write;

pub(super) fn request(
    owner: &str,
    name: &str,
    reference: &str,
    paths: &[String],
    include_text: bool,
) -> Value {
    let content = if include_text { "isTruncated text" } else { "" };
    let mut variables = json!({"owner": owner, "name": name, "rev": reference});
    let mut args = String::new();
    let mut fields = String::new();
    let mut root = "oid";
    for (i, path) in paths.iter().enumerate() {
        if path.is_empty() {
            root = "oid entries{name type oid size}";
            continue;
        }
        // Only locally generated indices enter the query. All user input is data.
        write!(args, ",$p{i}:String!").unwrap();
        write!(
            fields,
            " f{i}:file(path:$p{i}){{object{{... on Blob{{oid byteSize {content}}} ... on Tree{{oid entries{{name type oid size}}}}}}}}"
        )
        .unwrap();
        variables[format!("p{i}")] = json!(path);
    }
    let query = format!(
        "query($owner:String!,$name:String!,$rev:String!{args}) {{
      repository(owner:$owner,name:$name) {{ isPrivate object(expression:$rev) {{
        ... on Commit {{ oid tree {{ {root} }} {fields} }}
      }} }}
    }}"
    );
    json!({"query":query, "variables":variables})
}

impl<C: GitHubHttpClient + 'static> MemoryBackend<C> {
    /// Read explicit paths. The index only guarantees coverage of these
    /// files and their descendants. Empty paths request a full snapshot.
    pub async fn open_paths(
        &self,
        repo: &str,
        branch: Option<&str>,
        paths: &[String],
    ) -> SnapshotResult<MemorySnapshot<C>> {
        self.open_scoped(repo, branch, paths, true).await
    }

    /// Same coverage as open_paths, without requesting any blob contents.
    pub async fn open_index(
        &self,
        repo: &str,
        branch: Option<&str>,
        paths: &[String],
    ) -> SnapshotResult<MemorySnapshot<C>> {
        self.open_scoped(repo, branch, paths, false).await
    }

    async fn open_scoped(
        &self,
        repo: &str,
        branch: Option<&str>,
        paths: &[String],
        include_text: bool,
    ) -> SnapshotResult<MemorySnapshot<C>> {
        split_owner_repo(repo)?;
        let reference = branch
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("HEAD");
        let scoped = paths.len() <= MAX_SCOPED_PATHS
            && paths.iter().all(|p| {
                !p.is_empty()
                    && normalize_repo_path(p) == *p
                    && !p.split('/').any(|part| matches!(part, "." | ".." | ""))
            });
        if scoped
            && let Some(body) = self
                .client
                .file_batch(
                    repo,
                    reference,
                    paths,
                    include_text,
                    self.limits.memory_budget_bytes,
                )
                .await
            && let Some(commit) = checked_commit(&body, reference, repo)?
        {
            if !paths.is_empty()
                && let Some(snapshot) = self.decode_files(repo, reference, paths, commit)?
            {
                return Ok(snapshot);
            }
            // Tree.entries is one level deep. For a nested directory the
            // subtree ID lets even very large repositories fit the tree cap.
            let object = &commit["f0"]["object"];
            let subtree = if paths.len() == 1 && object["entries"].is_array() {
                object["oid"]
                    .as_str()
                    .filter(|sha| is_full_sha(sha))
                    .map(|sha| (paths[0].as_str(), sha))
            } else {
                None
            };
            return self
                .open_tree(provenance(commit, repo, reference), subtree)
                .await;
        }
        if !scoped || paths.is_empty() {
            return self.open(repo, branch).await;
        }
        let provenance = self.resolve(repo, branch).await?;
        let pin = self.resolved_pin(provenance.clone());
        match pin.select(paths.to_vec()).await {
            // Preserve global typo suggestions where a full tree is available.
            Err(SnapshotError::MissingPath(path)) => match self.open_tree(provenance, None).await {
                Err(SnapshotError::OversizedTree(_)) => Err(SnapshotError::MissingPath(path)),
                result => result,
            },
            result => result,
        }
    }
}

impl ReqwestGitHubClient {
    pub(super) async fn fetch_files(
        &self,
        token: &str,
        request: Value,
        limit: usize,
    ) -> Option<Value> {
        let mut response = self
            .client
            .post("https://api.github.com/graphql")
            .bearer_auth(token)
            .json(&request)
            .timeout(std::time::Duration::from_secs(10))
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?;
        // Cap the response while streaming, including when Content-Length
        // is absent. Do not surface response bodies or credentials on error.
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if chunk.len() > limit.saturating_sub(bytes.len()) {
                return None;
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).ok()
    }
}

pub(super) fn checked_commit<'a>(
    body: &'a Value,
    reference: &str,
    repo: &str,
) -> SnapshotResult<Option<&'a Value>> {
    let repository = &body["data"]["repository"];
    if repository["isPrivate"] == true {
        return Err(SnapshotError::PrivateRepo(format!(
            "{repo} is marked private"
        )));
    }
    let commit = &repository["object"];
    let sha = commit["oid"].as_str().unwrap_or_default();
    if repository["isPrivate"] != false
        || !body["errors"].is_null()
        || !is_full_sha(sha)
        || !commit["tree"]["oid"].as_str().is_some_and(is_full_sha)
        || (is_full_sha(reference)
            && !wit_contracts::refs::same_commit(reference.as_bytes(), sha.as_bytes()))
    {
        return Ok(None);
    }
    Ok(Some(commit))
}

pub(super) fn provenance(commit: &Value, repo: &str, reference: &str) -> SnapshotProvenance {
    let sha = commit["oid"].as_str().unwrap();
    SnapshotProvenance {
        repo: repo.into(),
        requested_ref: reference.into(),
        resolved_ref: sha.into(),
        commit_sha: sha.into(),
        tree_sha: commit["tree"]["oid"].as_str().unwrap().into(),
        backend: "memory".into(),
        cache_state: "memory".into(),
    }
}

fn complete_blob(blob: &Value, limit: u64) -> Option<(&str, &str)> {
    let text = blob["text"].as_str()?;
    let oid = blob["oid"].as_str()?;
    (is_full_sha(oid)
        && blob["isTruncated"] == false
        && blob["byteSize"].as_u64() == Some(text.len() as u64)
        && text.len() as u64 <= limit
        && !text.contains('\0'))
    .then_some((oid, text))
}

impl<C: GitHubHttpClient + 'static> MemoryBackend<C> {
    fn decode_files(
        &self,
        repo: &str,
        reference: &str,
        paths: &[String],
        commit: &Value,
    ) -> SnapshotResult<Option<MemorySnapshot<C>>> {
        let mut nodes = BTreeMap::new();
        let mut blobs = BlobCache::new(self.limits.memory_budget_bytes);
        for (i, path) in paths.iter().enumerate() {
            let blob = &commit[format!("f{i}")]["object"];
            if let Some(entries) = blob["entries"].as_array() {
                // Only use a flat, complete directory. Fall back to the recursive
                // tree at the GitHub directory limit or on any ambiguity.
                if entries.len() >= 1000 {
                    return Ok(None);
                }
                nodes.insert(
                    path.clone(),
                    TreeNode {
                        kind: EntryKind::Dir,
                        sha: String::new(),
                        size: None,
                    },
                );
                for entry in entries {
                    let name = entry["name"].as_str().unwrap_or_default();
                    let oid = entry["oid"].as_str().unwrap_or_default();
                    if entry["type"] != "blob"
                        || !is_full_sha(oid)
                        || name.is_empty()
                        || name.contains('/')
                    {
                        return Ok(None);
                    }
                    nodes.insert(
                        format!("{path}/{name}"),
                        TreeNode {
                            kind: EntryKind::File,
                            sha: oid.into(),
                            size: entry["size"].as_u64(),
                        },
                    );
                }
                continue;
            }
            let Some(oid) = blob["oid"].as_str().filter(|sha| is_full_sha(sha)) else {
                return Ok(None);
            };
            let Some(size) = blob["byteSize"].as_u64() else {
                return Ok(None);
            };
            if let Some((_, text)) = complete_blob(blob, self.limits.max_blob_bytes) {
                blobs.insert(oid.to_owned(), Arc::new(text.as_bytes().to_vec()))?;
            }
            nodes.insert(
                path.clone(),
                TreeNode {
                    kind: EntryKind::File,
                    sha: oid.to_owned(),
                    size: Some(size),
                },
            );
        }
        if nodes.len() > self.limits.max_tree_entries {
            return Ok(None);
        }
        Ok(Some(MemorySnapshot {
            client: Arc::clone(&self.client),
            limits: self.limits.clone(),
            provenance: provenance(commit, repo, reference),
            nodes,
            blobs: Arc::new(Mutex::new(blobs)),
        }))
    }
}

impl<C: GitHubHttpClient + 'static> MemorySnapshot<C> {
    /// Warm only a bounded group of selected blobs. If batching fails or a
    /// response is incomplete, the scanner fetches each missing SHA via REST.
    pub async fn prefetch_files(&self, entries: &[WalkEntry]) -> SnapshotResult<()> {
        let paths: Vec<_> = {
            let cache = self
                .blobs
                .lock()
                .map_err(|_| SnapshotError::Other("blob cache lock poisoned".into()))?;
            entries
                .iter()
                .filter(|entry| !cache.entries.contains_key(&entry.sha))
                .take(32)
                .map(|entry| entry.path.clone())
                .collect()
        };
        if paths.len() < 2 {
            return Ok(());
        }
        let repo = &self.provenance.repo;
        let sha = &self.provenance.commit_sha;
        if let Some(body) = self
            .client
            .file_batch(repo, sha, &paths, true, self.limits.memory_budget_bytes)
            .await
            && let Some(commit) = checked_commit(&body, sha, repo)?
        {
            for (i, path) in paths.iter().enumerate() {
                let blob = &commit[format!("f{i}")]["object"];
                if let Some((oid, text)) = complete_blob(blob, self.limits.max_blob_bytes)
                    && self.nodes.get(path).is_some_and(|n| n.sha == oid)
                {
                    self.preload_blob(oid, text.as_bytes().to_vec())?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    const COMMIT: &str = "1111111111111111111111111111111111111111";
    const TREE: &str = "2222222222222222222222222222222222222222";
    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    #[derive(Default)]
    struct Client {
        batches: Mutex<VecDeque<Value>>,
        calls: Mutex<Vec<(String, Vec<String>)>>,
        rest: Mutex<Vec<String>>,
    }

    impl GitHubHttpClient for Client {
        async fn file_batch(
            &self,
            repo: &str,
            reference: &str,
            paths: &[String],
            _: bool,
            _: usize,
        ) -> Option<Value> {
            assert_eq!(repo, "owner/repo");
            self.calls
                .lock()
                .unwrap()
                .push((reference.into(), paths.to_vec()));
            self.batches.lock().unwrap().pop_front()
        }

        async fn get_json(&self, path: &str) -> SnapshotResult<(u16, String)> {
            self.rest.lock().unwrap().push(path.to_owned());
            let body = if path == format!("/repos/owner/repo/git/trees/{A}?recursive=1") {
                json!({"tree":[{"path":"sub/b","type":"blob","sha":B,"size":2}]})
            } else if path == format!("/repos/owner/repo/git/trees/{TREE}?recursive=1") {
                json!({"tree":[{"path":"src/sub/b","type":"blob","sha":B,"size":2}]})
            } else if path == format!("/repos/owner/repo/git/blobs/{B}") {
                json!({"encoding":"utf-8","content":"b\n","size":2})
            } else {
                panic!("unexpected REST call {path}");
            };
            Ok((200, body.to_string()))
        }
    }

    fn backend(batches: Vec<Value>) -> MemoryBackend<Client> {
        MemoryBackend::new(
            Client {
                batches: Mutex::new(batches.into()),
                ..Default::default()
            },
            MemoryBackendLimits::default(),
        )
    }

    fn response() -> Value {
        json!({"data":{"repository":{"isPrivate":false,"object":{
            "oid":COMMIT,"tree":{"oid":TREE},
            "f0":{"object":{"oid":A,"text":"α\n","byteSize":3,"isTruncated":false}},
            "f1":{"object":{"oid":B,"text":"b\n","byteSize":2,"isTruncated":false}}
        }}}})
    }

    #[test]
    fn query_only_interpolates_generated_variable_names() {
        let path = "dir/odd \"name\".rs";
        let value = request("acme", "demo", "feature/x", &[path.into()], true);
        let query = value["query"].as_str().unwrap();
        assert!(!query.contains("odd"));
        assert!(!query.contains("feature/x"));
        assert_eq!(value["variables"]["p0"], path);
        assert_eq!(value["variables"]["rev"], "feature/x");
    }

    #[test]
    fn index_queries_never_request_file_content() {
        let request = request("acme", "demo", "HEAD", &["src".into()], false);
        assert!(!request["query"].as_str().unwrap().contains("text"));
    }

    #[tokio::test]
    async fn known_files_share_one_commit_and_one_request() {
        let backend = backend(vec![response()]);
        let paths = ["src/a".into(), "src/b".into()];
        let snap = backend
            .open_paths("owner/repo", None, &paths)
            .await
            .unwrap();
        snap.prefetch_files(&snap.walk_entries()).await.unwrap();
        assert_eq!(snap.provenance().commit_sha, COMMIT);
        assert_eq!(snap.provenance().tree_sha, TREE);
        assert_eq!(snap.read("src/a").await.unwrap().text, "α\n");
        assert_eq!(snap.read("src/b").await.unwrap().text, "b\n");
        assert_eq!(
            *backend.client.calls.lock().unwrap(),
            vec![("HEAD".into(), paths.to_vec())]
        );
        assert!(backend.client.rest.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn directory_prefetch_pins_commit_and_repairs_incomplete_blobs_by_oid() {
        let mut directory = response();
        directory["data"]["repository"]["object"]["f0"]["object"] = json!({"entries":[
            {"name":"b","type":"blob","oid":B,"size":2},
            {"name":"a","type":"blob","oid":A,"size":3}
        ]});
        for (field, value) in [
            ("isTruncated", json!(true)),
            ("text", Value::Null),
            ("byteSize", json!(42)),
            ("oid", json!(A)),
        ] {
            let mut batch = response();
            batch["data"]["repository"]["object"]["f1"]["object"][field] = value;
            let backend = backend(vec![directory.clone(), batch]);
            let snap = backend
                .open_paths("owner/repo", Some("main"), &["src".into()])
                .await
                .unwrap();
            let files: Vec<_> = snap
                .walk_entries()
                .into_iter()
                .filter(|e| e.kind == EntryKind::File)
                .collect();
            snap.prefetch_files(&files).await.unwrap();
            assert_eq!(snap.read("src/a").await.unwrap().text, "α\n");
            assert_eq!(snap.read("src/b").await.unwrap().text, "b\n");
            assert_eq!(
                backend.client.calls.lock().unwrap()[1],
                (COMMIT.into(), vec!["src/a".into(), "src/b".into()])
            );
            assert_eq!(
                *backend.client.rest.lock().unwrap(),
                vec![format!("/repos/owner/repo/git/blobs/{B}")]
            );
        }
    }

    #[tokio::test]
    async fn nested_directory_falls_back_to_the_resolved_tree() {
        let mut body = response();
        body["data"]["repository"]["object"]["f0"]["object"] = json!({"oid":A,"entries":[
             {"name":"sub","type":"tree","oid":TREE}
        ]});
        let backend = backend(vec![body]);
        let snap = backend
            .open_paths("owner/repo", Some("main"), &["src".into()])
            .await
            .unwrap();
        assert!(snap.entry("src/sub/b").is_some());
        assert_eq!(snap.provenance().commit_sha, COMMIT);
        assert_eq!(snap.provenance().tree_sha, TREE);
        assert_eq!(
            *backend.client.rest.lock().unwrap(),
            [format!("/repos/owner/repo/git/trees/{A}?recursive=1")]
        );
    }

    #[test]
    fn reject_private_unverified_or_wrong_revisions() {
        let mut body = response();
        assert!(checked_commit(&body, A, "o/r").unwrap().is_none());
        body["errors"] = json!([{"message":"partial failure"}]);
        assert!(checked_commit(&body, COMMIT, "o/r").unwrap().is_none());
        body["data"]["repository"]["isPrivate"] = json!(true);
        assert!(matches!(
            checked_commit(&body, COMMIT, "o/r"),
            Err(SnapshotError::PrivateRepo(_))
        ));
        assert!(checked_commit(&json!({}), "HEAD", "o/r").unwrap().is_none());
    }
}
