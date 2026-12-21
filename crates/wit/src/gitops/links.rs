//! Resolve explicit paths inside a Git tree. Link text is repository data:
//! never use host filesystem paths, the worktree, or another repository.
use super::ops::{IgnoreMatcher, not_found_message};
use anyhow::{Context, Result, bail, ensure};
use gix::{ObjectId, Repository, Tree};
use wit_snapshot::{FileContent, MAX_LINK_BYTES, SymlinkPath, normalize_repo_path};

struct Destination {
    path: String,
    blob: Option<ObjectId>,
}

/// A missing request keeps ordinary spelling suggestions. A broken link
/// never falls through to a successful empty scan or to host resolution.
fn walk(
    repo: &Repository,
    tree: &Tree<'_>,
    path: &str,
    allowed: impl Fn(&str) -> bool,
) -> Result<Option<Destination>> {
    let mut cursor = SymlinkPath::new(path)?;
    let mut followed = false;
    let mut blob = None;
    while let Some(prefix) = cursor.next_path()? {
        let Some(entry) = tree.lookup_entry(prefix.split('/').map(str::as_bytes))? else {
            if followed {
                bail!("broken symlink in {path}: target path not found: {prefix}");
            }
            return Ok(None);
        };
        let mode = entry.mode();
        // Normal scan filters may drop one of several requested files.
        // A redirect must preserve exclusions on the original spelling,
        // intermediate links and the destination (including ancestors).
        if mode.is_link() && !followed {
            ensure!(
                allowed(path)
                    && path
                        .match_indices('/')
                        .all(|(end, _)| allowed(&path[..end])),
                "symlink path '{path}' is excluded"
            );
        }
        if followed {
            ensure!(allowed(prefix), "symlink path '{prefix}' is excluded");
        }
        if mode.is_link() {
            let header = repo.find_header(entry.object_id())?;
            ensure!(
                header.size() <= MAX_LINK_BYTES,
                "symlink target too long at {prefix}"
            );
            let link = entry.object()?.try_into_blob()?;
            let target = std::str::from_utf8(&link.data).context("non-UTF-8 symlink target")?;
            cursor.follow(target)?;
            followed = true;
        } else if mode.is_commit() {
            bail!("cannot follow submodule at {prefix}");
        } else if !mode.is_tree() {
            ensure!(
                mode.is_blob() && !cursor.has_suffix(),
                "not a directory in path: {path}"
            );
            blob = Some(entry.object_id());
        }
    }
    let path = cursor.finish();
    ensure!(
        normalize_repo_path(&path) == path,
        "ambiguous symlink destination"
    );
    Ok(Some(Destination { path, blob }))
}

fn lookup(
    repo: &Repository,
    path: &str,
    ignore: &IgnoreMatcher,
    directory: bool,
) -> Result<Destination> {
    let path = normalize_repo_path(path);
    let tree = repo.head_commit()?.tree()?;
    walk(repo, &tree, &path, |p| !ignore.is_ignored(p))?
        .with_context(|| not_found_message(repo, &path, directory))
}

pub fn resolve_path(
    repo: &Repository,
    path: &str,
    ignore: &IgnoreMatcher,
    directory: bool,
) -> Result<String> {
    let target = lookup(repo, path, ignore, directory)?;
    if directory && target.blob.is_some() {
        bail!("{path} is not a directory");
    }
    Ok(target.path)
}

pub fn read_file_at(repo: &Repository, path: &str, ignore: &IgnoreMatcher) -> Result<FileContent> {
    ensure!(
        !ignore.is_ignored(path),
        "File '{path}' is excluded by --ignore"
    );
    let target = lookup(repo, path, ignore, false)?;
    let oid = target.blob.with_context(|| format!("Not a file: {path}"))?;
    let blob = repo.find_object(oid)?.try_into_blob()?;
    let content = std::str::from_utf8(&blob.data)?;
    Ok(FileContent {
        path: target.path,
        blob_sha: oid.to_string(),
        size_bytes: content.len() as u64,
        is_binary: content.contains('\0'),
        text: content.to_owned(),
    })
}

/// MCP snapshots are immutable. Look up the pinned commit directly even
/// when the repository has a working tree or its HEAD is a moving branch.
pub(crate) fn pinned_path(
    repo: &Repository,
    commit: &str,
    path: &str,
    allowed: impl Fn(&str) -> bool,
) -> Result<String> {
    let tree = repo
        .find_commit(ObjectId::from_hex(commit.as_bytes())?)?
        .tree()?;
    Ok(walk(repo, &tree, path, allowed)?
        .with_context(|| format!("path not found: {path}"))?
        .path)
}
