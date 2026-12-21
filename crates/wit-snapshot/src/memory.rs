//! In-memory GitHub snapshot backend.
//!
//! Pin a commit and browse directories on demand, or open a recursive
//! snapshot for a scan. Indexes and bounded blob caches live in RAM.

#[cfg(feature = "http")]
mod browse;
#[cfg(feature = "http")]
mod files;
mod links;
#[cfg(feature = "http")]
mod raw;
#[cfg(feature = "http")]
pub use browse::{MemoryPin, SymbolIndex};

use crate::{
    DirEntry, EntryKind, FileContent, RepoSnapshot, SnapshotBackend, SnapshotError,
    SnapshotProvenance, SnapshotResult, TreeEntry, TreeView, normalize_repo_path, split_owner_repo,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

/// Maximum explicit paths for a scoped open before falling back to a full tree.
#[cfg(feature = "http")]
pub const MAX_SCOPED_PATHS: usize = 8;

/// Default max entries accepted from a recursive GitHub tree response.
pub const DEFAULT_MAX_TREE_ENTRIES: usize = 50_000;
/// Default byte limit for ordinary reads and CLI scans. Named text reads
/// may supply a separate cap without enlarging the decoded blob cache.
pub const DEFAULT_MAX_BLOB_BYTES: u64 = 1_048_576;
/// Default total decoded blob cache budget.
pub const DEFAULT_MEMORY_BUDGET_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct MemoryBackendLimits {
    pub max_tree_entries: usize,
    pub max_blob_bytes: u64,
    pub memory_budget_bytes: usize,
}

impl Default for MemoryBackendLimits {
    fn default() -> Self {
        Self {
            max_tree_entries: DEFAULT_MAX_TREE_ENTRIES,
            max_blob_bytes: DEFAULT_MAX_BLOB_BYTES,
            memory_budget_bytes: DEFAULT_MEMORY_BUDGET_BYTES,
        }
    }
}

/// Minimal HTTP surface so tests can inject wiremock without touching disk.
pub trait GitHubHttpClient: Send + Sync {
    fn get_json(
        &self,
        path: &str,
    ) -> impl std::future::Future<Output = SnapshotResult<(u16, String)>> + Send;

    /// Optional native transport for a large, indexed blob. Return the
    /// complete bytes or a prefix through the requested LF. Clients without
    /// this capability use the ordinary blob endpoint and cache limits.
    #[cfg(feature = "http")]
    fn raw_blob(
        &self,
        _repo: &str,
        _sha: &str,
        _size: u64,
        _through: usize,
    ) -> impl std::future::Future<Output = SnapshotResult<Option<Vec<u8>>>> + Send {
        std::future::ready(Ok(None))
    }

    /// Optional native acceleration. A miss always leaves the authoritative
    /// per-blob REST path available. Fixture and wasm clients need only get_json.
    #[cfg(feature = "http")]
    fn file_batch(
        &self,
        _repo: &str,
        _reference: &str,
        _paths: &[String],
        _include_text: bool,
        _limit: usize,
    ) -> impl std::future::Future<Output = Option<serde_json::Value>> + Send {
        std::future::ready(None)
    }
}

/// Production client backed by reqwest against `https://api.github.com`.
#[cfg(feature = "http")]
#[derive(Clone)]
pub struct ReqwestGitHubClient {
    client: reqwest::Client,
    base_url: String,
    token: Option<String>,
}

#[cfg(feature = "http")]
impl ReqwestGitHubClient {
    pub fn new(base_url: impl Into<String>, token: Option<String>) -> SnapshotResult<Self> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(30))
            .user_agent("wit-snapshot/0.1 (+https://github.com/thehumanworks/wit)")
            .build()
            .map_err(|err| SnapshotError::Other(format!("failed to build HTTP client: {err}")))?;
        Ok(Self {
            client,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            token,
        })
    }

    // Apply the same API boundary and authentication to JSON and raw reads.
    fn api_get(&self, path: &str) -> SnapshotResult<reqwest::RequestBuilder> {
        let url = if path.starts_with("http://") || path.starts_with("https://") {
            path.to_string()
        } else {
            format!("{}/{}", self.base_url, path.trim_start_matches('/'))
        };
        let base = reqwest::Url::parse(&self.base_url)
            .map_err(|_| SnapshotError::Other("invalid API base".into()))?;
        let target = reqwest::Url::parse(&url)
            .map_err(|_| SnapshotError::Other("invalid API request".into()))?;
        if base.origin() != target.origin()
            || !target.username().is_empty()
            || target.password().is_some()
            || !target
                .path()
                .starts_with(&format!("{}/", base.path().trim_end_matches('/')))
        {
            return Err(SnapshotError::Other(
                "GitHub request outside configured API boundary".into(),
            ));
        }
        let mut request = self.client.get(&url);
        if let Some(token) = &self.token {
            request = request.bearer_auth(token);
        }
        Ok(request)
    }

    pub fn from_env() -> SnapshotResult<Self> {
        crate_tls_note();
        let host = crate::auth::hostname()?;
        let base = crate::auth::api_base(&host);
        let token = crate::auth::token(&host);
        Self::new(base, token)
    }
}

#[cfg(feature = "http")]
impl GitHubHttpClient for ReqwestGitHubClient {
    async fn file_batch(
        &self,
        repo: &str,
        reference: &str,
        paths: &[String],
        include_text: bool,
        limit: usize,
    ) -> Option<serde_json::Value> {
        if self.base_url != "https://api.github.com" {
            return None;
        }
        let token = self.token.as_deref()?;
        let (owner, name) = split_owner_repo(repo).ok()?;
        self.fetch_files(
            token,
            files::request(owner, name, reference, paths, include_text),
            limit,
        )
        .await
    }

    async fn raw_blob(
        &self,
        repo: &str,
        sha: &str,
        size: u64,
        through: usize,
    ) -> SnapshotResult<Option<Vec<u8>>> {
        self.fetch_raw(repo, sha, size, through).await.map(Some)
    }

    async fn get_json(&self, path: &str) -> SnapshotResult<(u16, String)> {
        let request = self
            .api_get(path)?
            .header("Accept", "application/vnd.github+json");
        let response = request
            .send()
            .await
            .map_err(|_| SnapshotError::Other("GitHub request failed".into()))?;
        let status = response.status().as_u16();
        let body = response
            .text()
            .await
            .map_err(|err| SnapshotError::Other(format!("failed to read GitHub body: {err}")))?;
        let body = if let Some(token) = &self.token {
            body.replace(token, "[REDACTED]")
        } else {
            body
        };
        Ok((status, body))
    }
}

#[cfg(feature = "http")]
fn crate_tls_note() {
    // rustls provider install lives in the wit crate for the full CLI; the demo
    // binary installs its own. No-op here keeps this crate free of rustls.
}

#[derive(Clone)]
pub struct MemoryBackend<C> {
    client: Arc<C>,
    limits: MemoryBackendLimits,
}

impl<C> MemoryBackend<C> {
    pub fn new(client: C, limits: MemoryBackendLimits) -> Self {
        Self {
            client: Arc::new(client),
            limits,
        }
    }
}

#[cfg(feature = "http")]
impl MemoryBackend<ReqwestGitHubClient> {
    pub fn from_env() -> SnapshotResult<Self> {
        Ok(Self::new(
            ReqwestGitHubClient::from_env()?,
            MemoryBackendLimits::default(),
        ))
    }
}

#[derive(Debug, Clone)]
struct TreeNode {
    kind: EntryKind,
    sha: String,
    size: Option<u64>,
}

/// One path from an in-memory recursive tree (files and directories).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalkEntry {
    pub path: String,
    pub kind: EntryKind,
    pub sha: String,
    pub size: Option<u64>,
}

struct BlobCache {
    budget: usize,
    used: usize,
    entries: BTreeMap<String, Arc<Vec<u8>>>,
}

impl BlobCache {
    fn new(budget: usize) -> Self {
        Self {
            budget,
            used: 0,
            entries: BTreeMap::new(),
        }
    }

    fn get(&self, sha: &str) -> Option<Arc<Vec<u8>>> {
        self.entries.get(sha).cloned()
    }

    fn insert(&mut self, sha: String, bytes: Arc<Vec<u8>>) -> SnapshotResult<()> {
        if self.entries.contains_key(&sha) {
            return Ok(());
        }
        use wit_contracts::cache::{Admission, admit_blob};
        let size = bytes.len();
        self.used = loop {
            match admit_blob(self.used, size, self.budget) {
                Admission::Store(total) => break total,
                Admission::TooLarge => {
                    return Err(SnapshotError::MemoryPressure(format!(
                        "blob {sha} is {size} bytes but memory budget is {} bytes",
                        self.budget
                    )));
                }
                Admission::Evict(needed) => {
                    let (_, evicted) = self.entries.pop_first().ok_or_else(|| {
                        SnapshotError::MemoryPressure(format!(
                            "cannot free {needed} bytes for blob {sha}"
                        ))
                    })?;
                    self.used -= evicted.len();
                }
            }
        };
        self.entries.insert(sha, bytes);
        Ok(())
    }
}

pub struct MemorySnapshot<C> {
    client: Arc<C>,
    limits: MemoryBackendLimits,
    provenance: SnapshotProvenance,
    /// Full repository-relative paths → node metadata (files and directories).
    nodes: BTreeMap<String, TreeNode>,
    /// Explicit links resolved while constructing a shallow snapshot.
    followed: BTreeMap<String, links::Destination>,
    /// A session may retain ancestors for navigation, never as link targets.
    scope: Option<String>,
    blobs: Arc<Mutex<BlobCache>>,
}

impl<C> MemorySnapshot<C> {
    /// Limits that govern blob fetch and cache budget for this snapshot.
    pub fn limits(&self) -> &MemoryBackendLimits {
        &self.limits
    }

    /// Narrow a newly opened index, including when REST returned the full
    /// repository instead of the requested subtree. Retain ancestor directories
    /// so root listings still lead to the selected files.
    pub fn restrict_to_directory(&mut self, directory: &str) -> SnapshotResult<()> {
        let dir = normalize_repo_path(directory);
        match self.nodes.get(&dir) {
            None => return Err(SnapshotError::MissingPath(dir)),
            Some(node) if node.kind != EntryKind::Dir => {
                return Err(SnapshotError::Other(format!("not a directory: {dir}")));
            }
            Some(_) => {}
        }
        let prefix = format!("{dir}/");
        self.followed.clear();
        self.nodes.retain(|path, _| {
            path == &dir
                || path.starts_with(&prefix)
                || dir
                    .strip_prefix(path.as_str())
                    .is_some_and(|s| s.starts_with('/'))
        });
        self.scope = Some(dir);
        Ok(())
    }

    fn from_fixture(
        provenance: SnapshotProvenance,
        nodes: BTreeMap<String, TreeNode>,
        limits: MemoryBackendLimits,
        client: Arc<C>,
    ) -> Self {
        let budget = limits.memory_budget_bytes;
        Self {
            client,
            limits,
            provenance,
            nodes,
            followed: BTreeMap::new(),
            scope: None,
            blobs: Arc::new(Mutex::new(BlobCache::new(budget))),
        }
    }

    fn ensure_path_exists(&self, path: &str) -> SnapshotResult<()> {
        if path.is_empty() {
            return Ok(());
        }
        if self.nodes.contains_key(path) {
            return Ok(());
        }
        // Directory may only exist implicitly via children.
        let prefix = format!("{path}/");
        if self.nodes.keys().any(|key| key.starts_with(&prefix)) {
            return Ok(());
        }
        Err(SnapshotError::MissingPath(path.to_string()))
    }

    /// Sorted walk of every file and directory node in the pinned tree.
    pub fn walk_entries(&self) -> Vec<WalkEntry> {
        self.nodes
            .iter()
            .map(|(path, node)| WalkEntry {
                path: path.clone(),
                kind: node.kind,
                sha: node.sha.clone(),
                size: node.size,
            })
            .collect()
    }

    /// Look up a single path's tree metadata.
    pub fn entry(&self, path: &str) -> Option<WalkEntry> {
        let path = normalize_repo_path(path);
        self.nodes.get(&path).map(|node| WalkEntry {
            path,
            kind: node.kind,
            sha: node.sha.clone(),
            size: node.size,
        })
    }

    /// Insert decoded blob bytes into the in-process cache (tests / offline fixtures).
    pub fn preload_blob(&self, sha: impl Into<String>, bytes: Vec<u8>) -> SnapshotResult<()> {
        let mut cache = self
            .blobs
            .lock()
            .map_err(|_| SnapshotError::Other("blob cache lock poisoned".to_string()))?;
        cache.insert(sha.into(), Arc::new(bytes))
    }
}

impl<C> MemorySnapshot<C>
where
    C: GitHubHttpClient + 'static,
{
    /// A caller-specific byte cap, like blob_text_by_sha, using the path
    /// index instead of a linear walk to recover each blob's declared size.
    pub async fn read_limited(&self, path: &str, max_bytes: u64) -> SnapshotResult<FileContent> {
        let path = self.resolve_path(path).await?;
        let node = self.file_node(&path)?;
        let text = self
            .text(&node.sha, node.size, max_bytes, &path, usize::MAX)
            .await?;
        Ok(FileContent {
            path,
            blob_sha: node.sha.clone(),
            size_bytes: text.len() as u64,
            text,
            is_binary: false,
        })
    }

    fn file_node(&self, path: &str) -> SnapshotResult<&TreeNode> {
        if path.is_empty() {
            return Err(SnapshotError::NotAFile(
                "path must identify a file".to_string(),
            ));
        }
        let node = self
            .nodes
            .get(path)
            .ok_or_else(|| SnapshotError::MissingPath(path.to_owned()))?;
        if node.kind != EntryKind::File {
            return Err(SnapshotError::NotAFile(path.into()));
        }
        Ok(node)
    }

    /// Enough source to select lines through the given one-based line.
    /// Small or already cached sources can be longer. Never use the
    /// returned length as an end-of-file indicator for an earlier cut.
    #[cfg(feature = "http")]
    pub async fn source_for_lines(&self, path: &str, through: usize) -> SnapshotResult<String> {
        let path = self.resolve_path(path).await?;
        let node = self.file_node(&path)?;
        self.text(
            &node.sha,
            node.size,
            wit_contracts::cache::NAMED_TEXT_BYTES,
            &path,
            through,
        )
        .await
    }

    /// Fetch and decode a blob by SHA (used by MCP list metadata / read-by-oid).
    pub async fn blob_text_by_sha(&self, sha: &str, max_bytes: u64) -> SnapshotResult<String> {
        let declared = self
            .nodes
            .values()
            .find(|node| node.sha == sha && node.kind == EntryKind::File)
            .and_then(|node| node.size);
        self.text(sha, declared, max_bytes, &format!("blob {sha}"), usize::MAX)
            .await
    }

    async fn text(
        &self,
        sha: &str,
        declared: Option<u64>,
        max_bytes: u64,
        label: &str,
        _through: usize,
    ) -> SnapshotResult<String> {
        if let Some(size) = declared
            && size > max_bytes
        {
            return Err(SnapshotError::OversizedBlob(format!(
                "{label} is {size} bytes (max {max_bytes})"
            )));
        }
        let check_size = |size: usize| {
            if wit_contracts::cache::readable(size, max_bytes) {
                Ok(())
            } else {
                Err(SnapshotError::OversizedBlob(format!(
                    "{label} is {size} bytes (max {max_bytes})"
                )))
            }
        };
        let bytes = {
            let cache = self
                .blobs
                .lock()
                .map_err(|_| SnapshotError::Other("blob cache lock poisoned".to_string()))?;
            cache.get(sha)
        };

        let bytes = if let Some(hit) = bytes {
            check_size(hit.len())?;
            hit
        } else {
            // Only use the raw transport after applying the caller's limit.
            // This also avoids base64 expansion for already eligible MCP blobs.
            #[cfg(feature = "http")]
            if let Some(size) = declared
                && size > DEFAULT_MAX_BLOB_BYTES
                && size <= wit_contracts::cache::NAMED_TEXT_BYTES
                && let Some(bytes) = self
                    .client
                    .raw_blob(&self.provenance.repo, sha, size, _through)
                    .await?
            {
                return self.raw_text(sha, size, label, bytes, _through);
            }
            let (status, body) = self
                .client
                .get_json(&format!(
                    "/repos/{}/git/blobs/{}",
                    self.provenance.repo, sha
                ))
                .await?;
            if status != 200 {
                return Err(SnapshotError::from_status(
                    status,
                    &body,
                    &self.provenance.repo,
                ));
            }
            let blob: GitBlob = serde_json::from_str(&body)
                .map_err(|err| SnapshotError::Other(format!("decode blob: {err}")))?;
            if let Some(actual) = &blob.sha
                && is_full_sha(sha)
                && !wit_contracts::refs::same_commit(sha.as_bytes(), actual.as_bytes())
            {
                return Err(SnapshotError::Other(format!(
                    "GitHub returned a different blob for {label}"
                )));
            }
            if blob.size > max_bytes {
                return Err(SnapshotError::OversizedBlob(format!(
                    "blob {sha} is {} bytes (max {max_bytes})",
                    blob.size
                )));
            }
            let decoded = match blob.encoding.as_str() {
                "base64" => {
                    let cleaned: String = blob
                        .content
                        .chars()
                        .filter(|ch| !ch.is_whitespace())
                        .collect();
                    STANDARD.decode(cleaned).map_err(|err| {
                        SnapshotError::Other(format!("base64 decode failed for {sha}: {err}"))
                    })?
                }
                "utf-8" => blob.content.into_bytes(),
                other => {
                    return Err(SnapshotError::Other(format!(
                        "unsupported blob encoding '{other}' for {sha}"
                    )));
                }
            };
            check_size(decoded.len())?;
            if decoded.len() as u64 != blob.size {
                return Err(SnapshotError::Other(format!(
                    "decoded size disagrees with GitHub metadata for {label}"
                )));
            }
            let arc = Arc::new(decoded);
            let mut cache = self
                .blobs
                .lock()
                .map_err(|_| SnapshotError::Other("blob cache lock poisoned".to_string()))?;
            cache.insert(sha.to_string(), Arc::clone(&arc))?;
            arc
        };

        if bytes.contains(&0) {
            return Err(SnapshotError::BinaryFile(label.to_owned()));
        }
        String::from_utf8(bytes.as_ref().clone())
            .map_err(|_| SnapshotError::BinaryFile(format!("{label} (not valid UTF-8)")))
    }
}

impl<C> SnapshotBackend for MemoryBackend<C>
where
    C: GitHubHttpClient + 'static,
{
    type Snapshot = MemorySnapshot<C>;

    async fn open(&self, repo: &str, branch: Option<&str>) -> SnapshotResult<Self::Snapshot> {
        let (provenance, _) = self.resolve(repo, branch).await?;
        self.open_tree(provenance, None).await
    }
}

impl<C: GitHubHttpClient + 'static> MemoryBackend<C> {
    async fn resolve(
        &self,
        repo: &str,
        branch: Option<&str>,
    ) -> SnapshotResult<(SnapshotProvenance, Option<u64>)> {
        let (owner, name) = split_owner_repo(repo)?;
        let owner_repo = format!("{owner}/{name}");

        let (status, repo_body) = self
            .client
            .get_json(&format!("/repos/{owner_repo}"))
            .await?;
        if status != 200 {
            return Err(SnapshotError::from_status(status, &repo_body, &owner_repo));
        }
        let repo_meta: RepoMeta = serde_json::from_str(&repo_body)
            .map_err(|err| SnapshotError::Other(format!("decode repo metadata: {err}")))?;
        if repo_meta.private {
            return Err(SnapshotError::PrivateRepo(format!(
                "{owner_repo} is marked private; memory backend supports public repos only"
            )));
        }

        let requested = branch
            .map(str::trim)
            .filter(|value| !value.is_empty() && *value != "HEAD")
            .unwrap_or(&repo_meta.default_branch)
            .to_string();

        let (status, commit_body) = self
            .client
            .get_json(&format!("/repos/{owner_repo}/commits/{requested}"))
            .await?;
        if status != 200 {
            return Err(SnapshotError::from_status(
                status,
                &commit_body,
                &owner_repo,
            ));
        }
        let commit: CommitMeta = serde_json::from_str(&commit_body)
            .map_err(|err| SnapshotError::Other(format!("decode commit: {err}")))?;
        let tree_sha = commit.commit.tree.sha.clone();
        let commit_sha = commit.sha;

        if is_full_sha(&requested)
            && !wit_contracts::refs::same_commit(requested.as_bytes(), commit_sha.as_bytes())
        {
            return Err(SnapshotError::Other(format!(
                "GitHub returned commit {commit_sha} for requested commit {requested}"
            )));
        }
        let resolved_ref = if requested == repo_meta.default_branch {
            format!("refs/heads/{requested}")
        } else if requested.starts_with("refs/") {
            requested.clone()
        } else {
            commit_sha.clone()
        };
        Ok((
            SnapshotProvenance {
                repo: owner_repo,
                requested_ref: requested,
                resolved_ref,
                commit_sha,
                tree_sha,
                backend: "memory".into(),
                cache_state: "memory".into(),
            },
            repo_meta.size,
        ))
    }

    async fn fetch_tree(
        &self,
        provenance: &SnapshotProvenance,
        index_sha: &str,
        recursive: bool,
    ) -> SnapshotResult<GitTree> {
        let owner_repo = &provenance.repo;
        let commit_sha = &provenance.commit_sha;
        // Even ?recursive=0 is recursive on GitHub.
        let suffix = if recursive { "?recursive=1" } else { "" };
        let (status, tree_body) = self
            .client
            .get_json(&format!(
                "/repos/{owner_repo}/git/trees/{index_sha}{suffix}"
            ))
            .await?;
        if status != 200 {
            return Err(SnapshotError::from_status(status, &tree_body, owner_repo));
        }
        let tree: GitTree = serde_json::from_str(&tree_body)
            .map_err(|err| SnapshotError::Other(format!("decode tree: {err}")))?;
        if let Some(actual) = &tree.sha
            && is_full_sha(index_sha)
            && !wit_contracts::refs::same_commit(index_sha.as_bytes(), actual.as_bytes())
        {
            return Err(SnapshotError::Other(format!(
                "GitHub returned a different tree for {owner_repo}@{commit_sha}"
            )));
        }
        if !recursive && tree.truncated.is_none() {
            return Err(SnapshotError::Other(
                "incomplete listing: missing GitHub truncation status".into(),
            ));
        }
        if !wit_contracts::navigation::complete_tree(
            tree.truncated.unwrap_or_default(),
            tree.tree.len(),
            self.limits.max_tree_entries,
        ) {
            let why = if tree.truncated == Some(true) {
                "truncated by GitHub".to_string()
            } else {
                format!(
                    "{} tree entries (max {})",
                    tree.tree.len(),
                    self.limits.max_tree_entries
                )
            };
            let advice = if recursive {
                ". Try a narrower path or a one-level listing"
            } else {
                ""
            };
            return Err(SnapshotError::OversizedTree(format!(
                "{owner_repo}@{commit_sha}: incomplete listing ({why}){advice}"
            )));
        }
        Ok(tree)
    }

    async fn open_tree(
        &self,
        provenance: SnapshotProvenance,
        subtree: Option<(&str, &str)>,
    ) -> SnapshotResult<MemorySnapshot<C>> {
        // A scoped read keeps the root tree in provenance while downloading
        // just the requested subtree. Restore repository-relative paths.
        let (prefix, index_sha) = subtree.unwrap_or(("", &provenance.tree_sha));
        let tree = self.fetch_tree(&provenance, index_sha, true).await?;
        let mut nodes = BTreeMap::new();
        if !prefix.is_empty() {
            nodes.insert(
                prefix.to_owned(),
                TreeNode {
                    kind: EntryKind::Dir,
                    sha: index_sha.to_owned(),
                    size: None,
                },
            );
        }
        for entry in tree.tree {
            let mut path = normalize_repo_path(&entry.path);
            if path.is_empty() {
                continue;
            }
            if !prefix.is_empty() {
                path = format!("{prefix}/{path}");
            }
            let kind = match entry.type_.as_str() {
                "blob" if is_link(&entry.mode) => EntryKind::Symlink,
                "blob" => EntryKind::File,
                "tree" => EntryKind::Dir,
                "commit" => EntryKind::Submodule,
                _ => continue,
            };
            // Ensure ancestor directories exist as explicit nodes for list().
            let mut ancestor = String::new();
            for part in path.split('/') {
                if !ancestor.is_empty() {
                    ancestor.push('/');
                }
                ancestor.push_str(part);
                if ancestor == path {
                    break;
                }
                nodes.entry(ancestor.clone()).or_insert_with(|| TreeNode {
                    kind: EntryKind::Dir,
                    sha: String::new(),
                    size: None,
                });
            }
            nodes.insert(
                path,
                TreeNode {
                    kind,
                    sha: entry.sha,
                    size: entry.size,
                },
            );
        }

        Ok(MemorySnapshot {
            client: Arc::clone(&self.client),
            limits: self.limits.clone(),
            provenance,
            nodes,
            followed: BTreeMap::new(),
            scope: None,
            blobs: Arc::new(Mutex::new(BlobCache::new(self.limits.memory_budget_bytes))),
        })
    }
}

fn is_full_sha(value: &str) -> bool {
    wit_contracts::refs::full_sha(value.as_bytes())
}

impl<C> RepoSnapshot for MemorySnapshot<C>
where
    C: GitHubHttpClient + 'static,
{
    fn provenance(&self) -> &SnapshotProvenance {
        &self.provenance
    }

    fn list(&self, path: Option<&str>) -> SnapshotResult<Vec<DirEntry>> {
        let base = normalize_repo_path(path.unwrap_or(""));
        self.ensure_path_exists(&base)?;
        if !base.is_empty()
            && let Some(node) = self.nodes.get(&base)
            && node.kind != EntryKind::Dir
        {
            return Err(SnapshotError::Other(format!("{base} is not a directory")));
        }

        let mut dirs: BTreeMap<String, DirEntry> = BTreeMap::new();
        let mut files: BTreeMap<String, DirEntry> = BTreeMap::new();

        for (full_path, node) in &self.nodes {
            let Some((lo, hi)) = wit_contracts::paths::child(full_path.as_bytes(), base.as_bytes())
            else {
                continue;
            };
            let name = &full_path[lo..hi];
            if hi < full_path.len() || node.kind == EntryKind::Dir {
                dirs.entry(name.to_string()).or_insert_with(|| DirEntry {
                    name: name.to_string(),
                    kind: EntryKind::Dir,
                    path: full_path[..hi].to_string(),
                    blob_sha: None,
                    size_bytes: None,
                    is_binary: false,
                });
            } else {
                files.insert(
                    name.to_string(),
                    DirEntry {
                        name: name.to_string(),
                        kind: node.kind,
                        path: full_path.clone(),
                        blob_sha: (node.kind == EntryKind::File).then(|| node.sha.clone()),
                        size_bytes: node.size,
                        is_binary: false,
                    },
                );
            }
        }

        let mut out: Vec<DirEntry> = dirs.into_values().collect();
        out.extend(files.into_values());
        Ok(out)
    }

    fn tree(&self, path: Option<&str>) -> SnapshotResult<TreeView> {
        let base = normalize_repo_path(path.unwrap_or(""));
        self.ensure_path_exists(&base)?;
        if self
            .nodes
            .get(&base)
            .is_some_and(|node| node.kind != EntryKind::Dir)
        {
            return Err(SnapshotError::Other(format!("{base} is not a directory")));
        }
        let root = if base.is_empty() {
            ".".to_string()
        } else {
            base.split('/').next_back().unwrap_or(&base).to_string()
        };

        let mut entries = Vec::new();
        for (full_path, node) in &self.nodes {
            if !matches!(node.kind, EntryKind::File | EntryKind::Symlink) {
                continue;
            }
            if wit_contracts::paths::relative(full_path.as_bytes(), base.as_bytes()).is_none() {
                continue;
            }
            entries.push(TreeEntry {
                path: full_path.clone(),
                kind: node.kind,
                blob_sha: Some(node.sha.clone()),
                size_bytes: node.size,
            });
        }
        Ok(TreeView {
            root,
            entries,
            truncated: false,
        })
    }

    async fn read(&self, path: &str) -> SnapshotResult<FileContent> {
        self.read_limited(path, self.limits.max_blob_bytes).await
    }
}

#[derive(Debug, Deserialize)]
struct RepoMeta {
    private: bool,
    default_branch: String,
    size: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct CommitMeta {
    sha: String,
    commit: CommitInner,
}

#[derive(Debug, Deserialize)]
struct CommitInner {
    tree: ShaOnly,
}

#[derive(Debug, Deserialize)]
struct ShaOnly {
    sha: String,
}

#[derive(Debug, Deserialize)]
struct GitTree {
    sha: Option<String>,
    truncated: Option<bool>,
    tree: Vec<GitTreeEntry>,
}

#[derive(Debug, Deserialize)]
struct GitTreeEntry {
    #[serde(alias = "name")]
    path: String,
    #[serde(rename = "type")]
    type_: String,
    #[serde(alias = "oid")]
    sha: String,
    #[serde(default)]
    mode: serde_json::Value,
    size: Option<u64>,
}

fn is_link(mode: &serde_json::Value) -> bool {
    // REST uses an octal string, GraphQL TreeEntry.mode an integer.
    mode == "120000" || matches!(mode.as_u64(), Some(0o120000 | 120000))
}

#[derive(Debug, Deserialize)]
struct GitBlob {
    sha: Option<String>,
    content: String,
    encoding: String,
    size: u64,
}

/// Build a snapshot purely from already-fetched JSON (wasmtime fixture demos).
pub fn snapshot_from_tree_json<C: GitHubHttpClient + 'static>(
    client: Arc<C>,
    repo: &str,
    requested_ref: &str,
    commit_sha: &str,
    tree_sha: &str,
    tree_json: &str,
    limits: MemoryBackendLimits,
) -> SnapshotResult<MemorySnapshot<C>> {
    let tree: GitTree = serde_json::from_str(tree_json)
        .map_err(|err| SnapshotError::Other(format!("decode tree fixture: {err}")))?;
    if tree.truncated == Some(true) {
        return Err(SnapshotError::OversizedTree(
            "fixture tree is truncated".to_string(),
        ));
    }
    if tree.tree.len() > limits.max_tree_entries {
        return Err(SnapshotError::OversizedTree(format!(
            "fixture has {} entries (max {})",
            tree.tree.len(),
            limits.max_tree_entries
        )));
    }
    let mut nodes = BTreeMap::new();
    for entry in tree.tree {
        let path = normalize_repo_path(&entry.path);
        if path.is_empty() {
            continue;
        }
        let kind = match entry.type_.as_str() {
            "blob" if is_link(&entry.mode) => EntryKind::Symlink,
            "blob" => EntryKind::File,
            "tree" => EntryKind::Dir,
            "commit" => EntryKind::Submodule,
            _ => continue,
        };
        let mut ancestor = String::new();
        for part in path.split('/') {
            if !ancestor.is_empty() {
                ancestor.push('/');
            }
            ancestor.push_str(part);
            if ancestor == path {
                break;
            }
            nodes.entry(ancestor.clone()).or_insert_with(|| TreeNode {
                kind: EntryKind::Dir,
                sha: String::new(),
                size: None,
            });
        }
        nodes.insert(
            path,
            TreeNode {
                kind,
                sha: entry.sha,
                size: entry.size,
            },
        );
    }
    Ok(MemorySnapshot::from_fixture(
        SnapshotProvenance {
            repo: repo.to_string(),
            requested_ref: requested_ref.to_string(),
            resolved_ref: format!("refs/heads/{requested_ref}"),
            commit_sha: commit_sha.to_string(),
            tree_sha: tree_sha.to_string(),
            backend: "memory".to_string(),
            cache_state: "memory".to_string(),
        },
        nodes,
        limits,
        client,
    ))
}

#[cfg(test)]
mod blob_cache_tests {
    use super::*;

    #[test]
    fn blob_cache_enforces_budget() {
        let mut cache = BlobCache::new(8);
        let ok = Arc::new(vec![1, 2, 3, 4]);
        cache.insert("a".into(), ok).unwrap();
        let too_big = Arc::new(vec![0; 16]);
        let err = cache.insert("b".into(), too_big).unwrap_err();
        assert!(matches!(err, SnapshotError::MemoryPressure(_)));
    }
}
