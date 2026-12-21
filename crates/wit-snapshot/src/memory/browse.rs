//! A commit can be pinned without indexing the whole repository. Keep
//! shallow directories separate from the complete index: a successful ls
//! must never turn a later search into a silent partial scan.
use super::*;
use std::sync::OnceLock;
use wit_contracts::navigation::descend;

mod locate;
pub use locate::SymbolIndex;

type Directory = BTreeMap<String, TreeNode>;

#[derive(Default)]
struct Directories {
    entries: usize,
    by_oid: BTreeMap<String, Arc<Directory>>,
}

/// Immutable repository identity, shared directory and blob caches, and an
/// optional full index built only when a command actually needs one.
pub struct MemoryPin<C> {
    backend: MemoryBackend<C>,
    provenance: SnapshotProvenance,
    initial_dir: Option<(String, String)>,
    directories: Mutex<Directories>,
    blobs: Arc<Mutex<BlobCache>>,
    full: OnceLock<Arc<MemorySnapshot<C>>>,
    hints: Option<locate::Hints>,
}

fn directory(entries: Vec<GitTreeEntry>, strict_oid: bool) -> SnapshotResult<Directory> {
    let mut nodes = BTreeMap::new();
    let invalid =
        || SnapshotError::Other("incomplete listing: invalid GitHub directory entry".into());
    for entry in entries {
        let kind = match entry.type_.as_str() {
            "blob" if is_link(&entry.mode) => EntryKind::Symlink,
            "blob" => EntryKind::File,
            "tree" => EntryKind::Dir,
            "commit" => EntryKind::Submodule,
            _ => return Err(invalid()),
        };
        if matches!(entry.path.as_str(), "" | "." | "..")
            || entry.path.contains(['/', '\0'])
            || entry.sha.is_empty()
            || !entry
                .sha
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-')
            || (strict_oid && !is_full_sha(&entry.sha))
        {
            return Err(invalid());
        }
        let node = TreeNode {
            kind,
            sha: entry.sha,
            size: entry.size,
        };
        if nodes.insert(entry.path, node).is_some() {
            return Err(invalid());
        }
    }
    Ok(nodes)
}

impl<C: GitHubHttpClient + 'static> MemoryBackend<C> {
    /// Resolve a public repository once. When authenticated GitHub can
    /// supply the immediate root entries in the same round trip.
    pub async fn pin(&self, repo: &str, branch: Option<&str>) -> SnapshotResult<MemoryPin<C>> {
        self.pin_at(repo, branch, "").await
    }

    /// For a known directory, request its entries directly at pin time.
    /// The path is an optimisation hint and does not change the pin's scope.
    pub async fn pin_at(
        &self,
        repo: &str,
        branch: Option<&str>,
        path: &str,
    ) -> SnapshotResult<MemoryPin<C>> {
        split_owner_repo(repo)?;
        let path = normalize_repo_path(path);
        if !path.is_empty() && path.split('/').any(|part| matches!(part, "" | "." | "..")) {
            return Err(SnapshotError::MissingPath(path));
        }
        let reference = branch
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("HEAD");
        if let Some(body) = self
            .client
            .file_batch(
                repo,
                reference,
                std::slice::from_ref(&path),
                false,
                self.limits.memory_budget_bytes,
            )
            .await
            && let Some(commit) = files::checked_commit(&body, reference, repo)?
        {
            let mut pin = self.resolved_pin(files::provenance(commit, repo, reference));
            pin.hints = Some(locate::Hints::new(
                body["data"]["repository"]["diskUsage"].as_u64(),
            ));
            let object = if path.is_empty() {
                &commit["tree"]
            } else {
                &commit["f0"]["object"]
            };
            if let Some(oid) = object["oid"].as_str().filter(|s| is_full_sha(s))
                && let Some(rows) = object["entries"].as_array()
            {
                // Tree.entries has no truncation flag. At GitHub's directory
                // boundary, or on malformed data, use the pinned REST tree.
                if rows.len() < 1000
                    && rows.len() <= self.limits.max_tree_entries
                    && let Ok(entries) = serde_json::from_value(object["entries"].clone())
                    && let Ok(entries) = directory(entries, true)
                {
                    pin.remember(oid, Arc::new(entries))?;
                }
                if !path.is_empty() {
                    pin.initial_dir = Some((path, oid.into()));
                }
            }
            return Ok(pin);
        }
        let (provenance, size) = self.resolve(repo, branch).await?;
        let mut pin = self.resolved_pin(provenance);
        pin.hints = Some(locate::Hints::new(size));
        Ok(pin)
    }

    pub(super) fn resolved_pin(&self, provenance: SnapshotProvenance) -> MemoryPin<C> {
        MemoryPin {
            backend: MemoryBackend {
                client: self.client.clone(),
                limits: self.limits.clone(),
            },
            provenance,
            initial_dir: None,
            directories: Mutex::default(),
            blobs: Arc::new(Mutex::new(BlobCache::new(self.limits.memory_budget_bytes))),
            full: OnceLock::new(),
            hints: None,
        }
    }
}

impl<C: GitHubHttpClient + 'static> MemoryPin<C> {
    /// Bind an already indexed scope or offline fixture. No operation can
    /// escape that scope by opening a fresh index for the parent repository.
    pub fn from_snapshot(snapshot: MemorySnapshot<C>) -> Self {
        Self {
            backend: MemoryBackend {
                client: snapshot.client.clone(),
                limits: snapshot.limits.clone(),
            },
            provenance: snapshot.provenance.clone(),
            initial_dir: None,
            directories: Mutex::default(),
            blobs: snapshot.blobs.clone(),
            full: OnceLock::from(Arc::new(snapshot)),
            hints: None,
        }
    }

    pub fn provenance(&self) -> &SnapshotProvenance {
        &self.provenance
    }

    fn view(&self, nodes: Directory) -> MemorySnapshot<C> {
        MemorySnapshot {
            client: self.backend.client.clone(),
            limits: self.backend.limits.clone(),
            provenance: self.provenance.clone(),
            nodes,
            followed: BTreeMap::new(),
            scope: None,
            blobs: self.blobs.clone(),
        }
    }

    fn cache(&self) -> SnapshotResult<std::sync::MutexGuard<'_, Directories>> {
        self.directories
            .lock()
            .map_err(|_| SnapshotError::Other("directory cache lock poisoned".into()))
    }

    fn remember(&self, sha: &str, directory: Arc<Directory>) -> SnapshotResult<()> {
        let mut cache = self.cache()?;
        if cache.by_oid.contains_key(sha) {
            return Ok(());
        }
        let budget = self.backend.limits.max_tree_entries;
        let cost = directory.len().max(1);
        if cost > budget {
            return Ok(());
        }
        while cache.entries > budget - cost {
            let Some((_, evicted)) = cache.by_oid.pop_first() else {
                break;
            };
            cache.entries -= evicted.len().max(1);
        }
        cache.entries += cost;
        cache.by_oid.insert(sha.to_owned(), directory);
        Ok(())
    }

    async fn children(&self, sha: &str) -> SnapshotResult<Arc<Directory>> {
        if let Some(hit) = self.cache()?.by_oid.get(sha) {
            return Ok(hit.clone());
        }
        let tree = self
            .backend
            .fetch_tree(&self.provenance, sha, false)
            .await?;
        let entries = Arc::new(directory(tree.tree, is_full_sha(sha))?);
        self.remember(sha, entries.clone())?;
        Ok(entries)
    }

    async fn lookup(&self, path: &str) -> SnapshotResult<TreeNode> {
        if let Some((base, oid)) = &self.initial_dir
            && base == path
        {
            return Ok(TreeNode {
                kind: EntryKind::Dir,
                sha: oid.clone(),
                size: None,
            });
        }
        let mut node = TreeNode {
            kind: EntryKind::Dir,
            sha: self.provenance.tree_sha.clone(),
            size: None,
        };
        if !path.is_empty() {
            for part in path.split('/') {
                if node.kind != EntryKind::Dir || matches!(part, "" | "." | "..") {
                    return Err(SnapshotError::MissingPath(path.into()));
                }
                node = self
                    .children(&node.sha)
                    .await?
                    .get(part)
                    .ok_or_else(|| SnapshotError::MissingPath(path.into()))?
                    .clone();
            }
        }
        Ok(node)
    }

    /// Most explicit paths need only the normal tree lookup. A link at
    /// any component requires walking from the same pinned root again.
    async fn prepare(
        &self,
        view: &mut MemorySnapshot<C>,
        path: String,
    ) -> SnapshotResult<(String, TreeNode)> {
        let direct = match view.nodes.get(&path) {
            Some(node) => Ok(node.clone()),
            None => self.lookup(&path).await,
        };
        match direct {
            Ok(node) if node.kind == EntryKind::Symlink => {}
            Err(SnapshotError::MissingPath(_)) => {}
            other => return Ok((path, other?)),
        }
        let destination = view
            .trace(&path, |part| async move { self.lookup(&part).await })
            .await?;
        let resolved = destination.path.clone();
        let node = match view.nodes.get(&resolved) {
            Some(node) => node.clone(),
            None => self.lookup(&resolved).await?,
        };
        view.followed.insert(path, destination);
        Ok((resolved, node))
    }

    fn check_count(&self, count: usize) -> SnapshotResult<()> {
        if count > self.backend.limits.max_tree_entries {
            return Err(SnapshotError::OversizedTree(
                "incomplete listing: narrow the path or depth".into(),
            ));
        }
        Ok(())
    }

    /// Materialise a prefix in repository-relative byte order. A sorted
    /// frontier handles siblings such as a.rs sorting before a/child.
    /// Only use this view for a listing, never as a recursive search index.
    pub async fn listing(
        &self,
        path: &str,
        depth: usize,
        limit: usize,
    ) -> SnapshotResult<Arc<MemorySnapshot<C>>> {
        if let Some(index) = self.full.get() {
            return Ok(index.clone());
        }
        let mut view = self.view(Directory::new());
        let (base, root) = self.prepare(&mut view, normalize_repo_path(path)).await?;
        if root.kind != EntryKind::Dir {
            return Err(SnapshotError::Other(format!("{base} is not a directory")));
        }
        let mut pending = BTreeMap::from([(base.clone(), (root, 0usize))]);
        let mut seen = 0;
        while let Some((path, (node, level))) = pending.pop_first() {
            if level != 0 {
                seen += 1;
            }
            if descend(node.kind == EntryKind::Dir, level, depth, seen, limit) {
                let children = self.children(&node.sha).await?;
                let prefix = if path.is_empty() {
                    String::new()
                } else {
                    format!("{path}/")
                };
                for (name, child) in children.iter() {
                    pending.insert(format!("{prefix}{name}"), (child.clone(), level + 1));
                    // Discard only entries that cannot belong to this prefix.
                    if pending.len() > limit - seen {
                        pending.pop_last();
                    }
                }
                self.check_count(seen.saturating_add(pending.len()))?;
            }
            if !path.is_empty() {
                view.nodes.insert(path, node);
            }
            if seen >= limit {
                break;
            }
        }
        Ok(Arc::new(view))
    }

    /// Files need only their ancestor directories. A directory scan loads
    /// the selected subtree. Only an unscoped scan needs the recursive root.
    pub async fn index(&self, paths: &[String]) -> SnapshotResult<Arc<MemorySnapshot<C>>> {
        if let Some(index) = self.full.get() {
            return Ok(index.clone());
        }
        let paths: Vec<_> = paths.iter().map(|p| normalize_repo_path(p)).collect();
        if paths.is_empty() || paths.iter().any(|p| p.is_empty() || p == ".") {
            let snapshot = self
                .backend
                .open_tree(self.provenance.clone(), None)
                .await?;
            return Ok(self
                .full
                .get_or_init(|| Arc::new(self.view(snapshot.nodes)))
                .clone());
        }
        self.select(paths).await.map(Arc::new)
    }

    pub(super) async fn select(&self, paths: Vec<String>) -> SnapshotResult<MemorySnapshot<C>> {
        let mut view = self.view(Directory::new());
        self.extend(&mut view, paths).await?;
        Ok(view)
    }

    pub(super) async fn extend(
        &self,
        view: &mut MemorySnapshot<C>,
        paths: Vec<String>,
    ) -> SnapshotResult<()> {
        for requested in paths {
            if view.followed.contains_key(&requested) {
                continue;
            }
            let (path, node) = self.prepare(view, requested).await?;
            if view.nodes.contains_key(&path) {
                continue;
            }
            if node.kind == EntryKind::Dir {
                let tree = self
                    .backend
                    .open_tree(self.provenance.clone(), Some((&path, &node.sha)))
                    .await?;
                // An implied ancestor is not evidence that its entire tree
                // was indexed. A later link can select that parent.
                view.nodes
                    .extend(tree.nodes.into_iter().filter(|(name, _)| {
                        wit_contracts::paths::relative(name.as_bytes(), path.as_bytes()).is_some()
                    }));
            } else {
                view.nodes.insert(path, node);
            }
            self.check_count(view.nodes.len())?;
        }
        Ok(())
    }
}
