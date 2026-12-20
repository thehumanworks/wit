//! Coverage of eligible files only. Filters are intentional exclusions, while
//! transport, API and cancellation errors still abort the operation.

use schemars::JsonSchema;
use serde::Serialize;

#[derive(Debug, Clone, Copy, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    Oversized,
    Binary,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct SkippedPath {
    pub path: String,
    pub reason: SkipReason,
}

#[derive(Debug, Clone, Copy, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum QueryStatus {
    /// A hit has appeared on this page or an earlier one.
    Matched,
    /// The first hit is on a later page.
    Pending,
    /// No hit in an exhaustive scan.
    NoMatch,
    /// No hit observed, but some files could not be searched.
    Unknown,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Coverage {
    /// False if results remain, the scan stopped early, or files were skipped.
    pub complete: bool,
    pub skipped_files: usize,
    pub oversized: usize,
    /// Includes non-UTF-8 blobs.
    pub binary: usize,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub file_limit_reached: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_paths: Vec<SkippedPath>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub paths_truncated: bool,
    /// For multi-query searches, in request order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub query_status: Vec<QueryStatus>,
}

#[derive(Default)]
pub struct ScanReport {
    oversized: usize,
    binary: usize,
    paths: Vec<SkippedPath>,
    path_limit: usize,
    pub stopped: bool,
    pub(crate) first_hits: Vec<Option<usize>>,
}

impl ScanReport {
    pub fn new(show_skipped: bool) -> Self {
        Self {
            path_limit: if show_skipped { usize::MAX } else { 0 },
            ..Self::default()
        }
    }

    pub(crate) fn for_page(show_skipped: bool) -> Self {
        Self {
            path_limit: if show_skipped { 20 } else { 0 },
            ..Self::default()
        }
    }

    pub(crate) fn skip(&mut self, path: &str, reason: SkipReason) {
        match reason {
            SkipReason::Oversized => self.oversized += 1,
            SkipReason::Binary => self.binary += 1,
        }
        if self.paths.len() < self.path_limit {
            self.paths.push(SkippedPath {
                path: path.to_owned(),
                reason,
            });
        }
    }

    pub(crate) fn coverage(&self, has_more: bool, delivered: usize) -> Coverage {
        let skipped_files = self.oversized + self.binary;
        let complete = wit_contracts::rg::complete(has_more, self.stopped, skipped_files);
        let mut query_status = Vec::new();
        if self.first_hits.len() > 1 {
            for rank in &self.first_hits {
                query_status.push(match rank {
                    Some(index) if *index < delivered => QueryStatus::Matched,
                    Some(_) => QueryStatus::Pending,
                    None if skipped_files > 0 || self.stopped => QueryStatus::Unknown,
                    None => QueryStatus::NoMatch,
                });
            }
        }
        Coverage {
            complete,
            skipped_files,
            oversized: self.oversized,
            binary: self.binary,
            file_limit_reached: self.stopped,
            skipped_paths: self.paths.clone(),
            paths_truncated: self.path_limit != 0 && skipped_files > self.paths.len(),
            query_status,
        }
    }

    /// Keep stdout suitable for piping, even when the result is empty.
    pub fn warn(&self, limit: &str) {
        let skipped = self.oversized + self.binary;
        if wit_contracts::rg::complete(false, self.stopped, skipped) {
            return;
        }
        if self.stopped {
            eprintln!("warning: incomplete search ({limit} reached)");
        }
        if skipped > 0 {
            let hint = if self.path_limit == 0 {
                ". Use --show-skipped for paths"
            } else {
                ""
            };
            let noun = if skipped == 1 { "file" } else { "files" };
            eprintln!(
                "warning: incomplete search, skipped {skipped} {noun} ({} oversized, {} binary or non-UTF-8){hint}",
                self.oversized, self.binary
            );
            for entry in &self.paths {
                let reason = match entry.reason {
                    SkipReason::Oversized => "oversized",
                    SkipReason::Binary => "binary or non-UTF-8",
                };
                eprintln!("skipped ({reason}): {}", entry.path);
            }
        }
    }
}
