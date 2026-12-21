//! Resolve Git tree entries without consulting a working tree or the host OS.
use crate::{SnapshotError, SnapshotResult};
use std::collections::VecDeque;
use wit_contracts::paths::{follow_link, parent};

/// Apply before fetching or decoding a link blob, independently of file limits.
pub const MAX_LINK_BYTES: u64 = wit_contracts::paths::MAX_LINK_BYTES as u64;

/// Walk normalized repository-relative names one component at a time. The
/// caller looks up each returned prefix in the same immutable root tree.
/// Only a directory may be followed by more components. For a symlink call
/// `follow` with its exact blob text instead of descending into it.
pub struct SymlinkPath {
    path: String,
    pending: VecDeque<String>,
    hops: usize,
}

impl SymlinkPath {
    pub fn new(path: &str) -> SnapshotResult<Self> {
        let mut pending = VecDeque::new();
        if !path.is_empty() {
            for part in path.split('/') {
                if matches!(part, "" | "." | "..") || part.contains('\0') {
                    return Err(SnapshotError::MissingPath(path.into()));
                }
                pending.push_back(part.into());
            }
        }
        Ok(Self {
            path: String::new(),
            pending,
            hops: 0,
        })
    }

    /// A Git entry already looked up at this exact path has real directory
    /// ancestors. We can ask for a regular file in one more lookup provided
    /// no '..' would cancel an as-yet unverified directory (possibly a link).
    #[cfg(feature = "http")]
    pub(crate) fn direct_file(path: &str, target: &str) -> SnapshotResult<Option<String>> {
        let mut cursor = Self {
            path: path.to_owned(),
            pending: VecDeque::new(),
            hops: 0,
        };
        cursor.follow(target)?;
        if target.ends_with('/') || target.ends_with("/.") || target.ends_with("/..") {
            return Ok(None);
        }
        if cursor.next_path()?.is_none() || cursor.pending.iter().any(|part| part == "..") {
            return Ok(None);
        }
        while cursor.next_path()?.is_some() {}
        let file = cursor.finish();
        Ok((crate::normalize_repo_path(&file) == file).then_some(file))
    }

    pub fn has_suffix(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Process '..' after resolving earlier links, never lexically in advance.
    pub fn next_path(&mut self) -> SnapshotResult<Option<&str>> {
        while let Some(part) = self.pending.pop_front() {
            match part.as_str() {
                "." | "" => continue,
                ".." => self.pop_component()?,
                _ => {
                    if !self.path.is_empty() {
                        self.path.push('/');
                    }
                    self.path.push_str(&part);
                    return Ok(Some(&self.path));
                }
            }
        }
        Ok(None)
    }

    fn pop_component(&mut self) -> SnapshotResult<()> {
        let end = parent(self.path.as_bytes())
            .ok_or_else(|| SnapshotError::Other("symlink escapes the repository root".into()))?;
        self.path.truncate(end);
        Ok(())
    }

    pub fn follow(&mut self, target: &str) -> SnapshotResult<()> {
        if !follow_link(target.as_bytes(), self.hops) {
            return Err(SnapshotError::Other(format!(
                "unsafe symlink target or too many symlinks at {}",
                self.path
            )));
        }
        self.hops += 1;
        self.pop_component()?;
        for part in target.rsplit('/') {
            self.pending.push_front(part.into());
        }
        Ok(())
    }

    /// After `next_path` returned None, this is the canonical path. An empty
    /// string denotes the repository root.
    pub fn finish(self) -> String {
        self.path
    }
}

#[cfg(all(test, feature = "http"))]
mod tests {
    use super::SymlinkPath;

    #[test]
    fn direct_files_never_normalize_through_an_unverified_directory() {
        let predict = |target| SymlinkPath::direct_file("src/alias", target).unwrap();
        assert_eq!(predict("../lib.rs").as_deref(), Some("lib.rs"));
        assert_eq!(predict("./here//file").as_deref(), Some("src/here/file"));
        assert_eq!(predict("nested/../file"), None);
        for directory in ["dir/", "dir/.", "dir/..", "."] {
            assert_eq!(predict(directory), None);
        }
        for bad in ["/root", "../../outside", "C:/outside", "target\n"] {
            assert!(SymlinkPath::direct_file("src/alias", bad).is_err());
        }
    }
}
