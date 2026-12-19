//! List remote branches without a clone. Compare immutable tips from one
//! listing, so a moving branch cannot change the meaning of a comparison.
use crate::gitops::ops::{BranchCreatedSource, BranchMetadata};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, de::DeserializeOwned};
use std::collections::BTreeMap;
use wit_snapshot::{GitHubHttpClient, ReqwestGitHubClient, SnapshotError, split_owner_repo};

pub async fn list_remote_branches_api(owner_repo: &str) -> Result<Vec<BranchMetadata>> {
    split_owner_repo(owner_repo)?;
    list(&ReqwestGitHubClient::from_env()?, owner_repo).await
}

#[derive(Deserialize)]
struct Repository {
    default_branch: String,
}

#[derive(Deserialize)]
struct Branch {
    name: String,
    commit: Tip,
}

#[derive(Deserialize)]
struct Tip {
    sha: String,
}

#[derive(Deserialize)]
struct Commit {
    sha: String,
    commit: Details,
}

#[derive(Deserialize)]
struct Details {
    author: Author,
}

#[derive(Deserialize)]
struct Author {
    name: String,
    email: String,
    date: String,
}

#[derive(Deserialize)]
struct Compared {
    ahead_by: usize,
    behind_by: usize,
    commits: Vec<Commit>,
}

async fn get<T: DeserializeOwned>(
    client: &impl GitHubHttpClient,
    repo: &str,
    suffix: &str,
) -> Result<T> {
    let (status, body) = client.get_json(&format!("/repos/{repo}{suffix}")).await?;
    if status != 200 {
        return Err(SnapshotError::from_status(status, &body, repo).into());
    }
    serde_json::from_str(&body).context("invalid GitHub branch metadata")
}

async fn list(client: &impl GitHubHttpClient, repo: &str) -> Result<Vec<BranchMetadata>> {
    let Repository { default_branch } = get(client, repo, "").await?;
    let mut heads = BTreeMap::new();
    for page in 1usize.. {
        let items: Vec<Branch> =
            get(client, repo, &format!("/branches?per_page=100&page={page}")).await?;
        let count = items.len();
        for item in items {
            ensure!(
                !item.name.is_empty() && wit_contracts::refs::full_sha(item.commit.sha.as_bytes()),
                "invalid branch name or commit SHA"
            );
            ensure!(
                heads.insert(item.name, item.commit.sha).is_none(),
                "branch list changed during pagination. Retry the listing"
            );
        }
        if count < 100 {
            break;
        }
    }
    let base = heads
        .get(&default_branch)
        .context("default branch missing from branch list")?
        .clone();
    let mut tips = BTreeMap::<String, Author>::new();
    let mut results = Vec::with_capacity(heads.len());
    for (name, tip_sha) in heads {
        let is_default = name == default_branch;
        let identical = wit_contracts::refs::same_commit(base.as_bytes(), tip_sha.as_bytes());
        let comparison: Option<Compared> = if identical {
            None
        } else {
            // GitHub returns the unique commits in chronological order when paged.
            Some(
                get(
                    client,
                    repo,
                    &format!("/compare/{base}...{tip_sha}?per_page=1&page=1"),
                )
                .await?,
            )
        };
        let counts = comparison.as_ref().map(|c| (c.ahead_by, c.behind_by));
        let decision = wit_contracts::refs::compare(is_default, identical, counts)
            .context("inconsistent GitHub branch comparison")?;
        let first = comparison.and_then(|c| c.commits.into_iter().next());
        let created = if decision.use_first_unique {
            let first = first.context("branch comparison omitted first unique commit")?;
            let date = first.commit.author.date.clone();
            if wit_contracts::refs::same_commit(first.sha.as_bytes(), tip_sha.as_bytes()) {
                tips.insert(tip_sha.clone(), first.commit.author);
            }
            Some(date)
        } else {
            None
        };
        // /branches contains a SHA and URL, not the commit's author and date.
        if !tips.contains_key(&tip_sha) {
            let tip: Commit = get(client, repo, &format!("/commits/{tip_sha}")).await?;
            ensure!(
                wit_contracts::refs::same_commit(tip.sha.as_bytes(), tip_sha.as_bytes()),
                "branch tip metadata came from a different commit"
            );
            tips.insert(tip_sha.clone(), tip.commit.author);
        }
        let author = &tips[&tip_sha];
        let (created_time, created_source) = match created {
            Some(time) => (time, BranchCreatedSource::FirstUniqueCommit),
            None => (author.date.clone(), BranchCreatedSource::TipCommitFallback),
        };
        results.push(BranchMetadata {
            name,
            is_default,
            tip_sha,
            tip_author: format!("{} <{}>", author.name, author.email),
            tip_time: author.date.clone(),
            ahead: decision.ahead,
            behind: decision.behind,
            merged: decision.merged,
            created_time,
            created_source,
        });
    }
    // The map was lexically ordered. Stable partition keeps all other names sorted.
    results.sort_by_key(|b| !b.is_default);
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wit_snapshot::SnapshotResult;

    struct Api(u16);
    impl GitHubHttpClient for Api {
        async fn get_json(&self, path: &str) -> SnapshotResult<(u16, String)> {
            let base = "a".repeat(40);
            let tip = "b".repeat(40);
            let commit = |sha: &str, date: &str| {
                json!({
                    "sha":sha, "commit":{"author":{"name":"Alice","email":"a@example.com","date":date}}
                })
            };
            let data = match path.strip_prefix("/repos/owner/repo").unwrap() {
                "" => json!({"default_branch":"main"}),
                "/branches?per_page=100&page=1" => json!([
                    {"name":"main","commit":{"sha":base}},
                    {"name":"feature/a","commit":{"sha":tip}},
                    {"name":"alias","commit":{"sha":base}}
                ]),
                s if s == format!("/commits/{base}") => commit(&base, "base"),
                s if s == format!("/commits/{tip}") => commit(&tip, "tip"),
                s if s == format!("/compare/{base}...{tip}?per_page=1&page=1") => match self.0 {
                    200 => {
                        json!({"ahead_by":2,"behind_by":1,"commits":[commit(&"c".repeat(40),"first")]})
                    }
                    0 => json!({"commits":[]}),
                    status => return Ok((status, "rate limit exceeded".into())),
                },
                _ => panic!("unexpected request {path}"),
            };
            Ok((200, data.to_string()))
        }
    }

    #[tokio::test]
    async fn compares_pinned_tips_and_reports_the_first_unique_commit() {
        let result = list(&Api(200), "owner/repo").await.unwrap();
        assert!(result[0].is_default && result[0].merged);
        assert_eq!(result[1].name, "alias");
        assert!(result[1].merged);
        let topic = &result[2];
        assert_eq!(topic.name, "feature/a");
        assert_eq!((topic.ahead, topic.behind, topic.merged), (2, 1, false));
        assert_eq!(topic.created_time, "first");
        assert_eq!(topic.created_source, BranchCreatedSource::FirstUniqueCommit);
        assert_eq!(topic.tip_author, "Alice <a@example.com>");
        assert_eq!(topic.tip_time, "tip");
    }

    #[tokio::test]
    async fn no_guessed_counts_on_bad_or_rate_limited_comparisons() {
        for code in [0, 429, 503] {
            assert!(list(&Api(code), "owner/repo").await.is_err());
        }
    }
}
