//! Explicit Git links are resolved within a single commit. A shallow view
//! retains the route for subsequent exclusion checks, not the intermediate
//! directories as scan candidates. An existing full or restricted index
//! never fetches a new tree to complete a missing destination.
use super::*;
use crate::{MAX_LINK_BYTES, SymlinkPath};

pub(super) struct Destination {
    pub path: String,
    pub(super) via: Vec<String>,
}

impl Destination {
    fn check(&self, allowed: impl Fn(&str) -> bool) -> SnapshotResult<String> {
        for path in self.via.iter().chain([&self.path]) {
            if !allowed(path)
                || path
                    .match_indices('/')
                    .any(|(end, _)| !allowed(&path[..end]))
            {
                return Err(SnapshotError::Other(format!(
                    "symlink path '{path}' is excluded"
                )));
            }
        }
        Ok(self.path.clone())
    }
}

impl<C: GitHubHttpClient + 'static> MemorySnapshot<C> {
    /// Return the repository-relative destination to use for citations,
    /// metadata and path selection. The empty path is the repository root.
    pub async fn resolve_path(&self, path: &str) -> SnapshotResult<String> {
        self.resolve_path_filtered(path, |_| true).await
    }

    /// A link cannot be used to bypass an exclusion on its name, another
    /// link in the chain or the final destination.
    pub async fn resolve_path_filtered(
        &self,
        path: &str,
        allowed: impl Fn(&str) -> bool,
    ) -> SnapshotResult<String> {
        let path = normalize_repo_path(path);
        if let Some(target) = self.followed.get(&path) {
            return target.check(allowed);
        }
        if path.is_empty()
            || self
                .nodes
                .get(&path)
                .is_some_and(|node| matches!(node.kind, EntryKind::File | EntryKind::Dir))
        {
            return Ok(path);
        }
        let destination = self
            .trace(&path, |prefix| {
                // A shallow nested index may omit the ancestors of its root.
                let ancestor = format!("{prefix}/");
                let implicit = self
                    .nodes
                    .range(ancestor.clone()..)
                    .next()
                    .is_some_and(|(name, _)| name.starts_with(&ancestor));
                std::future::ready(if implicit {
                    Ok(TreeNode {
                        kind: EntryKind::Dir,
                        sha: String::new(),
                        size: None,
                    })
                } else {
                    Err(SnapshotError::MissingPath(prefix))
                })
            })
            .await?;
        if let Some(scope) = &self.scope
            && wit_contracts::paths::relative(destination.path.as_bytes(), scope.as_bytes())
                .is_none()
        {
            return Err(SnapshotError::Other(format!(
                "symlink '{path}' escapes the session scope"
            )));
        }
        destination.check(allowed)
    }

    /// The lookup fallback is supplied only during a pinned shallow open.
    pub(super) async fn trace<F: Future<Output = SnapshotResult<TreeNode>>>(
        &self,
        path: &str,
        lookup: impl Fn(String) -> F,
    ) -> SnapshotResult<Destination> {
        let mut walk = SymlinkPath::new(path)?;
        let mut via = vec![path.to_owned()];
        while let Some(prefix) = walk.next_path()? {
            let node = match self.nodes.get(prefix) {
                Some(node) => node.clone(),
                None => match lookup(prefix.to_owned()).await {
                    Err(SnapshotError::MissingPath(_)) if via.len() > 1 => {
                        return Err(SnapshotError::Other(format!(
                            "symlink '{path}' points to a missing or out-of-scope path: {prefix}"
                        )));
                    }
                    Err(SnapshotError::MissingPath(_)) => {
                        return Err(SnapshotError::MissingPath(path.to_owned()));
                    }
                    result => result?,
                },
            };
            match node.kind {
                EntryKind::Symlink => {
                    via.push(prefix.to_owned());
                    let target = self
                        .text(
                            &node.sha,
                            node.size,
                            MAX_LINK_BYTES.min(self.limits.max_blob_bytes),
                            prefix,
                            usize::MAX,
                        )
                        .await?;
                    walk.follow(&target)?;
                }
                EntryKind::Submodule => {
                    return Err(SnapshotError::Other(format!(
                        "cannot follow submodule: {prefix}"
                    )));
                }
                EntryKind::File if walk.has_suffix() => {
                    return Err(SnapshotError::Other(format!(
                        "not a directory in path: {path}"
                    )));
                }
                _ => {}
            }
        }
        let path = walk.finish();
        if normalize_repo_path(&path) != path {
            return Err(SnapshotError::Other("ambiguous symlink destination".into()));
        }
        Ok(Destination { path, via })
    }
}
