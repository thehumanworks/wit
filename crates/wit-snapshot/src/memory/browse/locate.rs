//! GitHub indexes the default branch, not necessarily the pinned commit.
//! Its only contribution is a bounded set of repository-relative paths.
//! Never publish a candidate view as the pin's full index.
use super::*;

const SEARCH_HITS: usize = 16;
const LARGE_REPO_KIB: u64 = 512 * 1024;

pub struct SymbolIndex {
    pub snapshot: Arc<MemorySnapshot<ReqwestGitHubClient>>,
    pub candidates_only: bool,
}

/// Keep the latest search and its verified metadata for pagination. A later
/// query can evict it, so callers also bind cursors to the selected paths.
pub(super) struct Hints {
    large: bool,
    last: Mutex<Option<Search>>,
    oversized: OnceLock<String>,
}

impl Hints {
    pub(super) fn new(size_kib: Option<u64>) -> Self {
        Self {
            large: size_kib.is_some_and(|n| n >= LARGE_REPO_KIB),
            last: Mutex::default(),
            oversized: OnceLock::new(),
        }
    }

    fn cache(&self) -> SnapshotResult<std::sync::MutexGuard<'_, Option<Search>>> {
        self.last
            .lock()
            .map_err(|_| SnapshotError::Other("code search cache lock poisoned".into()))
    }
}

#[derive(Clone)]
struct Search {
    name: String,
    paths: Vec<String>,
    checked: BTreeMap<String, Option<TreeNode>>,
}

fn valid_path(path: &str) -> bool {
    path.len() <= 1024
        && !path.contains([':', '?', '#', '%', '\\'])
        && !path.chars().any(char::is_control)
        && normalize_repo_path(path) == path
        && path.split('/').count() <= 32
        && !path.split('/').any(|part| matches!(part, "" | "." | ".."))
}

impl MemoryPin<ReqwestGitHubClient> {
    /// Prefer complete scans when the pinned index fits. For a large
    /// repository, try a bounded search before fetching a recursive tree
    /// which GitHub frequently truncates. Size is a hint, never evidence.
    pub async fn symbol_index(
        &self,
        name: &str,
        max_files: usize,
        eligible: impl Fn(&str) -> bool,
    ) -> SnapshotResult<SymbolIndex> {
        self.symbol_index_with_owner(name, None, max_files, eligible)
            .await
    }

    /// Include a declaring type in the same bounded search when possible.
    /// Both terms have to pass the identifier check independently.
    pub async fn symbol_index_with_owner(
        &self,
        name: &str,
        owner: Option<&str>,
        max_files: usize,
        eligible: impl Fn(&str) -> bool,
    ) -> SnapshotResult<SymbolIndex> {
        let normal = |snapshot| SymbolIndex {
            snapshot,
            candidates_only: false,
        };
        let Some(hints) = self.hints.as_ref().filter(|_| {
            max_files > 0
                && self.backend.client.token.is_some()
                && is_full_sha(&self.provenance.commit_sha)
                && is_full_sha(&self.provenance.tree_sha)
                && wit_contracts::ast::hint_identifier(name.as_bytes())
        }) else {
            return self.index(&[]).await.map(normal).map_err(|err| match err {
                SnapshotError::OversizedTree(why) if self.backend.client.token.is_none() =>
                    SnapshotError::OversizedTree(format!("{why}. Symbol search is inconclusive. Authenticate to use GitHub code search candidates.")),
                other => other,
            });
        };

        // Use the complete search text as the cache key. Two owners with
        // the same method can have entirely different candidate files.
        let qualified = owner
            .filter(|s| wit_contracts::ast::hint_identifier(s.as_bytes()))
            .map(|s| format!("{s} {name}"));
        let terms = qualified.as_deref().unwrap_or(name);
        let locate = || self.candidates(hints, terms, max_files, &eligible);
        let mut miss = None;
        if hints.large && self.full.get().is_none() {
            match locate().await {
                Ok(snapshot) => return Ok(snapshot),
                Err(err) => miss = Some(err),
            }
        }
        let index = match hints.oversized.get() {
            Some(why) => Err(SnapshotError::OversizedTree(why.clone())),
            None => self.index(&[]).await,
        };
        match &index {
            Ok(snapshot) => {
                let count = snapshot
                    .nodes
                    .iter()
                    .filter(|(path, node)| node.kind == EntryKind::File && eligible(path))
                    .take(max_files.saturating_add(1))
                    .count();
                if count <= max_files {
                    return index.map(normal);
                }
            }
            Err(SnapshotError::OversizedTree(why)) => {
                hints.oversized.get_or_init(|| why.clone());
            }
            Err(_) => return index.map(normal),
        }
        // The regular bounded walk remains available if the index fits.
        // If neither source can help, never return an exhaustive empty result.
        let reason = if let Some(err) = miss {
            err
        } else {
            match locate().await {
                Ok(snapshot) => return Ok(snapshot),
                Err(err) => err,
            }
        };
        index.map(normal).map_err(|_| SnapshotError::Other(format!(
            "incomplete symbol search, absence is inconclusive: {reason}. Narrow by path to scan the pinned commit."
        )))
    }

    async fn search_paths(&self, name: &str) -> SnapshotResult<Search> {
        let repo = &self.provenance.repo;
        let q = crate::form_encode(&format!("{name} repo:{repo}"));
        let (status, body) = self
            .backend
            .client
            .get_json(&format!("/search/code?q={q}&per_page={SEARCH_HITS}"))
            .await?;
        if status != 200 {
            // Errors can contain sensitive response bodies. Only surface status.
            let reason = match status {
                429 | 403 => "rate limited or denied",
                401 => "authentication required",
                _ => "unavailable",
            };
            return Err(SnapshotError::Other(format!(
                "GitHub code search {reason} (HTTP {status})"
            )));
        }
        let malformed = || SnapshotError::Other("invalid GitHub code search response".into());
        let value: serde_json::Value = serde_json::from_str(&body).map_err(|_| malformed())?;
        let hits = value["items"].as_array().ok_or_else(malformed)?;
        let mut paths = Vec::new();
        for item in hits.iter().take(SEARCH_HITS) {
            if item["repository"]["full_name"]
                .as_str()
                .is_some_and(|r| r.eq_ignore_ascii_case(repo))
                && let Some(path) = item["path"].as_str()
                && valid_path(path)
                && !paths.iter().any(|seen| seen == path)
            {
                paths.push(path.to_owned());
            }
        }
        Ok(Search {
            name: name.into(),
            paths,
            checked: BTreeMap::new(),
        })
    }

    async fn candidates(
        &self,
        hints: &Hints,
        name: &str,
        max_files: usize,
        eligible: &impl Fn(&str) -> bool,
    ) -> SnapshotResult<SymbolIndex> {
        let cached = hints.cache()?.as_ref().filter(|s| s.name == name).cloned();
        let mut search = match cached {
            Some(search) => search,
            None => self.search_paths(name).await?,
        };
        let selected: Vec<_> = search
            .paths
            .iter()
            .filter(|path| eligible(path))
            .take(MAX_SCOPED_PATHS)
            .collect();
        if let Some(full) = self.full.get() {
            for path in &selected {
                search
                    .checked
                    .insert((*path).clone(), full.nodes.get(*path).cloned());
            }
        } else {
            let missing: Vec<_> = selected
                .iter()
                .filter(|path| !search.checked.contains_key(**path))
                .map(|path| (*path).clone())
                .collect();
            if !missing.is_empty() {
                let nodes = self
                    .verify_paths(&missing, selected.len() <= max_files)
                    .await?;
                for path in missing {
                    search
                        .checked
                        .insert(path.clone(), nodes.get(&path).cloned());
                }
            }
        }
        let nodes: Directory = selected
            .into_iter()
            .filter_map(|path| {
                let node = search.checked.get(path)?.as_ref()?;
                (node.kind == EntryKind::File && is_full_sha(&node.sha))
                    .then(|| (path.clone(), node.clone()))
            })
            .take(max_files)
            .collect();
        *hints.cache()? = Some(search);
        if nodes.is_empty() {
            return Err(SnapshotError::Other(
                "GitHub code search provided no usable paths at this commit".into(),
            ));
        }
        Ok(SymbolIndex {
            snapshot: Arc::new(self.view(nodes)),
            candidates_only: true,
        })
    }

    /// Resolve paths against Commit.file in one batch. On a stale hit or
    /// unavailable GraphQL, walk only ancestors, never the hit's subtree.
    async fn verify_paths(&self, paths: &[String], text: bool) -> SnapshotResult<Directory> {
        if let Some(nodes) = self
            .backend
            .pinned_files(&self.provenance, paths, text, &self.blobs)
            .await?
        {
            return Ok(nodes);
        }
        let mut nodes = Directory::new();
        for path in paths {
            match self.lookup(path).await {
                Ok(node) => {
                    nodes.insert(path.clone(), node);
                }
                Err(SnapshotError::MissingPath(_)) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(nodes)
    }
}
