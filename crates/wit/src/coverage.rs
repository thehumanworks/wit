//! Coverage of eligible files only. Filters are intentional exclusions, while
//! transport, API and cancellation errors still abort the operation.

use schemars::JsonSchema;
use serde::Serialize;

#[derive(Debug, Clone, Copy, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    Oversized,
    Binary,
    UnknownBuild,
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
    /// Only GitHub code search candidates were checked at the pinned commit.
    /// Narrow by path for an exhaustive scan.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub candidates_only: bool,
    pub skipped_files: usize,
    pub oversized: usize,
    /// Includes non-UTF-8 blobs.
    pub binary: usize,
    /// Files with unresolved Go build conditions, excluded from definite matches.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub unknown_build: usize,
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

fn is_zero(n: &usize) -> bool {
    *n == 0
}

pub(crate) const CANDIDATE_NOTE: &str =
    "GitHub candidates only. Absence is inconclusive. Narrow by path.";

/// Share the reason list in CLI and compact MCP text. Stay quiet about
/// filters that did not cause any gaps in this particular scan.
pub(crate) fn reasons(oversized: u64, binary: u64, build: u64) -> String {
    [
        (oversized, "oversized"),
        (binary, "binary or non-UTF-8"),
        (build, "unresolved Go build conditions"),
    ]
    .into_iter()
    .filter(|(n, _)| *n > 0)
    .map(|(n, what)| format!("{n} {what}"))
    .collect::<Vec<_>>()
    .join(", ")
}

#[derive(Default)]
pub struct ScanReport {
    pub candidates_only: bool,
    oversized: usize,
    binary: usize,
    unknown_build: usize,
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
            SkipReason::UnknownBuild => self.unknown_build += 1,
        }
        if self.paths.len() < self.path_limit {
            self.paths.push(SkippedPath {
                path: path.to_owned(),
                reason,
            });
        }
    }

    pub(crate) fn coverage(&self, has_more: bool, delivered: usize) -> Coverage {
        let skipped_files = self.oversized + self.binary + self.unknown_build;
        let complete = wit_contracts::ast::exhaustive(
            wit_contracts::rg::complete(has_more, self.stopped, skipped_files),
            self.candidates_only,
        );
        let mut query_status = Vec::new();
        if self.first_hits.len() > 1 {
            for rank in &self.first_hits {
                query_status.push(match rank {
                    Some(index) if *index < delivered => QueryStatus::Matched,
                    Some(_) => QueryStatus::Pending,
                    None if skipped_files > 0 || self.stopped || self.candidates_only => {
                        QueryStatus::Unknown
                    }
                    None => QueryStatus::NoMatch,
                });
            }
        }
        Coverage {
            complete,
            candidates_only: self.candidates_only,
            skipped_files,
            oversized: self.oversized,
            binary: self.binary,
            unknown_build: self.unknown_build,
            file_limit_reached: self.stopped,
            skipped_paths: self.paths.clone(),
            paths_truncated: self.path_limit != 0 && skipped_files > self.paths.len(),
            query_status,
        }
    }

    /// Keep stdout suitable for piping, even when the result is empty.
    pub fn warn(&self, limit: &str) {
        if self.candidates_only {
            eprintln!("warning: incomplete search. {CANDIDATE_NOTE}");
        }
        let skipped = self.oversized + self.binary + self.unknown_build;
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
            let details = reasons(
                self.oversized as u64,
                self.binary as u64,
                self.unknown_build as u64,
            );
            eprintln!("warning: incomplete search, skipped {skipped} {noun} ({details}){hint}");
            for entry in &self.paths {
                let reason = match entry.reason {
                    SkipReason::Oversized => "oversized",
                    SkipReason::Binary => "binary or non-UTF-8",
                    SkipReason::UnknownBuild => "unresolved Go build conditions",
                };
                eprintln!("skipped ({reason}): {}", entry.path);
            }
        }
    }
}
