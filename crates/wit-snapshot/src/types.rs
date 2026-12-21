use serde::{Deserialize, Serialize};

/// Provenance carried with every open snapshot (matches disk/MCP identity shape).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotProvenance {
    pub repo: String,
    pub requested_ref: String,
    pub resolved_ref: String,
    pub commit_sha: String,
    pub tree_sha: String,
    /// `memory` or `disk`.
    pub backend: String,
    /// Cache freshness label; memory reports `memory` (Architect lock for MCP CacheProvenance.state).
    pub cache_state: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    File,
    /// Git mode 120000. Only explicit paths follow links.
    Symlink,
    Dir,
    /// A gitlink at this commit. Never read or descend into another repository.
    Submodule,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirEntry {
    pub name: String,
    pub kind: EntryKind,
    pub path: String,
    pub blob_sha: Option<String>,
    pub size_bytes: Option<u64>,
    pub is_binary: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreeEntry {
    pub path: String,
    pub kind: EntryKind,
    pub blob_sha: Option<String>,
    pub size_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreeView {
    pub root: String,
    pub entries: Vec<TreeEntry>,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileContent {
    pub path: String,
    pub blob_sha: String,
    pub size_bytes: u64,
    pub text: String,
    pub is_binary: bool,
}
