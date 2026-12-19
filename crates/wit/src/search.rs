use anyhow::{Context, ensure};
use octocrab::{Octocrab, models::Repository};
use wit_snapshot::{GitHubHttpClient, ReqwestGitHubClient};

use crate::{ensure_rustls_provider, operation_context::OperationContext};

const DEFAULT_SORT: &str = "stars";
const DEFAULT_ORDER: &str = "desc";

/// GitHub repository search returns at most 1000 items; cap what we keep after paging.
pub use wit_contracts::search::MAX_REPOS as MAX_GITHUB_REPOS;
pub const DEFAULT_GITHUB_REPO_LIMIT: usize = 10;

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct RepositorySearchResults {
    pub total_count: u64,
    pub incomplete_results: bool,
    pub repositories: Vec<RepositorySummary>,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct RepositorySummary {
    pub name: String,
    pub full_name: String,
    pub description: Option<String>,
    pub language: Option<String>,
    pub stars: u32,
    pub html_url: Option<String>,
}

#[derive(Clone)]
pub struct GitHubSearchClient {
    octocrab: Option<Octocrab>,
    http: Option<Result<ReqwestGitHubClient, String>>,
}

impl Default for GitHubSearchClient {
    fn default() -> Self {
        Self::new()
    }
}

impl GitHubSearchClient {
    /// Build a client using `GITHUB_TOKEN` when set (higher rate limits); otherwise unauthenticated.
    pub fn new() -> Self {
        ensure_rustls_provider();
        Self {
            octocrab: None,
            http: Some(ReqwestGitHubClient::from_env().map_err(|e| e.to_string())),
        }
    }

    pub fn with_octocrab(octocrab: Octocrab) -> Self {
        Self {
            octocrab: Some(octocrab),
            http: None,
        }
    }

    pub fn with_http(http: ReqwestGitHubClient) -> Self {
        Self {
            octocrab: None,
            http: Some(Ok(http)),
        }
    }

    async fn search_http(
        &self,
        client: &ReqwestGitHubClient,
        context: &OperationContext,
        query: &str,
        plan: wit_contracts::search::Plan,
    ) -> anyhow::Result<RepositorySearchResults> {
        let mut result = RepositorySearchResults {
            total_count: 0,
            incomplete_results: false,
            repositories: Vec::new(),
        };
        let per_page = plan.per_page;
        for number in 1..=plan.pages {
            // Construct each page beneath the configured API prefix; never follow untrusted Link URLs.
            let mut url = reqwest::Url::parse("https://placeholder.invalid/search/repositories")?;
            url.query_pairs_mut()
                .append_pair("q", query)
                .append_pair("sort", DEFAULT_SORT)
                .append_pair("order", DEFAULT_ORDER)
                .append_pair("per_page", &per_page.to_string())
                .append_pair("page", &number.to_string());
            let path = format!("/search/repositories?{}", url.query().unwrap_or_default());
            let (status, body) = context
                .wait(client.get_json(&path))
                .await
                .map_err(anyhow::Error::msg)??;
            ensure!(
                (200..300).contains(&status),
                "GitHub search returned HTTP {status}"
            );
            #[derive(serde::Deserialize)]
            struct Page {
                total_count: u64,
                #[serde(default)]
                incomplete_results: bool,
                items: Vec<Repository>,
            }
            let page: Page = serde_json::from_str(&body)
                .map_err(|_| anyhow::anyhow!("invalid GitHub search response"))?;
            if number == 1 {
                result.total_count = page.total_count;
            }
            let step = wit_contracts::search::page(
                plan.limit,
                result.repositories.len(),
                page.items.len(),
                result.total_count,
                number < plan.pages && page.items.len() >= usize::from(per_page),
                result.incomplete_results,
                page.incomplete_results,
            );
            result.incomplete_results = step.incomplete;
            result.repositories.extend(
                page.items
                    .into_iter()
                    .take(step.take)
                    .map(RepositorySummary::from),
            );
            if !step.more {
                break;
            }
        }
        Ok(result)
    }

    pub async fn search(
        &self,
        query: &str,
        limit: usize,
    ) -> anyhow::Result<RepositorySearchResults> {
        self.search_with_context(&OperationContext::default(), query, limit)
            .await
    }

    pub async fn search_with_context(
        &self,
        context: &OperationContext,
        query: &str,
        limit: usize,
    ) -> anyhow::Result<RepositorySearchResults> {
        let query = query.trim();
        ensure!(!query.is_empty(), "github search query cannot be empty");
        let plan = wit_contracts::search::plan(limit)
            .context("github search limit must be greater than zero")?;
        if let Some(http) = &self.http {
            let client = http
                .as_ref()
                .map_err(|message| anyhow::anyhow!(message.clone()))?;
            return self.search_http(client, context, query, plan).await;
        }
        let octocrab = self.octocrab.as_ref().expect("injected search client");

        let request = octocrab
            .search()
            .repositories(query)
            .sort(DEFAULT_SORT)
            .order(DEFAULT_ORDER)
            .per_page(plan.per_page)
            .send();
        let mut page = context
            .wait(request)
            .await
            .map_err(anyhow::Error::msg)?
            .with_context(|| format!("failed to search GitHub repositories for `{query}`"))?;

        let promised = page.total_count;
        let mut incomplete_results = false;
        let mut repositories = Vec::new();
        for number in 1..=plan.pages {
            let next_page = page.next.clone();
            let total = promised.or(page.total_count).unwrap_or_else(|| {
                if next_page.is_some() {
                    u64::MAX
                } else {
                    (repositories.len() + page.items.len()) as u64
                }
            });
            let step = wit_contracts::search::page(
                plan.limit,
                repositories.len(),
                page.items.len(),
                total,
                number < plan.pages && next_page.is_some(),
                incomplete_results,
                page.incomplete_results.unwrap_or(false),
            );
            incomplete_results = step.incomplete;
            repositories.extend(
                page.take_items()
                    .into_iter()
                    .take(step.take)
                    .map(RepositorySummary::from),
            );
            if !step.more {
                break;
            }
            let Some(next) = context
                .wait(octocrab.get_page::<Repository>(&next_page))
                .await
                .map_err(anyhow::Error::msg)?
                .context("failed to fetch additional GitHub repository search pages")?
            else {
                incomplete_results = true;
                break;
            };
            page = next;
        }
        let total_count = promised.unwrap_or(repositories.len() as u64);

        Ok(RepositorySearchResults {
            total_count,
            incomplete_results,
            repositories,
        })
    }

    pub async fn search_repositories(
        &self,
        pattern: Option<&str>,
        language: Option<&str>,
        query: Option<&str>,
        limit: usize,
    ) -> anyhow::Result<RepositorySearchResults> {
        let query = build_repository_query(pattern, language, query)?;
        self.search(&query, limit).await
    }

    pub async fn search_repositories_with_context(
        &self,
        context: &OperationContext,
        pattern: Option<&str>,
        language: Option<&str>,
        query: Option<&str>,
        limit: usize,
    ) -> anyhow::Result<RepositorySearchResults> {
        let query = build_repository_query(pattern, language, query)?;
        self.search_with_context(context, &query, limit).await
    }
}

pub async fn search(
    query: impl AsRef<str>,
    limit: usize,
) -> anyhow::Result<RepositorySearchResults> {
    GitHubSearchClient::new()
        .search(query.as_ref(), limit)
        .await
}

pub fn build_repository_query(
    pattern: Option<&str>,
    language: Option<&str>,
    query: Option<&str>,
) -> anyhow::Result<String> {
    wit_contracts::search::query(
        &normalize_search_term(pattern.unwrap_or_default()),
        &normalize_search_term(language.unwrap_or_default()),
        query.unwrap_or_default().trim(),
    )
    .context(
        "repository search requires at least one search filter (--pattern, --lang, or --query)",
    )
}

fn normalize_search_term(value: &str) -> String {
    let value = value.trim();
    if value.chars().any(char::is_whitespace) {
        format!("\"{}\"", value.replace('"', "\\\""))
    } else {
        value.to_string()
    }
}

fn normalize_language(language: Option<serde_json::Value>) -> Option<String> {
    language.and_then(|value| match value {
        serde_json::Value::Null => None,
        serde_json::Value::String(language) => Some(language),
        other => Some(other.to_string()),
    })
}

impl From<Repository> for RepositorySummary {
    fn from(repository: Repository) -> Self {
        Self {
            name: repository.name.clone(),
            full_name: repository.full_name.unwrap_or(repository.name),
            description: repository.description,
            language: normalize_language(repository.language),
            stars: repository.stargazers_count.unwrap_or_default(),
            html_url: repository.html_url.map(|url| url.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ensure_rustls_provider,
        operation_context::{OPERATION_CANCELLED, OperationCancellation},
    };
    use octocrab::Octocrab;
    use serde_json::json;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path, query_param, query_param_is_missing},
    };

    fn repo_json(
        id: u64,
        name: &str,
        full_name: &str,
        description: &str,
        language: &str,
        stars: u32,
    ) -> serde_json::Value {
        json!({
            "id": id,
            "name": name,
            "full_name": full_name,
            "html_url": format!("https://github.com/{full_name}"),
            "description": description,
            "url": format!("https://api.github.com/repos/{full_name}"),
            "language": language,
            "stargazers_count": stars,
        })
    }

    #[tokio::test]
    async fn enterprise_search_pages_keep_prefix_and_auth() {
        ensure_rustls_provider();
        let server = MockServer::start().await;
        for page in 1..=2 {
            let items: Vec<_> = (0..if page == 1 { 100 } else { 1 })
                .map(|n| repo_json(n + 1, "r", "o/r", "description", "Rust", 1))
                .collect();
            Mock::given(path("/api/v3/search/repositories"))
                .and(query_param("page", page.to_string()))
                .and(wiremock::matchers::header(
                    "Authorization",
                    "Bearer synthetic-only",
                ))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(json!({"total_count":101,"items":items})),
                )
                .expect(1)
                .mount(&server)
                .await;
        }
        let client = GitHubSearchClient::with_http(
            ReqwestGitHubClient::new(
                format!("{}/api/v3", server.uri()),
                Some("synthetic-only".into()),
            )
            .unwrap(),
        );
        assert_eq!(
            client.search("rust", 101).await.unwrap().repositories.len(),
            101
        );
    }

    #[tokio::test]
    async fn empty_page_with_a_next_link_stops_and_reports_incomplete() {
        let mock = MockServer::start().await;
        Mock::given(path("/search/repositories"))
            .respond_with(
                ResponseTemplate::new(200)
                    .append_header(
                        "Link",
                        format!("<{}/search/repositories?page=2>; rel=\"next\"", mock.uri()),
                    )
                    .set_body_json(json!({"total_count": 50, "items": []})),
            )
            .expect(1)
            .mount(&mock)
            .await;
        let result = search_client(&mock.uri())
            .search("rust", 500)
            .await
            .unwrap();
        assert!(result.incomplete_results);
        assert_eq!(result.total_count, 50);
        assert!(result.repositories.is_empty());
    }

    fn search_client(uri: &str) -> GitHubSearchClient {
        ensure_rustls_provider();
        let octocrab = Octocrab::builder().base_uri(uri).unwrap().build().unwrap();
        GitHubSearchClient::with_octocrab(octocrab)
    }

    #[test]
    fn build_repository_query_combines_name_language_and_raw_query() {
        assert_eq!(
            build_repository_query(
                Some("my repo"),
                Some("Jupyter Notebook"),
                Some("stars:>1000 archived:false")
            )
            .unwrap(),
            "\"my repo\" in:name language:\"Jupyter Notebook\" stars:>1000 archived:false"
        );
    }

    #[test]
    fn build_repository_query_allows_raw_query_without_pattern() {
        assert_eq!(
            build_repository_query(None, None, Some("stars:>1000 topic:tui")).unwrap(),
            "stars:>1000 topic:tui"
        );
    }

    #[test]
    fn build_repository_query_requires_at_least_one_filter() {
        let err = build_repository_query(None, None, None).unwrap_err();
        assert!(
            err.to_string().contains("at least one"),
            "unexpected message: {err}"
        );
    }

    #[test]
    fn build_repository_query_trims_empty_inputs() {
        assert_eq!(
            build_repository_query(Some("  "), Some(" Rust "), Some("  archived:false  ")).unwrap(),
            "language:Rust archived:false"
        );
    }

    #[test]
    fn search_limit_constants_match_cli_contract() {
        assert_eq!(DEFAULT_GITHUB_REPO_LIMIT, 10);
        assert_eq!(MAX_GITHUB_REPOS, 1000);
    }

    #[tokio::test]
    async fn search_repositories_surfaces_github_http_errors() {
        let mock_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search/repositories"))
            .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({
                "message": "Bad credentials",
                "documentation_url": "https://docs.github.com/rest"
            })))
            .mount(&mock_server)
            .await;

        let err = search_client(&mock_server.uri())
            .search_repositories(Some("x"), None, None, 30)
            .await
            .expect_err("401 should fail");

        let msg = err.to_string().to_lowercase();
        assert!(
            msg.contains("failed to search") && msg.contains("github"),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    async fn search_repositories_stops_waiting_when_cancelled() {
        let mock_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search/repositories"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(std::time::Duration::from_secs(30))
                    .set_body_json(json!({
                        "total_count": 0,
                        "incomplete_results": false,
                        "items": []
                    })),
            )
            .mount(&mock_server)
            .await;

        let cancellation = OperationCancellation::default();
        let context = OperationContext::new(None, cancellation.clone());
        let client = search_client(&mock_server.uri());
        let task = tokio::spawn(async move {
            client
                .search_repositories_with_context(&context, Some("slow"), None, None, 10)
                .await
        });
        tokio::task::yield_now().await;
        cancellation.cancel();
        let error = tokio::time::timeout(std::time::Duration::from_secs(1), task)
            .await
            .expect("HTTP cancellation should be bounded")
            .unwrap()
            .unwrap_err();
        assert_eq!(error.to_string(), OPERATION_CANCELLED);
    }

    #[tokio::test]
    async fn search_repositories_uses_limit_as_page_size_and_stops_after_first_page() {
        let mock_server = MockServer::start().await;
        let query = "ratatui in:name language:Rust";
        let next_page_url = format!(
            "{}/search/repositories?q=ratatui+in:name+language:Rust&sort=stars&order=desc&per_page=2&page=2",
            mock_server.uri()
        );

        let first_page = json!({
            "total_count": 3,
            "incomplete_results": false,
            "items": [
                repo_json(1, "ratatui", "ratatui/ratatui", "Terminal UI library", "Rust", 10_000),
                repo_json(2, "ratatui-website", "ratatui/website", "Docs site", "Rust", 2_000)
            ],
        });
        let first_response = ResponseTemplate::new(200)
            .append_header(
                "Link",
                format!("<{next_page_url}>; rel=\"next\", <{next_page_url}>; rel=\"last\""),
            )
            .set_body_json(first_page);

        Mock::given(method("GET"))
            .and(path("/search/repositories"))
            .and(query_param("q", query))
            .and(query_param("sort", "stars"))
            .and(query_param("order", "desc"))
            .and(query_param("per_page", "2"))
            .and(query_param_is_missing("page"))
            .respond_with(first_response)
            .mount(&mock_server)
            .await;

        let results = search_client(&mock_server.uri())
            .search_repositories(Some("ratatui"), Some("Rust"), None, 2)
            .await
            .expect("search should succeed");

        assert_eq!(
            results,
            RepositorySearchResults {
                total_count: 3,
                incomplete_results: false,
                repositories: vec![
                    RepositorySummary {
                        name: "ratatui".to_string(),
                        full_name: "ratatui/ratatui".to_string(),
                        description: Some("Terminal UI library".to_string()),
                        language: Some("Rust".to_string()),
                        stars: 10_000,
                        html_url: Some("https://github.com/ratatui/ratatui".to_string()),
                    },
                    RepositorySummary {
                        name: "ratatui-website".to_string(),
                        full_name: "ratatui/website".to_string(),
                        description: Some("Docs site".to_string()),
                        language: Some("Rust".to_string()),
                        stars: 2_000,
                        html_url: Some("https://github.com/ratatui/website".to_string()),
                    },
                ],
            }
        );
    }

    #[tokio::test]
    async fn search_repositories_collects_all_pages_and_maps_results() {
        let mock_server = MockServer::start().await;
        let query = "ratatui in:name language:Rust";
        let next_page_url = format!(
            "{}/search/repositories?q=ratatui+in:name+language:Rust&sort=stars&order=desc&per_page=100&page=2",
            mock_server.uri()
        );

        let first_page = json!({
            "total_count": 2,
            "incomplete_results": false,
            "items": [repo_json(1, "ratatui", "ratatui/ratatui", "Terminal UI library", "Rust", 10_000)],
        });
        let first_response = ResponseTemplate::new(200)
            .append_header(
                "Link",
                format!("<{next_page_url}>; rel=\"next\", <{next_page_url}>; rel=\"last\""),
            )
            .set_body_json(first_page);

        Mock::given(method("GET"))
            .and(path("/search/repositories"))
            .and(query_param("q", query))
            .and(query_param("sort", "stars"))
            .and(query_param("order", "desc"))
            .and(query_param("per_page", "100"))
            .and(query_param_is_missing("page"))
            .respond_with(first_response)
            .mount(&mock_server)
            .await;

        let second_page = json!({
            "total_count": 2,
            "incomplete_results": true,
            "items": [repo_json(2, "ratatui-website", "ratatui/website", "Docs site", "Rust", 2_000)],
        });
        Mock::given(method("GET"))
            .and(path("/search/repositories"))
            .and(query_param("q", query))
            .and(query_param("sort", "stars"))
            .and(query_param("order", "desc"))
            .and(query_param("per_page", "100"))
            .and(query_param("page", "2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(second_page))
            .mount(&mock_server)
            .await;

        let results = search_client(&mock_server.uri())
            .search_repositories(Some("ratatui"), Some("Rust"), None, 200)
            .await
            .expect("search should succeed");

        assert_eq!(
            results,
            RepositorySearchResults {
                total_count: 2,
                incomplete_results: true,
                repositories: vec![
                    RepositorySummary {
                        name: "ratatui".to_string(),
                        full_name: "ratatui/ratatui".to_string(),
                        description: Some("Terminal UI library".to_string()),
                        language: Some("Rust".to_string()),
                        stars: 10_000,
                        html_url: Some("https://github.com/ratatui/ratatui".to_string()),
                    },
                    RepositorySummary {
                        name: "ratatui-website".to_string(),
                        full_name: "ratatui/website".to_string(),
                        description: Some("Docs site".to_string()),
                        language: Some("Rust".to_string()),
                        stars: 2_000,
                        html_url: Some("https://github.com/ratatui/website".to_string()),
                    },
                ],
            }
        );
    }
}
