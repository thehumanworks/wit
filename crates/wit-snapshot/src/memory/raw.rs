//! A named large file comes from the Git blob selected by the pinned tree.
//! Never interpret a truncated JSON envelope as raw source and never publish
//! a prefix to the shared blob cache.
use super::*;
use wit_contracts::cache::{cache_whole, fits_chunk};

impl ReqwestGitHubClient {
    pub(super) async fn fetch_raw(
        &self,
        repo: &str,
        sha: &str,
        size: u64,
        through: usize,
    ) -> SnapshotResult<Vec<u8>> {
        split_owner_repo(repo)?;
        if !is_full_sha(sha) || !fits_chunk(0, 0, size) {
            return Err(SnapshotError::Other("invalid large blob metadata".into()));
        }
        let mut response = self
            .api_get(&format!("/repos/{repo}/git/blobs/{sha}"))?
            .header("Accept", "application/vnd.github.raw+json")
            .header("Accept-Encoding", "identity")
            .send()
            .await
            .map_err(|_| SnapshotError::Other("GitHub blob request failed".into()))?;
        let status = response.status().as_u16();
        if status != 200 {
            let exhausted = response
                .headers()
                .get("x-ratelimit-remaining")
                .is_some_and(|v| v == "0");
            return Err(SnapshotError::from_status(
                status,
                if exhausted { "rate limit exceeded" } else { "" },
                repo,
            ));
        }
        let headers = response.headers();
        let raw = headers
            .get("x-github-media-type")
            .and_then(|h| h.to_str().ok())
            .is_some_and(|v| v.split(';').any(|part| part.trim() == "param=raw"));
        let mime = headers
            .get("content-type")
            .and_then(|h| h.to_str().ok())
            .and_then(|v| v.split(';').next())
            .unwrap_or("");
        if (!raw && !matches!(mime, "text/plain" | "application/octet-stream"))
            || headers.contains_key("content-range")
            || response
                .content_length()
                .is_some_and(|length| length != size)
        {
            return Err(SnapshotError::Other(
                "GitHub raw response disagrees with the pinned blob".into(),
            ));
        }

        let mut bytes = Vec::new();
        let mut left = through;
        // End early only on a complete line. If we reached the indexed
        // length, verify EOF too before permitting reuse as a whole blob.
        while left > 0 || bytes.len() as u64 == size {
            let Some(chunk) = response
                .chunk()
                .await
                .map_err(|_| SnapshotError::Other("incomplete GitHub blob response".into()))?
            else {
                break;
            };
            if !fits_chunk(bytes.len(), chunk.len(), size) {
                return Err(SnapshotError::Other(
                    "GitHub blob exceeds indexed size".into(),
                ));
            }
            let take = if left == usize::MAX {
                chunk.len()
            } else {
                let (take, remaining) = wit_contracts::lines::chunk(&chunk, left);
                left = remaining;
                take
            };
            bytes.extend_from_slice(&chunk[..take]);
        }
        if left != 0 && bytes.len() as u64 != size {
            return Err(SnapshotError::Other(
                "incomplete GitHub blob response".into(),
            ));
        }
        Ok(bytes)
    }
}

impl<C: GitHubHttpClient + 'static> MemorySnapshot<C> {
    pub(super) fn raw_text(
        &self,
        sha: &str,
        size: u64,
        label: &str,
        bytes: Vec<u8>,
        through: usize,
    ) -> SnapshotResult<String> {
        // Check the contract even for injected transports. A short body
        // may be used only if it contains all requested line terminators.
        if !fits_chunk(0, bytes.len(), size)
            || (bytes.len() as u64 != size
                && (through == usize::MAX || wit_contracts::lines::chunk(&bytes, through).1 != 0))
        {
            return Err(SnapshotError::Other(
                "incomplete or inconsistent GitHub blob".into(),
            ));
        }
        if bytes.contains(&0) {
            return Err(SnapshotError::BinaryFile(label.into()));
        }
        let text = String::from_utf8(bytes)
            .map_err(|_| SnapshotError::BinaryFile(format!("{label} (not valid UTF-8)")))?;
        if cache_whole(text.len(), size, self.limits.memory_budget_bytes) {
            self.preload_blob(sha, text.as_bytes().to_vec())?;
        }
        Ok(text)
    }
}
