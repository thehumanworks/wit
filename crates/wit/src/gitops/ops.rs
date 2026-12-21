use super::cloud;
use crate::{
    ast::Functions,
    coverage::{ScanReport, SkipReason},
    excerpt,
    go_target::GoTarget,
    operation_context::{OperationContext, command_output},
};
use anyhow::Context;
use fs2::FileExt;
use gix::{Repository, bstr::ByteSlice};
use globset::{Glob, GlobSet, GlobSetBuilder};
use grep_matcher::Matcher;
use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use grep_searcher::{Searcher, SearcherBuilder, Sink, SinkMatch};
use ptree::{TreeBuilder, print_tree};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    ffi::OsStr,
    fs::File,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    sync::Mutex,
    thread,
    time::{SystemTime, UNIX_EPOCH},
};

pub const WIT_CACHE_DIR_ENV: &str = "WIT_CACHE_DIR";
pub const WIT_CACHE_SUBDIR: &str = ".wit/cache";
const CACHE_SCHEMA_VERSION: u32 = 1;
const CACHE_METADATA_FILE: &str = "metadata.json";
const CACHE_METADATA_TEMP_FILE: &str = "metadata.json.tmp";
const DEFAULT_BRANCH_METADATA_FILE: &str = "default_branch.json";
const CACHE_LOCK_FILE: &str = ".cache.lock";
const CACHE_REVALIDATION_LOCK_FILE: &str = ".revalidation.lock";
#[cfg(not(test))]
const OPERATION_REVALIDATION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
static CACHE_PROCESS_LOCKS: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);

struct CacheLock {
    path: PathBuf,
    _file_lock: File,
}

impl Drop for CacheLock {
    fn drop(&mut self) {
        let _ = self._file_lock.unlock();
        release_process_cache_lock(&self.path);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheAcquisitionMode {
    ServeStaleAndRevalidate,
    ForceInvalidate,
}

impl CacheAcquisitionMode {
    fn is_force_invalidate(self) -> bool {
        matches!(self, Self::ForceInvalidate)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum CacheBranchSelection {
    #[default]
    Default,
    Named(String),
}

impl CacheBranchSelection {
    pub fn named(branch: impl Into<String>) -> Self {
        Self::Named(branch.into())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchCreatedSource {
    FirstUniqueCommit,
    TipCommitFallback,
}

impl BranchCreatedSource {
    pub fn label(&self) -> &'static str {
        match self {
            Self::FirstUniqueCommit => "first unique commit",
            Self::TipCommitFallback => "tip commit fallback",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchMetadata {
    pub name: String,
    pub is_default: bool,
    pub tip_sha: String,
    pub tip_author: String,
    pub tip_time: String,
    pub ahead: usize,
    pub behind: usize,
    pub merged: bool,
    pub created_time: String,
    pub created_source: BranchCreatedSource,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CommitMetadata {
    sha: String,
    author: String,
    time: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CacheTarget {
    owner_repo: String,
    owner: String,
    repo: String,
    branch: String,
    encoded_branch: String,
}

impl CacheTarget {
    fn new(owner_repo: &str, branch: &str) -> anyhow::Result<Self> {
        let (owner, repo) = split_owner_repo(owner_repo)?;
        if branch.is_empty() {
            anyhow::bail!("cache branch must not be empty");
        }

        Ok(Self {
            owner_repo: owner_repo.to_string(),
            owner: owner.to_string(),
            repo: repo.to_string(),
            branch: branch.to_string(),
            encoded_branch: encode_branch_for_path(branch),
        })
    }

    fn branch_dir(&self, cache_dir: &Path) -> PathBuf {
        host_cache_root(cache_dir)
            .join(&self.owner)
            .join(&self.repo)
            .join("branches")
            .join(&self.encoded_branch)
    }

    fn repo_path(&self, cache_dir: &Path) -> PathBuf {
        self.branch_dir(cache_dir).join("repo.git")
    }

    fn metadata_path(&self, cache_dir: &Path) -> PathBuf {
        self.branch_dir(cache_dir).join(CACHE_METADATA_FILE)
    }

    fn lock_path(&self, cache_dir: &Path) -> PathBuf {
        self.branch_dir(cache_dir).join(CACHE_LOCK_FILE)
    }

    fn revalidation_lock_path(&self, cache_dir: &Path) -> PathBuf {
        self.branch_dir(cache_dir)
            .join(CACHE_REVALIDATION_LOCK_FILE)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolvedBranch {
    name: String,
    current_sha: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolvedCacheTarget {
    target: CacheTarget,
    remote_url: String,
    branch: ResolvedBranch,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct CacheMetadata {
    cache_schema_version: u32,
    owner_repo: String,
    branch: String,
    remote_url: String,
    current_sha: String,
    last_checked_at: u64,
    last_updated_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fill_source: Option<FillSource>,
}

/// Where the cached repository bytes came from (ADR 0009).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum FillSource {
    Cloud,
    Github,
}

impl CacheMetadata {
    fn new(resolved: &ResolvedCacheTarget, last_checked_at: u64, last_updated_at: u64) -> Self {
        Self {
            cache_schema_version: CACHE_SCHEMA_VERSION,
            owner_repo: resolved.target.owner_repo.clone(),
            branch: resolved.branch.name.clone(),
            remote_url: resolved.remote_url.clone(),
            current_sha: resolved.branch.current_sha.clone(),
            last_checked_at,
            last_updated_at,
            last_error: None,
            fill_source: None,
        }
    }

    fn filled_from(mut self, source: FillSource) -> Self {
        self.fill_source = Some(source);
        self
    }

    fn validate(&self) -> anyhow::Result<()> {
        if self.cache_schema_version != CACHE_SCHEMA_VERSION {
            anyhow::bail!(
                "unsupported cache metadata schema version {}",
                self.cache_schema_version
            );
        }
        if self.owner_repo.is_empty()
            || self.branch.is_empty()
            || self.remote_url.is_empty()
            || !is_full_commit_sha(&self.current_sha)
        {
            anyhow::bail!("cache metadata is missing required identity fields");
        }
        Ok(())
    }

    fn matches_identity(&self, resolved: &ResolvedCacheTarget) -> bool {
        self.validate().is_ok()
            && self.owner_repo == resolved.target.owner_repo
            && self.branch == resolved.branch.name
            && self.remote_url == resolved.remote_url
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct DefaultBranchMetadata {
    cache_schema_version: u32,
    owner_repo: String,
    remote_url: String,
    branch: String,
}

impl DefaultBranchMetadata {
    fn new(resolved: &ResolvedCacheTarget) -> Self {
        Self {
            cache_schema_version: CACHE_SCHEMA_VERSION,
            owner_repo: resolved.target.owner_repo.clone(),
            remote_url: resolved.remote_url.clone(),
            branch: resolved.branch.name.clone(),
        }
    }

    fn validate(&self) -> anyhow::Result<()> {
        if self.cache_schema_version != CACHE_SCHEMA_VERSION {
            anyhow::bail!(
                "unsupported default branch metadata schema version {}",
                self.cache_schema_version
            );
        }
        if self.owner_repo.is_empty() || self.remote_url.is_empty() || self.branch.is_empty() {
            anyhow::bail!("default branch metadata is missing required identity fields");
        }
        Ok(())
    }

    fn matches_identity(&self, owner_repo: &str, remote_url: &str) -> bool {
        self.validate().is_ok() && self.owner_repo == owner_repo && self.remote_url == remote_url
    }
}

fn encode_branch_for_path(branch: &str) -> String {
    let mut encoded = String::with_capacity(branch.len() + 2);
    encoded.push_str("b-");
    for byte in branch.bytes() {
        match byte {
            b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' => encoded.push(byte as char),
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

fn split_owner_repo(owner_repo: &str) -> anyhow::Result<(&str, &str)> {
    let (owner, repo) = owner_repo
        .split_once('/')
        .filter(|(owner, repo)| !owner.is_empty() && !repo.is_empty() && !repo.contains('/'))
        .with_context(|| format!("expected GitHub repository as owner/repo, got '{owner_repo}'"))?;
    if !is_safe_repo_component(owner) || !is_safe_repo_component(repo) {
        anyhow::bail!("invalid GitHub repository identity: '{owner_repo}'");
    }
    Ok((owner, repo))
}

fn is_safe_repo_component(component: &str) -> bool {
    component != "."
        && component != ".."
        && component.bytes().all(
            |byte| matches!(byte, b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'.' | b'_' | b'-'),
        )
}

fn repo_cache_root(cache_dir: &Path, owner_repo: &str) -> anyhow::Result<PathBuf> {
    let (owner, repo) = split_owner_repo(owner_repo)?;
    Ok(host_cache_root(cache_dir).join(owner).join(repo))
}

fn host_cache_root(cache_dir: &Path) -> PathBuf {
    let host = wit_snapshot::auth::hostname().expect("validated GitHub hostname");
    host_cache_root_for(cache_dir, &host)
}

fn host_cache_root_for(cache_dir: &Path, host: &str) -> PathBuf {
    if host == "github.com" {
        cache_dir.to_path_buf()
    } else {
        cache_dir.join("hosts").join(host)
    }
}

fn github_remote_url(owner_repo: &str) -> String {
    format!(
        "https://{}/{owner_repo}",
        wit_snapshot::auth::hostname().expect("validated GitHub hostname")
    )
}

/// GitHub answers a missing or private repository, and a token it rejects,
/// with an authentication failure.
fn looks_like_missing_repo(output: &std::process::Output) -> bool {
    let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
    (stderr.contains("repository") && stderr.contains("not found"))
        || [
            "could not read username",
            "terminal prompts disabled",
            "authentication failed",
            "invalid username or password",
        ]
        .iter()
        .any(|marker| stderr.contains(marker))
}

/// Build a Git subprocess with traces disabled. Local commands and retries
/// never receive Wit's GitHub header.
pub(crate) fn github_git_command() -> Command {
    let mut command = Command::new("git");
    command.arg("-c").arg("http.followRedirects=false");
    for key in [
        "GIT_TRACE",
        "GIT_TRACE_CURL",
        "GIT_CURL_VERBOSE",
        "GIT_TRACE_PACKET",
        "GIT_TRACE2",
        "GIT_TRACE2_EVENT",
        "GIT_TRACE2_PERF",
    ] {
        command.env_remove(key);
    }
    command
}

/// A token scoped to another repository can cause GitHub to reject a
/// public read. Retry just this operation. Remembering that failure across
/// calls would disable unrelated private reads in a long-lived MCP server.
pub(crate) fn remote_git_output(
    mut run: impl FnMut(Command) -> anyhow::Result<std::process::Output>,
) -> anyhow::Result<std::process::Output> {
    use base64::Engine;
    use wit_contracts::refs::{Lookup, lookup};
    let mut command = github_git_command();
    let mut attached = false;
    if let Ok(host) = wit_snapshot::auth::hostname()
        && let Some(token) = wit_snapshot::auth::token(&host)
    {
        let header = format!(
            "Authorization: Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("x-access-token:{token}"))
        );
        command
            .env("GIT_CONFIG_COUNT", "1")
            .env(
                "GIT_CONFIG_KEY_0",
                format!("http.https://{host}/.extraHeader"),
            )
            .env("GIT_CONFIG_VALUE_0", header);
        attached = true;
    }
    let primary = run(command)?;
    let success = primary.status.success();
    let rejected = !success && looks_like_missing_repo(&primary);
    if !matches!(lookup(attached, success, rejected, None), Lookup::Retry) {
        return Ok(primary);
    }
    let retry = run(github_git_command())?;
    if matches!(
        lookup(attached, success, rejected, Some(retry.status.success())),
        Lookup::Public
    ) {
        static NOTICE: std::sync::Once = std::sync::Once::new();
        NOTICE.call_once(|| eprintln!(
            "note: GitHub rejected the configured token for a repository. Reading it without the token"
        ));
        Ok(retry)
    } else {
        Ok(primary)
    }
}

pub fn list_remote_branches(owner_repo: &str) -> anyhow::Result<Vec<BranchMetadata>> {
    split_owner_repo(owner_repo)?;
    wit_snapshot::auth::hostname()?;
    let remote_url = github_remote_url(owner_repo);
    list_remote_branches_from_remote(owner_repo, &remote_url)
}

fn list_remote_branches_from_remote(
    owner_repo: &str,
    remote_url: &str,
) -> anyhow::Result<Vec<BranchMetadata>> {
    split_owner_repo(owner_repo)?;
    let default_branch = resolve_default_branch(remote_url)?;
    let branch_heads = resolve_branch_heads(remote_url)?;
    if !branch_heads.contains_key(&default_branch.name) {
        anyhow::bail!(
            "remote default branch '{}' was not listed under refs/heads",
            default_branch.name
        );
    }

    let graph = BranchGraphTempDir::create()?;
    fetch_branch_graph(remote_url, graph.path())?;
    let default_sha = branch_heads[&default_branch.name].clone();
    let mut branches = Vec::with_capacity(branch_heads.len());

    for (name, tip_sha) in branch_heads {
        let tip = commit_metadata(graph.path(), &tip_sha)?;
        let (behind, ahead) = branch_ahead_behind(graph.path(), &default_sha, &tip_sha)?;
        let comparison = wit_contracts::refs::compare(
            name == default_branch.name,
            tip_sha == default_sha,
            Some((ahead, behind)),
        )
        .context("inconsistent git branch comparison")?;
        let (created_time, created_source) = if comparison.use_first_unique {
            (
                first_unique_time(graph.path(), &default_sha, &tip_sha)?,
                BranchCreatedSource::FirstUniqueCommit,
            )
        } else {
            (tip.time.clone(), BranchCreatedSource::TipCommitFallback)
        };

        branches.push(BranchMetadata {
            is_default: name == default_branch.name,
            name,
            tip_sha: tip.sha,
            tip_author: tip.author,
            tip_time: tip.time,
            ahead: comparison.ahead,
            behind: comparison.behind,
            merged: comparison.merged,
            created_time,
            created_source,
        });
    }

    branches.sort_by(|left, right| {
        right
            .is_default
            .cmp(&left.is_default)
            .then_with(|| left.name.cmp(&right.name))
    });
    Ok(branches)
}

fn resolve_branch_heads(remote_url: &str) -> anyhow::Result<BTreeMap<String, String>> {
    let output = git_stdout(
        ["ls-remote", remote_url, "refs/heads/*"],
        None,
        "list remote branches",
    )?;
    parse_branch_heads_ls_remote(&output)
}

fn parse_branch_heads_ls_remote(output: &str) -> anyhow::Result<BTreeMap<String, String>> {
    let mut branches = BTreeMap::new();
    for line in output.lines() {
        if let Some((value, target)) = line.split_once('\t')
            && let Some(name) = target.strip_prefix("refs/heads/")
            && !name.is_empty()
            && value.chars().all(|ch| ch.is_ascii_hexdigit())
        {
            branches.insert(name.to_string(), value.to_string());
        }
    }

    if branches.is_empty() {
        anyhow::bail!("remote did not list any refs/heads branches");
    }
    Ok(branches)
}

struct BranchGraphTempDir {
    path: PathBuf,
}

impl BranchGraphTempDir {
    fn create() -> anyhow::Result<Self> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .context("system time is before UNIX epoch")?
            .as_nanos();
        let path = std::env::temp_dir()
            .join(WIT_CACHE_SUBDIR)
            .join("branch-graphs")
            .join(format!("{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&path)
            .with_context(|| format!("failed to create branch graph '{}'", path.display()))?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for BranchGraphTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn fetch_branch_graph(remote_url: &str, graph_path: &Path) -> anyhow::Result<()> {
    let graph_path_arg = graph_path.to_string_lossy().into_owned();
    git_stdout(
        ["init", "--bare", graph_path_arg.as_str()],
        None,
        "initialize branch metadata graph",
    )?;
    git_stdout(
        ["remote", "add", "origin", remote_url],
        Some(graph_path),
        "configure branch metadata graph remote",
    )?;
    git_stdout(
        [
            "fetch",
            "--filter=blob:none",
            "--prune",
            "--no-tags",
            "origin",
            "+refs/heads/*:refs/heads/*",
        ],
        Some(graph_path),
        "fetch branch metadata graph",
    )?;
    Ok(())
}

fn commit_metadata(graph_path: &Path, sha: &str) -> anyhow::Result<CommitMetadata> {
    let output = git_stdout(
        ["show", "-s", "--format=%H%x00%an <%ae>%x00%aI", sha],
        Some(graph_path),
        "read branch commit metadata",
    )?;
    let mut parts = output.trim_end_matches('\n').split('\0');
    let parsed_sha = parts
        .next()
        .filter(|value| !value.is_empty())
        .context("branch commit metadata omitted SHA")?;
    let author = parts
        .next()
        .filter(|value| !value.is_empty())
        .context("branch commit metadata omitted author")?;
    let time = parts
        .next()
        .filter(|value| !value.is_empty())
        .context("branch commit metadata omitted time")?;
    if parts.next().is_some() {
        anyhow::bail!("branch commit metadata had unexpected fields");
    }

    Ok(CommitMetadata {
        sha: parsed_sha.to_string(),
        author: author.to_string(),
        time: normalize_git_iso8601(time),
    })
}

/// Prefer `Z` over `+00:00` / `-00:00` so branch tip times stay stable across
/// git versions (`%aI` formatting differs).
fn normalize_git_iso8601(time: &str) -> String {
    if let Some(prefix) = time.strip_suffix("+00:00") {
        format!("{prefix}Z")
    } else if let Some(prefix) = time.strip_suffix("-00:00") {
        format!("{prefix}Z")
    } else {
        time.to_string()
    }
}

fn branch_ahead_behind(
    graph_path: &Path,
    default_sha: &str,
    branch_sha: &str,
) -> anyhow::Result<(usize, usize)> {
    let range = format!("{default_sha}...{branch_sha}");
    let output = git_stdout(
        ["rev-list", "--left-right", "--count", &range],
        Some(graph_path),
        "compute branch ahead/behind",
    )?;
    let mut counts = output.split_whitespace();
    let behind = counts
        .next()
        .context("missing behind count")?
        .parse::<usize>()
        .context("invalid behind count")?;
    let ahead = counts
        .next()
        .context("missing ahead count")?
        .parse::<usize>()
        .context("invalid ahead count")?;
    if counts.next().is_some() {
        anyhow::bail!("unexpected ahead/behind output: '{}'", output.trim());
    }
    Ok((behind, ahead))
}

fn first_unique_time(
    graph_path: &Path,
    default_sha: &str,
    branch_sha: &str,
) -> anyhow::Result<String> {
    let range = format!("{default_sha}..{branch_sha}");
    let output = git_stdout(
        ["rev-list", "--reverse", &range],
        Some(graph_path),
        "find first unique branch commit",
    )?;
    let first = output
        .lines()
        .find(|line| !line.trim().is_empty())
        .context("branch ahead of the default has no unique commit")?;
    Ok(commit_metadata(graph_path, first)?.time)
}

fn git_stdout<I, S>(args: I, workdir: Option<&Path>, action: &str) -> anyhow::Result<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let output = git_output(args, workdir, action)?;
    if !output.status.success() {
        let stderr = "git diagnostic omitted".trim().to_string();
        let stdout = "git diagnostic omitted";
        anyhow::bail!(
            "git failed to {action} (status: {}) stderr: '{}' stdout: '{}'",
            output.status,
            stderr,
            stdout
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

fn git_output<I, S>(
    args: I,
    workdir: Option<&Path>,
    action: &str,
) -> anyhow::Result<std::process::Output>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let args: Vec<_> = args.into_iter().collect();
    let run = |mut command: Command| {
        command.args(&args);
        if let Some(dir) = workdir {
            command.current_dir(dir);
        }
        command
            .output()
            .with_context(|| format!("failed to invoke git to {action}"))
    };
    if matches!(
        args.first().and_then(|arg| arg.as_ref().to_str()),
        Some("ls-remote" | "fetch" | "clone")
    ) {
        remote_git_output(run)
    } else {
        run(github_git_command())
    }
}

fn default_cache_target_for_cache(
    owner_repo: &str,
    remote_url: &str,
    cache_dir: &Path,
    mode: CacheAcquisitionMode,
) -> anyhow::Result<ResolvedCacheTarget> {
    if !mode.is_force_invalidate()
        && let Some(cached) = cached_default_cache_target(owner_repo, remote_url, cache_dir)?
    {
        return Ok(cached);
    }

    let resolved_default = default_cache_target(owner_repo, remote_url)?;
    write_default_branch_metadata(cache_dir, &resolved_default)?;
    if !mode.is_force_invalidate() {
        let metadata_path = resolved_default.target.metadata_path(cache_dir);
        if let Some(cached) =
            cached_named_cache_target(resolved_default.target.clone(), remote_url, &metadata_path)?
        {
            return Ok(cached);
        }
    }

    Ok(resolved_default)
}

fn cached_default_cache_target(
    owner_repo: &str,
    remote_url: &str,
    cache_dir: &Path,
) -> anyhow::Result<Option<ResolvedCacheTarget>> {
    let metadata_path = default_branch_metadata_path(cache_dir, owner_repo)?;
    let metadata = match read_default_branch_metadata(&metadata_path) {
        Ok(metadata) if metadata.matches_identity(owner_repo, remote_url) => metadata,
        Ok(_) | Err(_) => return Ok(None),
    };
    let target = CacheTarget::new(owner_repo, &metadata.branch)?;
    let cache_metadata_path = target.metadata_path(cache_dir);
    cached_named_cache_target(target, remote_url, &cache_metadata_path)
}

fn cache_target_for_cache(
    owner_repo: &str,
    remote_url: &str,
    cache_dir: &Path,
    branch: &CacheBranchSelection,
    mode: CacheAcquisitionMode,
) -> anyhow::Result<ResolvedCacheTarget> {
    match branch {
        CacheBranchSelection::Default => {
            default_cache_target_for_cache(owner_repo, remote_url, cache_dir, mode)
        }
        CacheBranchSelection::Named(branch) => {
            named_cache_target_for_cache(owner_repo, remote_url, cache_dir, branch, mode)
        }
    }
}

fn named_cache_target_for_cache(
    owner_repo: &str,
    remote_url: &str,
    cache_dir: &Path,
    branch: &str,
    mode: CacheAcquisitionMode,
) -> anyhow::Result<ResolvedCacheTarget> {
    let target = CacheTarget::new(owner_repo, branch)?;
    if !mode.is_force_invalidate() {
        let metadata_path = target.metadata_path(cache_dir);
        if let Some(cached) = cached_named_cache_target(target.clone(), remote_url, &metadata_path)?
        {
            return Ok(cached);
        }
    }

    let current_sha = resolve_branch_sha(remote_url, branch)?;
    Ok(ResolvedCacheTarget {
        target,
        remote_url: remote_url.to_string(),
        branch: ResolvedBranch {
            name: branch.to_string(),
            current_sha,
        },
    })
}

fn cached_named_cache_target(
    target: CacheTarget,
    remote_url: &str,
    metadata_path: &Path,
) -> anyhow::Result<Option<ResolvedCacheTarget>> {
    let metadata = match read_cache_metadata(metadata_path) {
        Ok(metadata) => metadata,
        Err(_) => return Ok(None),
    };
    if metadata.owner_repo != target.owner_repo
        || metadata.branch != target.branch
        || metadata.remote_url != remote_url
    {
        return Ok(None);
    }

    Ok(Some(ResolvedCacheTarget {
        target,
        remote_url: metadata.remote_url,
        branch: ResolvedBranch {
            name: metadata.branch,
            current_sha: metadata.current_sha,
        },
    }))
}

fn default_cache_target(owner_repo: &str, remote_url: &str) -> anyhow::Result<ResolvedCacheTarget> {
    split_owner_repo(owner_repo)?;
    let branch = resolve_default_branch(remote_url)?;
    let target = CacheTarget::new(owner_repo, &branch.name)?;
    Ok(ResolvedCacheTarget {
        target,
        remote_url: remote_url.to_string(),
        branch,
    })
}

/// Turn a failed `git ls-remote` into an error an agent can act on.
///
/// GitHub answers a missing or private repository with an authentication
/// prompt, so those stderr markers mean "not found". The stderr text itself
/// stays out of the message, because git diagnostics can echo credentials.
fn remote_lookup_error(
    remote_url: &str,
    output: &std::process::Output,
    action: &str,
) -> anyhow::Error {
    let repo = remote_url
        .trim_end_matches('/')
        .trim_end_matches(".git")
        .rsplitn(3, '/')
        .take(2)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join("/");
    if looks_like_missing_repo(output) {
        anyhow::anyhow!(
            "repository {repo} was not found on GitHub (or it is private and no credentials are set). \
             Check the owner/repo spelling, or find the repository with `wit search -p NAME`"
        )
    } else {
        anyhow::anyhow!(
            "could not reach {repo} with git ls-remote while trying to {action} (status: {}); check network access to GitHub",
            output.status
        )
    }
}

fn resolve_default_branch(remote_url: &str) -> anyhow::Result<ResolvedBranch> {
    let output = remote_git_output(|mut command| {
        command
            .arg("ls-remote")
            .arg("--symref")
            .arg(remote_url)
            .arg("HEAD")
            .output()
            .context("failed to invoke git for default branch resolution")
    })?;

    if !output.status.success() {
        return Err(remote_lookup_error(
            remote_url,
            &output,
            "resolve the default branch",
        ));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_default_branch_ls_remote(&stdout)
}

fn resolve_default_branch_with_context(
    context: &OperationContext,
    remote_url: &str,
) -> anyhow::Result<ResolvedBranch> {
    let output = remote_git_output(|mut command| {
        command
            .arg("ls-remote")
            .arg("--symref")
            .arg(remote_url)
            .arg("HEAD");
        command_output(context, &mut command, "resolve default branch")
    })?;
    if !output.status.success() {
        return Err(remote_lookup_error(
            remote_url,
            &output,
            "resolve the default branch",
        ));
    }
    parse_default_branch_ls_remote(&String::from_utf8_lossy(&output.stdout))
}

fn resolve_branch_sha(remote_url: &str, branch: &str) -> anyhow::Result<String> {
    let branch_ref = format!("refs/heads/{branch}");
    let output = remote_git_output(|mut command| {
        command
            .arg("ls-remote")
            .arg(remote_url)
            .arg(&branch_ref)
            .output()
            .with_context(|| format!("failed to invoke git for branch '{branch}' resolution"))
    })?;

    if !output.status.success() {
        let stderr = "git diagnostic omitted".trim().to_string();
        let stdout = "git diagnostic omitted";
        anyhow::bail!(
            "git ls-remote failed for branch '{}' (status: {}) stderr: '{}' stdout: '{}'",
            branch,
            output.status,
            stderr,
            stdout
        );
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_branch_sha_ls_remote(&stdout, branch)
}

fn resolve_branch_sha_with_context(
    context: &OperationContext,
    remote_url: &str,
    branch: &str,
) -> anyhow::Result<String> {
    let branch_ref = format!("refs/heads/{branch}");
    let output = remote_git_output(|mut command| {
        command.arg("ls-remote").arg(remote_url).arg(&branch_ref);
        command_output(context, &mut command, "resolve cache branch")
    })?;
    if !output.status.success() {
        anyhow::bail!(
            "git ls-remote failed for branch '{}' (status: {}) stderr: '{}' stdout: '{}'",
            branch,
            output.status,
            "git diagnostic omitted".trim(),
            "git diagnostic omitted"
        );
    }
    parse_branch_sha_ls_remote(&String::from_utf8_lossy(&output.stdout), branch)
}

fn parse_branch_sha_ls_remote(output: &str, branch: &str) -> anyhow::Result<String> {
    let branch_ref = format!("refs/heads/{branch}");
    for line in output.lines() {
        if let Some((value, target)) = line.split_once('\t')
            && target == branch_ref
            && value.chars().all(|ch| ch.is_ascii_hexdigit())
        {
            return Ok(value.to_string());
        }
    }

    anyhow::bail!("remote branch '{branch}' did not include a commit SHA")
}

fn parse_default_branch_ls_remote(output: &str) -> anyhow::Result<ResolvedBranch> {
    let mut branch = None;
    let mut sha = None;

    for line in output.lines() {
        if let Some(rest) = line.strip_prefix("ref: refs/heads/") {
            if let Some((name, target)) = rest.split_once('\t')
                && target == "HEAD"
            {
                branch = Some(name.to_string());
            }
            continue;
        }

        if let Some((value, target)) = line.split_once('\t')
            && target == "HEAD"
            && value.chars().all(|ch| ch.is_ascii_hexdigit())
        {
            sha = Some(value.to_string());
        }
    }

    let name = branch.context("remote HEAD did not resolve to refs/heads/<branch>")?;
    let current_sha = sha.context("remote HEAD did not include a commit SHA")?;
    Ok(ResolvedBranch { name, current_sha })
}

/// The metadata and the object database are one publication. A readable
/// HEAD alone is insufficient if an interrupted fill left another commit.
fn reusable_branch(
    mode: CacheAcquisitionMode,
    resolved: &ResolvedCacheTarget,
    metadata: &CacheMetadata,
    path: &Path,
) -> Option<Repository> {
    let repo = gix::open(path).ok()?;
    let head = repo.head_commit().ok()?.id.to_string();
    wit_contracts::refs::reuse(
        mode.is_force_invalidate(),
        metadata.matches_identity(resolved),
        metadata.current_sha.as_bytes(),
        head.as_bytes(),
    )
    .then_some(repo)
}

fn verify_fetched_head(repo: &Repository, expected: &str) -> anyhow::Result<()> {
    let actual = repo.head_commit()?.id.to_string();
    if !wit_contracts::refs::same_commit(expected.as_bytes(), actual.as_bytes()) {
        anyhow::bail!(
            "branch changed while fetching: expected {expected}, got {actual}. Retry the read"
        );
    }
    Ok(())
}

fn read_cache_metadata(metadata_path: &Path) -> anyhow::Result<CacheMetadata> {
    let file = File::open(metadata_path).with_context(|| {
        format!(
            "failed to open cache metadata '{}'",
            metadata_path.display()
        )
    })?;
    let metadata: CacheMetadata = serde_json::from_reader(file).with_context(|| {
        format!(
            "failed to parse cache metadata '{}'",
            metadata_path.display()
        )
    })?;
    metadata.validate()?;
    Ok(metadata)
}

fn write_cache_metadata(metadata_path: &Path, metadata: &CacheMetadata) -> anyhow::Result<()> {
    let temp_path = write_cache_metadata_temp(metadata_path, metadata)?;
    replace_cache_metadata(&temp_path, metadata_path)
}

fn default_branch_metadata_path(cache_dir: &Path, owner_repo: &str) -> anyhow::Result<PathBuf> {
    Ok(repo_cache_root(cache_dir, owner_repo)?.join(DEFAULT_BRANCH_METADATA_FILE))
}

fn read_default_branch_metadata(metadata_path: &Path) -> anyhow::Result<DefaultBranchMetadata> {
    let file = File::open(metadata_path).with_context(|| {
        format!(
            "failed to open default branch metadata '{}'",
            metadata_path.display()
        )
    })?;
    let metadata: DefaultBranchMetadata = serde_json::from_reader(file).with_context(|| {
        format!(
            "failed to parse default branch metadata '{}'",
            metadata_path.display()
        )
    })?;
    metadata.validate()?;
    Ok(metadata)
}

fn write_default_branch_metadata(
    cache_dir: &Path,
    resolved: &ResolvedCacheTarget,
) -> anyhow::Result<()> {
    let metadata = DefaultBranchMetadata::new(resolved);
    let metadata_path = default_branch_metadata_path(cache_dir, &resolved.target.owner_repo)?;
    metadata.validate()?;
    let parent = metadata_path.parent().with_context(|| {
        format!(
            "default branch metadata path '{}' has no parent",
            metadata_path.display()
        )
    })?;
    std::fs::create_dir_all(parent).with_context(|| {
        format!(
            "failed to create default branch metadata parent '{}'",
            parent.display()
        )
    })?;

    let temp_path = unique_metadata_temp_path(parent, DEFAULT_BRANCH_METADATA_FILE)?;
    let mut temp_file = File::create(&temp_path).with_context(|| {
        format!(
            "failed to create default branch metadata temp file '{}'",
            temp_path.display()
        )
    })?;
    serde_json::to_writer_pretty(&mut temp_file, &metadata).with_context(|| {
        format!(
            "failed to serialize default branch metadata '{}'",
            temp_path.display()
        )
    })?;
    temp_file.write_all(b"\n").with_context(|| {
        format!(
            "failed to finalize default branch metadata temp file '{}'",
            temp_path.display()
        )
    })?;
    temp_file.sync_all().with_context(|| {
        format!(
            "failed to sync default branch metadata temp file '{}'",
            temp_path.display()
        )
    })?;
    replace_cache_metadata(&temp_path, &metadata_path)
}

fn unique_metadata_temp_path(parent: &Path, file_name: &str) -> anyhow::Result<PathBuf> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("system clock is before UNIX_EPOCH")?
        .as_nanos();
    Ok(parent.join(format!("{file_name}.{}.{}.tmp", std::process::id(), nanos)))
}

fn write_cache_metadata_temp(
    metadata_path: &Path,
    metadata: &CacheMetadata,
) -> anyhow::Result<PathBuf> {
    metadata.validate()?;
    let parent = metadata_path.parent().with_context(|| {
        format!(
            "cache metadata path '{}' has no parent",
            metadata_path.display()
        )
    })?;
    std::fs::create_dir_all(parent).with_context(|| {
        format!(
            "failed to create cache metadata parent '{}'",
            parent.display()
        )
    })?;

    let temp_path = parent.join(CACHE_METADATA_TEMP_FILE);
    let mut temp_file = File::create(&temp_path).with_context(|| {
        format!(
            "failed to create temporary cache metadata '{}'",
            temp_path.display()
        )
    })?;
    serde_json::to_writer_pretty(&mut temp_file, metadata).with_context(|| {
        format!(
            "failed to write temporary cache metadata '{}'",
            temp_path.display()
        )
    })?;
    temp_file
        .write_all(b"\n")
        .with_context(|| format!("failed to finish cache metadata '{}'", temp_path.display()))?;
    temp_file
        .sync_all()
        .with_context(|| format!("failed to sync cache metadata '{}'", temp_path.display()))?;
    Ok(temp_path)
}

fn replace_cache_metadata(temp_path: &Path, metadata_path: &Path) -> anyhow::Result<()> {
    std::fs::rename(temp_path, metadata_path).with_context(|| {
        format!(
            "failed to replace cache metadata '{}' with '{}'",
            metadata_path.display(),
            temp_path.display()
        )
    })?;
    Ok(())
}

fn remove_legacy_repo_cache_if_present(cache_dir: &Path, owner_repo: &str) -> anyhow::Result<()> {
    let repo_root = repo_cache_root(cache_dir, owner_repo)?;
    if is_legacy_bare_cache_dir(&repo_root) {
        remove_cache_dir(&repo_root)?;
    }
    Ok(())
}

fn is_legacy_bare_cache_dir(path: &Path) -> bool {
    path.join("HEAD").is_file() && path.join("objects").is_dir() && path.join("refs").is_dir()
}

fn current_unix_timestamp() -> anyhow::Result<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("system time is before UNIX epoch")?
        .as_secs())
}

pub fn revalidate_github_repo(
    owner_repo: &str,
    branch: CacheBranchSelection,
) -> anyhow::Result<()> {
    split_owner_repo(owner_repo)?;
    wit_snapshot::auth::hostname()?;
    let remote_url = github_remote_url(owner_repo);
    let cache_dir = wit_cache_dir();
    revalidate_github_repo_from_remote(owner_repo, &remote_url, &cache_dir, branch)
}

fn revalidate_github_repo_from_remote(
    owner_repo: &str,
    remote_url: &str,
    cache_dir: &Path,
    branch: CacheBranchSelection,
) -> anyhow::Result<()> {
    remove_legacy_repo_cache_if_present(cache_dir, owner_repo)?;
    let resolved = cache_target_for_cache(
        owner_repo,
        remote_url,
        cache_dir,
        &branch,
        CacheAcquisitionMode::ServeStaleAndRevalidate,
    )?;
    let Some(_revalidation_lock) =
        try_acquire_cache_lock(&resolved.target.revalidation_lock_path(cache_dir))?
    else {
        return Ok(());
    };
    let remote_sha = resolve_branch_sha(&resolved.remote_url, &resolved.branch.name);
    let _cache_lock = acquire_cache_lock(&resolved.target.lock_path(cache_dir))?;
    apply_cache_revalidation(&resolved, cache_dir, remote_sha)
}

pub fn wit_cache_dir() -> PathBuf {
    if let Some(path) = std::env::var_os(WIT_CACHE_DIR_ENV).filter(|value| !value.is_empty()) {
        return PathBuf::from(path);
    }

    std::env::temp_dir().join(WIT_CACHE_SUBDIR)
}

#[derive(Debug, Clone, Default)]
pub struct IgnoreMatcher {
    literal_paths: Vec<String>,
    literal_components: HashSet<String>,
    glob_set: Option<GlobSet>,
}

impl IgnoreMatcher {
    pub fn new(patterns: &[String]) -> anyhow::Result<Self> {
        let mut literal_paths = Vec::new();
        let mut literal_components = HashSet::new();
        let mut glob_builder = GlobSetBuilder::new();
        let mut has_globs = false;

        for raw_pattern in patterns {
            let normalized = normalize_repo_path(raw_pattern);
            if normalized.is_empty() {
                continue;
            }

            if pattern_has_glob_chars(&normalized) {
                glob_builder.add(Glob::new(&normalized)?);
                if !normalized.contains('/') {
                    glob_builder.add(Glob::new(&format!("**/{}", normalized))?);
                }
                has_globs = true;
                continue;
            }

            if normalized.contains('/') {
                literal_paths.push(normalized);
            } else {
                literal_components.insert(normalized);
            }
        }

        let glob_set = if has_globs {
            Some(glob_builder.build()?)
        } else {
            None
        };

        Ok(Self {
            literal_paths,
            literal_components,
            glob_set,
        })
    }

    pub fn is_ignored(&self, path: &str) -> bool {
        let path = normalize_repo_path(path);
        if path.is_empty() {
            return false;
        }

        if self
            .glob_set
            .as_ref()
            .is_some_and(|set| set.is_match(&path))
        {
            return true;
        }

        if self.literal_paths.iter().any(|prefix| {
            path == *prefix
                || path
                    .strip_prefix(prefix)
                    .is_some_and(|rest| rest.starts_with('/'))
        }) {
            return true;
        }

        path.split('/')
            .any(|component| self.literal_components.contains(component))
    }
}

fn pattern_has_glob_chars(pattern: &str) -> bool {
    pattern
        .chars()
        .any(|c| matches!(c, '*' | '?' | '[' | ']' | '{' | '}'))
}

fn normalize_repo_path(value: &str) -> String {
    value
        .trim()
        .replace('\\', "/")
        .trim_start_matches("./")
        .trim_start_matches('/')
        .trim_end_matches('/')
        .to_string()
}

/// Options for grep search (mirrors ripgrep CLI options)
#[derive(Debug, Clone, Default)]
pub struct GrepOptions {
    /// Select production Go sources for this target.
    pub go_target: Option<GoTarget>,
    /// Case insensitive search (-i)
    pub ignore_case: bool,
    /// Smart case: case-insensitive if pattern is all lowercase (-S)
    pub smart_case: bool,
    /// Match whole words only (-w)
    pub word_regexp: bool,
    /// Invert match - show non-matching lines (-v)
    pub invert_match: bool,
    /// Max matches total (None = unlimited)
    pub max_count: Option<usize>,
    /// Expand hits to enclosing functions (-W)
    pub function_context: bool,
    /// Disable marked excerpts on long source lines.
    pub full_lines: bool,
    /// Lines of context before match (-B)
    pub before_context: usize,
    /// Lines of context after match (-A)
    pub after_context: usize,
    /// Glob pattern to filter files (-g)
    pub glob: Option<String>,
    /// Only show file names with matches (-l)
    pub files_with_matches: bool,
    /// Only show count of matches (-c)
    pub count: bool,
    /// Ignore patterns (files, directories, globs)
    pub ignore: Vec<String>,
    /// Repository-relative files or directories to search, like ripgrep's
    /// positional paths (empty = whole repository)
    pub paths: Vec<String>,
}

impl GrepOptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn paths(mut self, paths: Vec<String>) -> Self {
        self.paths = paths;
        self
    }

    /// Compile a path selector once per scan, before fetching blobs.
    pub fn selector(&self) -> anyhow::Result<impl Fn(&str) -> bool + '_> {
        let glob = path_glob(self.glob.as_deref())?;
        Ok(move |path: &str| {
            (self.paths.is_empty()
                || self
                    .paths
                    .iter()
                    .any(|prefix| path_under_prefix(path, prefix)))
                && glob(path)
                && self.go_target.is_none_or(|target| target.candidate(path))
        })
    }

    pub fn selects(&self, path: &str) -> bool {
        self.selector().is_ok_and(|select| select(path))
    }

    pub(crate) fn matcher(&self, pattern: &str) -> anyhow::Result<RegexMatcher> {
        Ok(RegexMatcherBuilder::new()
            .case_insensitive(self.ignore_case)
            .case_smart(self.smart_case)
            .word(self.word_regexp)
            .build(pattern)?)
    }

    pub fn ignore_case(mut self, yes: bool) -> Self {
        self.ignore_case = yes;
        self
    }

    pub fn smart_case(mut self, yes: bool) -> Self {
        self.smart_case = yes;
        self
    }

    pub fn word_regexp(mut self, yes: bool) -> Self {
        self.word_regexp = yes;
        self
    }

    pub fn invert_match(mut self, yes: bool) -> Self {
        self.invert_match = yes;
        self
    }

    pub fn max_count(mut self, count: usize) -> Self {
        self.max_count = Some(count);
        self
    }

    pub fn context(mut self, lines: usize) -> Self {
        self.before_context = lines;
        self.after_context = lines;
        self
    }

    pub fn before_context(mut self, lines: usize) -> Self {
        self.before_context = lines;
        self
    }

    pub fn after_context(mut self, lines: usize) -> Self {
        self.after_context = lines;
        self
    }

    pub fn glob(mut self, pattern: Option<String>) -> Self {
        self.glob = pattern;
        self
    }

    pub fn files_with_matches(mut self, yes: bool) -> Self {
        self.files_with_matches = yes;
        self
    }

    pub fn count(mut self, yes: bool) -> Self {
        self.count = yes;
        self
    }

    pub fn ignore(mut self, patterns: Vec<String>) -> Self {
        self.ignore = patterns;
        self
    }
}

/// A single match result from grep search
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrepMatch {
    pub path: String,
    pub line_number: u64,
    pub content: String,
    /// Whether this line is a context line (not an actual match)
    pub is_context: bool,
}

/// Result of a grep search
#[derive(Debug, Clone)]
pub enum GrepResult {
    /// Normal matches with line content
    Matches(Vec<GrepMatch>),
    /// File names only (-l mode)
    Files(Vec<String>),
    /// Count per file (-c mode)
    Counts(Vec<(String, usize)>),
}

/// Search one UTF-8/binary-checked blob buffer with the same ripgrep-style options.
pub fn search_blob_bytes(
    path: &str,
    data: &[u8],
    pattern: &str,
    opts: &GrepOptions,
    remaining: usize,
) -> anyhow::Result<Vec<GrepMatch>> {
    let matcher = opts.matcher(pattern)?;
    if data.contains(&0) {
        return Ok(Vec::new());
    }
    search_with_matcher(path, data, &matcher, opts, remaining)
}

pub(crate) fn search_with_matcher(
    path: &str,
    data: &[u8],
    matcher: &RegexMatcher,
    opts: &GrepOptions,
    remaining: usize,
) -> anyhow::Result<Vec<GrepMatch>> {
    if remaining == 0 {
        return Ok(Vec::new());
    }
    let mut hits = Vec::new();
    SearcherBuilder::new()
        .line_number(true)
        .invert_match(opts.invert_match)
        .build()
        .search_slice(
            matcher,
            data,
            MatchCollector {
                hits: &mut hits,
                limit: remaining,
            },
        )?;
    if hits.is_empty() {
        return Ok(Vec::new());
    }
    // A stopped Sink never gets trailing context callbacks. Plan context
    // against the entire source, independently of the regex match limit.
    let offsets = wit_contracts::lines::offsets(data);
    let mut windows = wit_contracts::rg::windows(
        &hits,
        offsets.len() - 1,
        remaining,
        opts.before_context,
        opts.after_context,
    )
    .context("search engine returned invalid line numbers")?;
    let mut labels = BTreeMap::new();
    if opts.function_context
        && let Ok(text) = std::str::from_utf8(data)
    {
        let functions = Functions::for_file(path, text);
        // Each hit is also in the ordinary windows, so unsupported languages
        // and top-level matches retain normal grep output.
        for &hit in &hits {
            let line = &data[offsets[hit]..offsets[hit + 1]];
            let column = matcher.find(line)?.map_or(0, |m| m.start());
            if let Some(function) = functions.enclosing(hit, column) {
                let range = function.window(hit);
                labels.entry(range.0).or_insert(function);
                windows.push(range);
            }
        }
        windows.sort_unstable();
        let mut merged: Vec<(usize, usize)> = Vec::new();
        for (lo, hi) in windows {
            if let Some(previous) = merged.last_mut()
                && lo <= previous.1
            {
                previous.1 = previous.1.max(hi);
            } else {
                merged.push((lo, hi));
            }
        }
        windows = merged;
    }
    let mut results = Vec::new();
    let mut hits = hits.into_iter().peekable();
    for (lo, hi) in windows {
        if !results.is_empty()
            && (opts.function_context || opts.before_context > 0 || opts.after_context > 0)
        {
            results.push(GrepMatch {
                path: path.to_owned(),
                line_number: 0,
                content: "--".into(),
                is_context: true,
            });
        }
        let mut labeled = HashSet::new();
        for i in lo..hi {
            if let Some(function) = labels.get(&i)
                && labeled.insert((function.start_line, function.end_line))
            {
                let cut = if function.start_line <= lo || function.end_line > hi {
                    " (truncated)"
                } else {
                    ""
                };
                results.push(GrepMatch {
                    path: path.to_owned(),
                    line_number: 0,
                    content: format!(
                        "{path}:{}-{} {}{cut}",
                        function.start_line, function.end_line, function.name
                    ),
                    is_context: true,
                });
            }
            let bytes = &data[offsets[i]..offsets[i + 1]];
            let content = bytes
                .strip_suffix(b"\r\n")
                .or_else(|| bytes.strip_suffix(b"\n"))
                .unwrap_or(bytes);
            let is_context = hits.next_if_eq(&i).is_none();
            let content = if opts.full_lines || content.len() <= excerpt::WIDTH {
                String::from_utf8_lossy(content).into_owned()
            } else {
                // Match against the same LF-stripped bytes as grep-searcher.
                // A CR just before LF is not part of the displayed content.
                let anchor =
                    if is_context || opts.invert_match || opts.count || opts.files_with_matches {
                        None
                    } else {
                        matcher
                            .find(bytes.strip_suffix(b"\n").unwrap_or(bytes))?
                            .map(|m| (m.start().min(content.len()), m.end().min(content.len())))
                    };
                excerpt::render(content, anchor.as_slice(), excerpt::WIDTH)
            };
            results.push(GrepMatch {
                path: path.to_owned(),
                line_number: i as u64 + 1,
                content,
                is_context,
            });
        }
    }
    Ok(results)
}

pub async fn cache_github_repo(
    owner_repo: &str,
    branch: CacheBranchSelection,
    mode: CacheAcquisitionMode,
) -> anyhow::Result<Repository> {
    split_owner_repo(owner_repo)?;
    wit_snapshot::auth::hostname()?;
    let remote_url = github_remote_url(owner_repo);
    let cache_dir = wit_cache_dir();
    cache_github_repo_from_remote(owner_repo, &remote_url, &cache_dir, branch, mode)
}

/// The ref and exact commit a disk read served, so a caller can cite it or pin it later.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadProvenance {
    pub repo: String,
    /// Fully qualified ref (`refs/heads/main`, `refs/tags/v1.0`), or the commit SHA itself.
    pub resolved_ref: String,
    pub commit_sha: String,
    /// `branch` for the stale-while-revalidate branch cache, `pinned` for an immutable tag or
    /// commit entry.
    pub cache: &'static str,
}

impl ReadProvenance {
    /// One stderr line in the same shape as the memory backend's provenance line.
    pub fn render(&self) -> String {
        format!(
            "snapshot: backend=disk repo={} ref={} commit={} cache={}",
            self.repo, self.resolved_ref, self.commit_sha, self.cache
        )
    }
}

/// How a CLI `--ref` value maps onto the disk cache.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RefTarget {
    Branch(CacheBranchSelection),
    /// An immutable commit. `fetch_ref` is what to ask the remote for; `display_ref` is what to
    /// report.
    Pinned {
        commit_sha: String,
        fetch_ref: String,
        display_ref: String,
    },
}

const PINNED_CACHE_DIR: &str = "commits";
const PINNED_HEAD_REF: &str = "refs/heads/wit-pinned";

fn is_full_commit_sha(value: &str) -> bool {
    wit_contracts::refs::full_sha(value.as_bytes())
}

/// Disk-cache acquisition for a branch, tag, or full commit SHA.
///
/// `None`, an empty value, or `HEAD` reads the repository default branch, exactly like
/// [`cache_github_repo`] with [`CacheBranchSelection::Default`]. A branch keeps the existing
/// branch-keyed stale-while-revalidate cache. A tag or full commit SHA is fetched once at depth 1
/// into an immutable per-commit cache entry that is never revalidated, because a commit cannot
/// change. Every call returns the commit it served.
pub async fn cache_github_ref(
    owner_repo: &str,
    requested: Option<&str>,
    mode: CacheAcquisitionMode,
) -> anyhow::Result<(Repository, ReadProvenance)> {
    let (read, provenance) = open_github_ref(owner_repo, requested, mode).await?;
    Ok((read.repository, provenance))
}

/// Keep a replaceable branch directory stable until the CLI has finished
/// reading objects. Immutable commit caches need no read lock.
pub struct CachedRead {
    repository: Repository,
    _branch_lock: Option<CacheLock>,
}

impl std::ops::Deref for CachedRead {
    type Target = Repository;
    fn deref(&self) -> &Repository {
        &self.repository
    }
}

pub async fn open_github_ref(
    owner_repo: &str,
    requested: Option<&str>,
    mode: CacheAcquisitionMode,
) -> anyhow::Result<(CachedRead, ReadProvenance)> {
    split_owner_repo(owner_repo)?;
    wit_snapshot::auth::hostname()?;
    let remote_url = github_remote_url(owner_repo);
    let cache_dir = wit_cache_dir();
    let target = resolve_ref_target(owner_repo, &remote_url, &cache_dir, requested)?;
    match target {
        RefTarget::Branch(selection) => {
            let repository =
                locked_branch_read(owner_repo, &remote_url, &cache_dir, selection, mode)?;
            let provenance = branch_read_provenance(owner_repo, &repository)?;
            Ok((repository, provenance))
        }
        RefTarget::Pinned {
            commit_sha,
            fetch_ref,
            display_ref,
        } => {
            let repository =
                pinned_commit_repo(owner_repo, &remote_url, &cache_dir, &commit_sha, &fetch_ref)?;
            Ok((
                CachedRead {
                    repository,
                    _branch_lock: None,
                },
                ReadProvenance {
                    repo: owner_repo.to_string(),
                    resolved_ref: display_ref,
                    commit_sha,
                    cache: "pinned",
                },
            ))
        }
    }
}

fn resolve_ref_target(
    owner_repo: &str,
    remote_url: &str,
    cache_dir: &Path,
    requested: Option<&str>,
) -> anyhow::Result<RefTarget> {
    let requested = requested.map(str::trim).unwrap_or_default();
    if requested.is_empty() || requested == "HEAD" {
        return Ok(RefTarget::Branch(CacheBranchSelection::Default));
    }
    if is_full_commit_sha(requested) {
        let commit_sha = requested.to_ascii_lowercase();
        return Ok(RefTarget::Pinned {
            fetch_ref: commit_sha.clone(),
            display_ref: commit_sha.clone(),
            commit_sha,
        });
    }
    if let Some(branch) = requested.strip_prefix("refs/heads/") {
        return Ok(RefTarget::Branch(CacheBranchSelection::named(branch)));
    }
    let explicit_tag = requested.strip_prefix("refs/tags/");
    let name = explicit_tag.unwrap_or(requested);

    // A warm branch cache answers without a network round trip, which keeps the
    // stale-while-revalidate fast path for `--ref BRANCH` identical to `--branch BRANCH`.
    if explicit_tag.is_none() {
        let target = CacheTarget::new(owner_repo, name)?;
        if target.repo_path(cache_dir).join("HEAD").is_file() {
            return Ok(RefTarget::Branch(CacheBranchSelection::named(name)));
        }
    }

    let branch_ref = format!("refs/heads/{name}");
    let tag_ref = format!("refs/tags/{name}");
    // The peeled entry must be requested by name: `refs/tags/NAME` alone does not list it.
    let peeled_tag_ref = format!("{tag_ref}^{{}}");
    let output = git_output(
        [
            "ls-remote",
            remote_url,
            branch_ref.as_str(),
            tag_ref.as_str(),
            peeled_tag_ref.as_str(),
        ],
        None,
        "resolve the requested ref",
    )?;
    if !output.status.success() {
        return Err(remote_lookup_error(
            remote_url,
            &output,
            &format!("resolve ref '{requested}'"),
        ));
    }
    let stdout = String::from_utf8(output.stdout).context("git ls-remote returned non-UTF-8")?;
    let (mut branch_sha, mut tag_sha, mut peeled_sha) = (None, None, None);
    for line in stdout.lines() {
        let Some((sha, reference)) = line.split_once('\t') else {
            continue;
        };
        if reference == branch_ref {
            branch_sha = Some(sha.to_string());
        } else if reference == tag_ref {
            tag_sha = Some(sha.to_string());
        } else if reference == peeled_tag_ref {
            peeled_sha = Some(sha.to_string());
        }
    }
    use wit_contracts::refs::Choice;
    // An annotated tag's peeled entry is the commit, not the tag object.
    let commit = peeled_sha.or(tag_sha);
    match wit_contracts::refs::choose(
        false,
        explicit_tag.is_some(),
        branch_sha.is_some(),
        commit.is_some(),
    ) {
        Choice::Branch => return Ok(RefTarget::Branch(CacheBranchSelection::named(name))),
        Choice::Tag => {
            return Ok(RefTarget::Pinned {
                commit_sha: commit.context("tag omitted commit")?,
                fetch_ref: tag_ref.clone(),
                display_ref: tag_ref,
            });
        }
        Choice::Missing => {}
    }
    anyhow::bail!(
        "ref '{requested}' was not found as a branch or tag of {owner_repo}; pass a branch, a tag, or a full 40-character commit SHA (run `wit branches {owner_repo}` to list branches)"
    )
}

fn branch_read_provenance(
    owner_repo: &str,
    repository: &Repository,
) -> anyhow::Result<ReadProvenance> {
    let commit_sha = repository
        .head_id()
        .context("cached repository has no HEAD commit")?
        .to_string();
    let resolved_ref = repository
        .head_name()
        .ok()
        .flatten()
        .map(|name| name.as_bstr().to_string())
        .unwrap_or_else(|| "HEAD".to_string());
    Ok(ReadProvenance {
        repo: owner_repo.to_string(),
        resolved_ref,
        commit_sha,
        cache: "branch",
    })
}

fn pinned_commit_dir(
    cache_dir: &Path,
    owner_repo: &str,
    commit_sha: &str,
) -> anyhow::Result<PathBuf> {
    Ok(repo_cache_root(cache_dir, owner_repo)?
        .join(PINNED_CACHE_DIR)
        .join(commit_sha))
}

/// Open the immutable cache entry for `commit_sha`, fetching it first when it is missing.
///
/// The fetch lands in a temporary sibling directory and is renamed into place only after HEAD is
/// verified, so a reader never sees a partial entry and two concurrent fills cannot corrupt it.
fn pinned_commit_repo(
    owner_repo: &str,
    remote_url: &str,
    cache_dir: &Path,
    commit_sha: &str,
    fetch_ref: &str,
) -> anyhow::Result<Repository> {
    let entry_dir = pinned_commit_dir(cache_dir, owner_repo, commit_sha)?;
    let repo_path = entry_dir.join("repo.git");
    if let Some(repository) = open_verified_pinned(&repo_path, commit_sha) {
        return Ok(repository);
    }

    std::fs::create_dir_all(&entry_dir)
        .with_context(|| format!("failed to create '{}'", entry_dir.display()))?;
    let staging = tempfile::Builder::new()
        .prefix(".fill-")
        .tempdir_in(&entry_dir)
        .with_context(|| format!("failed to stage a fill under '{}'", entry_dir.display()))?;
    let staged_repo = staging.path().join("repo.git");
    let staged = staged_repo.to_string_lossy().to_string();
    run_checked_git(
        &["init", "--quiet", "--bare", staged.as_str()],
        None,
        "initialize pinned cache",
    )?;
    run_checked_git(
        &[
            "fetch",
            "--quiet",
            "--no-tags",
            "--depth",
            "1",
            remote_url,
            fetch_ref,
        ],
        Some(&staged_repo),
        "fetch the requested ref",
    )
    .with_context(|| format!("could not fetch '{fetch_ref}' from {owner_repo}"))?;
    let fetched = git_stdout(
        ["rev-parse", "FETCH_HEAD^{commit}"],
        Some(&staged_repo),
        "resolve the fetched commit",
    )?
    .trim()
    .to_string();
    if !wit_contracts::refs::same_commit(fetched.as_bytes(), commit_sha.as_bytes()) {
        anyhow::bail!(
            "{owner_repo}: '{fetch_ref}' fetched commit {fetched}, expected {commit_sha}"
        );
    }
    run_checked_git(
        &["update-ref", PINNED_HEAD_REF, &fetched],
        Some(&staged_repo),
        "pin the commit",
    )?;
    run_checked_git(
        &["symbolic-ref", "HEAD", PINNED_HEAD_REF],
        Some(&staged_repo),
        "point HEAD at the commit",
    )?;

    if std::fs::rename(&staged_repo, &repo_path).is_err() {
        // Another process filled the entry first; its content is the same immutable commit.
        if let Some(repository) = open_verified_pinned(&repo_path, commit_sha) {
            return Ok(repository);
        }
        anyhow::bail!(
            "failed to publish pinned cache entry '{}'",
            repo_path.display()
        );
    }
    open_verified_pinned(&repo_path, commit_sha).with_context(|| {
        format!(
            "pinned cache entry '{}' failed verification",
            repo_path.display()
        )
    })
}

fn open_verified_pinned(repo_path: &Path, commit_sha: &str) -> Option<Repository> {
    if !repo_path.join("HEAD").is_file() {
        return None;
    }
    let repository = gix::open(repo_path).ok()?;
    let head = repository.head_commit().ok()?.id.to_string();
    wit_contracts::refs::same_commit(head.as_bytes(), commit_sha.as_bytes()).then_some(repository)
}

fn run_checked_git(args: &[&str], workdir: Option<&Path>, action: &str) -> anyhow::Result<()> {
    let output = git_output(args, workdir, action)?;
    if !output.status.success() {
        anyhow::bail!("git failed to {action} (status: {})", output.status);
    }
    Ok(())
}

/// Operation-service cache acquisition. Unlike the human CLI path, every network process and
/// lock wait observes the parent request and cache publication is staged before atomic rename.
pub async fn cache_github_repo_with_context(
    context: &OperationContext,
    owner_repo: &str,
    branch: CacheBranchSelection,
    mode: CacheAcquisitionMode,
) -> anyhow::Result<Repository> {
    context.check().map_err(anyhow::Error::msg)?;
    split_owner_repo(owner_repo)?;
    wit_snapshot::auth::hostname()?;
    let remote_url = github_remote_url(owner_repo);
    let cache_dir = wit_cache_dir();
    remove_legacy_repo_cache_if_present(&cache_dir, owner_repo)?;
    let resolved = cache_target_for_cache_with_context(
        context,
        owner_repo,
        &remote_url,
        &cache_dir,
        &branch,
        mode,
    )?;
    let _cache_lock =
        acquire_cache_lock_with_context(context, &resolved.target.lock_path(&cache_dir))?;
    cache_github_repo_target_with_context(context, &resolved, &cache_dir, mode)
}

fn cache_target_for_cache_with_context(
    context: &OperationContext,
    owner_repo: &str,
    remote_url: &str,
    cache_dir: &Path,
    branch: &CacheBranchSelection,
    mode: CacheAcquisitionMode,
) -> anyhow::Result<ResolvedCacheTarget> {
    if !mode.is_force_invalidate() {
        let cached = match branch {
            CacheBranchSelection::Default => {
                cached_default_cache_target(owner_repo, remote_url, cache_dir)?
            }
            CacheBranchSelection::Named(branch) => {
                let target = CacheTarget::new(owner_repo, branch)?;
                let metadata_path = target.metadata_path(cache_dir);
                cached_named_cache_target(target, remote_url, &metadata_path)?
            }
        };
        if let Some(cached) = cached {
            return Ok(cached);
        }
    }

    let resolved_branch = match branch {
        CacheBranchSelection::Default => resolve_default_branch_with_context(context, remote_url)?,
        CacheBranchSelection::Named(branch) => ResolvedBranch {
            name: branch.clone(),
            current_sha: resolve_branch_sha_with_context(context, remote_url, branch)?,
        },
    };
    let target = CacheTarget::new(owner_repo, &resolved_branch.name)?;
    if matches!(branch, CacheBranchSelection::Default) {
        let resolved = ResolvedCacheTarget {
            target: target.clone(),
            remote_url: remote_url.to_string(),
            branch: resolved_branch.clone(),
        };
        context.check().map_err(anyhow::Error::msg)?;
        write_default_branch_metadata(cache_dir, &resolved)?;
    }
    Ok(ResolvedCacheTarget {
        target,
        remote_url: remote_url.to_string(),
        branch: resolved_branch,
    })
}

fn cache_github_repo_target_with_context(
    context: &OperationContext,
    resolved: &ResolvedCacheTarget,
    cache_dir: &Path,
    mode: CacheAcquisitionMode,
) -> anyhow::Result<Repository> {
    context.check().map_err(anyhow::Error::msg)?;
    let cache_path = resolved.target.repo_path(cache_dir);
    let metadata_path = resolved.target.metadata_path(cache_dir);
    let repaired;
    let resolved = if !mode.is_force_invalidate()
        && let Ok(metadata) = read_cache_metadata(&metadata_path)
    {
        if let Some(repo) = reusable_branch(mode, resolved, &metadata, &cache_path) {
            spawn_operation_cache_revalidation(context, resolved, cache_dir);
            return Ok(repo);
        }
        // The target may have been read from the same invalid metadata.
        repaired = ResolvedCacheTarget {
            branch: ResolvedBranch {
                name: resolved.branch.name.clone(),
                current_sha: resolve_branch_sha_with_context(
                    context,
                    &resolved.remote_url,
                    &resolved.branch.name,
                )?,
            },
            ..resolved.clone()
        };
        &repaired
    } else {
        resolved
    };

    // Invalidate the publication marker before replacing repository bytes. Readers also take the
    // mutation lock, so they can observe either the old complete cache or the new repo+metadata,
    // never a repository paired with stale provenance after cancellation.
    remove_cache_metadata(&metadata_path)?;
    let (repository, source) = refresh_repo_with_context(
        context,
        &resolved.remote_url,
        &resolved.branch.name,
        &resolved.branch.current_sha,
        &cache_path,
    )?;
    context.check().map_err(anyhow::Error::msg)?;
    let now = current_unix_timestamp()?;
    let metadata = CacheMetadata::new(resolved, now, now).filled_from(source);
    write_cache_metadata(&metadata_path, &metadata)?;
    context.check().map_err(anyhow::Error::msg)?;
    Ok(repository)
}

#[cfg(not(test))]
fn spawn_operation_cache_revalidation(
    context: &OperationContext,
    resolved: &ResolvedCacheTarget,
    cache_dir: &Path,
) {
    let context = context.bounded(OPERATION_REVALIDATION_TIMEOUT);
    let resolved = resolved.clone();
    let cache_dir = cache_dir.to_path_buf();
    thread::spawn(move || {
        let _ = revalidate_cache_target_with_context(&context, &resolved, &cache_dir);
    });
}

#[cfg(test)]
fn spawn_operation_cache_revalidation(
    _context: &OperationContext,
    _resolved: &ResolvedCacheTarget,
    _cache_dir: &Path,
) {
}

#[cfg(not(test))]
fn revalidate_cache_target_with_context(
    context: &OperationContext,
    resolved: &ResolvedCacheTarget,
    cache_dir: &Path,
) -> anyhow::Result<()> {
    context.check().map_err(anyhow::Error::msg)?;
    let Some(_revalidation_lock) =
        try_acquire_cache_lock(&resolved.target.revalidation_lock_path(cache_dir))?
    else {
        return Ok(());
    };
    let remote_sha =
        resolve_branch_sha_with_context(context, &resolved.remote_url, &resolved.branch.name)?;
    let _cache_lock =
        acquire_cache_lock_with_context(context, &resolved.target.lock_path(cache_dir))?;
    let metadata_path = resolved.target.metadata_path(cache_dir);
    let metadata = read_cache_metadata(&metadata_path)?;
    if metadata.current_sha != resolved.branch.current_sha {
        return Ok(());
    }
    let now = current_unix_timestamp()?;
    if remote_sha == metadata.current_sha {
        let mut checked = metadata;
        checked.last_checked_at = now;
        checked.last_error = None;
        context.check().map_err(anyhow::Error::msg)?;
        return write_cache_metadata(&metadata_path, &checked);
    }
    let refreshed = ResolvedCacheTarget {
        target: resolved.target.clone(),
        remote_url: resolved.remote_url.clone(),
        branch: ResolvedBranch {
            name: metadata.branch,
            current_sha: remote_sha,
        },
    };
    let (_, source) = refresh_repo_with_context(
        context,
        &refreshed.remote_url,
        &refreshed.branch.name,
        &refreshed.branch.current_sha,
        &refreshed.target.repo_path(cache_dir),
    )?;
    context.check().map_err(anyhow::Error::msg)?;
    write_cache_metadata(
        &metadata_path,
        &CacheMetadata::new(&refreshed, now, now).filled_from(source),
    )
}

fn refresh_repo_with_context(
    context: &OperationContext,
    repo_url: &str,
    branch: &str,
    expected_sha: &str,
    cache_path: &Path,
) -> anyhow::Result<(Repository, FillSource)> {
    let parent = cache_path
        .parent()
        .with_context(|| format!("cache path '{}' has no parent", cache_path.display()))?;
    std::fs::create_dir_all(parent)?;
    let staging_path = parent.join(format!("repo.git.{}.tmp", std::process::id()));
    remove_cache_dir(&staging_path)?;
    let result = (|| {
        context.check().map_err(anyhow::Error::msg)?;
        let source = if cloud::fill_from_cloud(
            repo_url,
            branch,
            expected_sha,
            &staging_path,
            context.deadline(),
        ) {
            FillSource::Cloud
        } else {
            clone_with_git_cli_in_context(context, repo_url, branch, &staging_path)?;
            FillSource::Github
        };
        context.check().map_err(anyhow::Error::msg)?;
        verify_fetched_head(&gix::open(&staging_path)?, expected_sha)?;
        remove_cache_dir(cache_path)?;
        std::fs::rename(&staging_path, cache_path).with_context(|| {
            format!(
                "failed to promote refreshed cache '{}' to '{}'",
                staging_path.display(),
                cache_path.display()
            )
        })?;
        let repo = gix::open(cache_path).with_context(|| {
            format!("failed to open refreshed cache '{}'", cache_path.display())
        })?;
        Ok((repo, source))
    })();
    if result.is_err() {
        let _ = remove_cache_dir(&staging_path);
    }
    result
}

fn clone_with_git_cli_in_context(
    context: &OperationContext,
    repo_url: &str,
    branch: &str,
    staging_path: &Path,
) -> anyhow::Result<()> {
    let output = remote_git_output(|mut command| {
        command
            .arg("clone")
            .arg("--bare")
            .arg("--depth")
            .arg("1")
            .arg("--branch")
            .arg(branch)
            .arg("--single-branch")
            .arg(repo_url)
            .arg(staging_path);
        command_output(context, &mut command, "clone repository cache")
    })?;
    if !output.status.success() {
        anyhow::bail!(
            "git clone failed (status: {}) stderr: '{}' stdout: '{}'",
            output.status,
            "git diagnostic omitted".trim(),
            "git diagnostic omitted"
        );
    }
    Ok(())
}

fn cache_github_repo_from_remote(
    owner_repo: &str,
    remote_url: &str,
    cache_dir: &Path,
    branch: CacheBranchSelection,
    mode: CacheAcquisitionMode,
) -> anyhow::Result<Repository> {
    Ok(locked_branch_read(owner_repo, remote_url, cache_dir, branch, mode)?.repository)
}

fn locked_branch_read(
    owner_repo: &str,
    remote_url: &str,
    cache_dir: &Path,
    branch: CacheBranchSelection,
    mode: CacheAcquisitionMode,
) -> anyhow::Result<CachedRead> {
    remove_legacy_repo_cache_if_present(cache_dir, owner_repo)?;
    let resolved = cache_target_for_cache(owner_repo, remote_url, cache_dir, &branch, mode)?;
    let lock = acquire_cache_lock(&resolved.target.lock_path(cache_dir))?;
    let repository = cache_github_repo_target(&resolved, cache_dir, mode)?;
    Ok(CachedRead {
        repository,
        _branch_lock: Some(lock),
    })
}

fn cache_github_repo_target(
    resolved: &ResolvedCacheTarget,
    cache_dir: &Path,
    mode: CacheAcquisitionMode,
) -> anyhow::Result<Repository> {
    let target = &resolved.target;
    let cache_path = target.repo_path(cache_dir);
    let metadata_path = target.metadata_path(cache_dir);

    let repaired;
    let resolved = if !mode.is_force_invalidate()
        && let Ok(metadata) = read_cache_metadata(&metadata_path)
    {
        if let Some(repo) = reusable_branch(mode, resolved, &metadata, &cache_path) {
            let _ = spawn_cache_revalidation(resolved, cache_dir);
            return Ok(repo);
        }
        repaired = ResolvedCacheTarget {
            branch: ResolvedBranch {
                name: resolved.branch.name.clone(),
                current_sha: resolve_branch_sha(&resolved.remote_url, &resolved.branch.name)?,
            },
            ..resolved.clone()
        };
        &repaired
    } else {
        resolved
    };

    remove_cache_metadata(&metadata_path)?;
    let (repo, source) = recache_repo(
        &resolved.remote_url,
        &resolved.branch.name,
        &resolved.branch.current_sha,
        &cache_path,
    )?;
    let now = current_unix_timestamp()?;
    let metadata = CacheMetadata::new(resolved, now, now).filled_from(source);
    write_cache_metadata(&metadata_path, &metadata)?;
    Ok(repo)
}

#[cfg(not(test))]
fn spawn_cache_revalidation(
    resolved: &ResolvedCacheTarget,
    cache_dir: &Path,
) -> anyhow::Result<()> {
    let exe = std::env::current_exe().context("failed to determine current executable")?;
    Command::new(exe)
        .args(cache_revalidation_args(resolved))
        .env(WIT_CACHE_DIR_ENV, cache_dir)
        .env("GH_HOST", wit_snapshot::auth::hostname()?)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .context("failed to spawn cache revalidation worker")?;
    Ok(())
}

#[cfg(test)]
fn spawn_cache_revalidation(
    _resolved: &ResolvedCacheTarget,
    _cache_dir: &Path,
) -> anyhow::Result<()> {
    Ok(())
}

fn cache_revalidation_args(resolved: &ResolvedCacheTarget) -> Vec<String> {
    vec![
        "__cache-revalidate".to_string(),
        "--repo".to_string(),
        resolved.target.owner_repo.clone(),
        "--branch".to_string(),
        resolved.branch.name.clone(),
    ]
}

#[cfg(test)]
fn revalidate_cache_target(resolved: &ResolvedCacheTarget, cache_dir: &Path) -> anyhow::Result<()> {
    let remote_sha = resolve_branch_sha(&resolved.remote_url, &resolved.branch.name);
    apply_cache_revalidation(resolved, cache_dir, remote_sha)
}

fn apply_cache_revalidation(
    resolved: &ResolvedCacheTarget,
    cache_dir: &Path,
    remote_sha: anyhow::Result<String>,
) -> anyhow::Result<()> {
    let metadata_path = resolved.target.metadata_path(cache_dir);
    let mut metadata = read_cache_metadata(&metadata_path)?;
    if metadata.current_sha != resolved.branch.current_sha {
        return Ok(());
    }
    let now = current_unix_timestamp()?;

    match remote_sha {
        Ok(remote_sha) if remote_sha == metadata.current_sha => {
            metadata.last_checked_at = now;
            metadata.last_error = None;
            write_cache_metadata(&metadata_path, &metadata)?;
            Ok(())
        }
        Ok(remote_sha) => {
            let refreshed = ResolvedCacheTarget {
                target: resolved.target.clone(),
                remote_url: resolved.remote_url.clone(),
                branch: ResolvedBranch {
                    name: metadata.branch.clone(),
                    current_sha: remote_sha,
                },
            };
            match refresh_repo_preserving_existing(
                &refreshed.remote_url,
                &refreshed.branch.name,
                &refreshed.branch.current_sha,
                &refreshed.target.repo_path(cache_dir),
            ) {
                Ok((_, source)) => {
                    let updated = CacheMetadata::new(&refreshed, now, now).filled_from(source);
                    write_cache_metadata(&metadata_path, &updated)?;
                    Ok(())
                }
                Err(err) => {
                    metadata.last_checked_at = now;
                    metadata.last_error = Some(err.to_string());
                    write_cache_metadata(&metadata_path, &metadata)?;
                    Err(err)
                }
            }
        }
        Err(err) => {
            metadata.last_checked_at = now;
            metadata.last_error = Some(err.to_string());
            write_cache_metadata(&metadata_path, &metadata)?;
            Err(err)
        }
    }
}

fn remove_cache_metadata(metadata_path: &Path) -> anyhow::Result<()> {
    match std::fs::remove_file(metadata_path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err).with_context(|| {
            format!(
                "failed to remove stale cache metadata '{}'",
                metadata_path.display()
            )
        }),
    }
}

fn acquire_cache_lock(lock_path: &Path) -> anyhow::Result<CacheLock> {
    if let Some(parent) = lock_path.parent() {
        std::fs::create_dir_all(parent).with_context(|| {
            format!("failed to create cache lock parent '{}'", parent.display())
        })?;
    }

    acquire_process_cache_lock(lock_path);

    let lock_result = (|| -> anyhow::Result<File> {
        let lock_file = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(lock_path)
            .with_context(|| format!("failed to open cache lock '{}'", lock_path.display()))?;
        lock_file
            .lock_exclusive()
            .with_context(|| format!("failed to lock cache '{}'", lock_path.display()))?;
        Ok(lock_file)
    })();

    let lock_file = match lock_result {
        Ok(lock_file) => lock_file,
        Err(err) => {
            release_process_cache_lock(lock_path);
            return Err(err);
        }
    };

    Ok(CacheLock {
        path: lock_path.to_path_buf(),
        _file_lock: lock_file,
    })
}

fn acquire_cache_lock_with_context(
    context: &OperationContext,
    lock_path: &Path,
) -> anyhow::Result<CacheLock> {
    if let Some(parent) = lock_path.parent() {
        std::fs::create_dir_all(parent).with_context(|| {
            format!("failed to create cache lock parent '{}'", parent.display())
        })?;
    }
    loop {
        context.check().map_err(anyhow::Error::msg)?;
        if !try_acquire_process_cache_lock(lock_path) {
            thread::sleep(std::time::Duration::from_millis(10));
            continue;
        }
        let lock_file = match std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(lock_path)
        {
            Ok(file) => file,
            Err(error) => {
                release_process_cache_lock(lock_path);
                return Err(error).with_context(|| {
                    format!("failed to open cache lock '{}'", lock_path.display())
                });
            }
        };
        match lock_file.try_lock_exclusive() {
            Ok(()) => {
                return Ok(CacheLock {
                    path: lock_path.to_path_buf(),
                    _file_lock: lock_file,
                });
            }
            Err(error) if is_lock_contended(&error) => {
                release_process_cache_lock(lock_path);
                thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(error) => {
                release_process_cache_lock(lock_path);
                return Err(error)
                    .with_context(|| format!("failed to lock cache '{}'", lock_path.display()));
            }
        }
    }
}

fn try_acquire_cache_lock(lock_path: &Path) -> anyhow::Result<Option<CacheLock>> {
    if let Some(parent) = lock_path.parent() {
        std::fs::create_dir_all(parent).with_context(|| {
            format!("failed to create cache lock parent '{}'", parent.display())
        })?;
    }

    if !try_acquire_process_cache_lock(lock_path) {
        return Ok(None);
    }

    let lock_file = match std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(lock_path)
    {
        Ok(lock_file) => lock_file,
        Err(err) => {
            release_process_cache_lock(lock_path);
            return Err(err)
                .with_context(|| format!("failed to open cache lock '{}'", lock_path.display()));
        }
    };

    match lock_file.try_lock_exclusive() {
        Ok(()) => Ok(Some(CacheLock {
            path: lock_path.to_path_buf(),
            _file_lock: lock_file,
        })),
        Err(err) if is_lock_contended(&err) => {
            release_process_cache_lock(lock_path);
            Ok(None)
        }
        Err(err) => {
            release_process_cache_lock(lock_path);
            Err(err).with_context(|| format!("failed to lock cache '{}'", lock_path.display()))
        }
    }
}

fn is_lock_contended(err: &std::io::Error) -> bool {
    let expected = fs2::lock_contended_error();
    match expected.raw_os_error() {
        Some(code) => err.raw_os_error() == Some(code),
        None => err.kind() == expected.kind(),
    }
}

fn acquire_process_cache_lock(lock_path: &Path) {
    loop {
        if try_acquire_process_cache_lock(lock_path) {
            return;
        }
        thread::sleep(std::time::Duration::from_millis(10));
    }
}

fn try_acquire_process_cache_lock(lock_path: &Path) -> bool {
    let mut locks = CACHE_PROCESS_LOCKS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    locks
        .get_or_insert_with(HashSet::new)
        .insert(lock_path.to_path_buf())
}

fn release_process_cache_lock(lock_path: &Path) {
    let mut locks = CACHE_PROCESS_LOCKS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(paths) = locks.as_mut() {
        paths.remove(lock_path);
    }
}

fn recache_repo(
    repo_url: &str,
    branch: &str,
    expected_sha: &str,
    cache_path: &Path,
) -> anyhow::Result<(Repository, FillSource)> {
    remove_cache_dir(cache_path)?;

    if let Some(parent) = cache_path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create cache parent '{}'", parent.display()))?;
    }

    if cloud::fill_from_cloud(repo_url, branch, expected_sha, cache_path, None) {
        let repo = gix::open(cache_path).with_context(|| {
            format!(
                "failed to open cloud-filled cache '{}'",
                cache_path.display()
            )
        })?;
        verify_fetched_head(&repo, expected_sha)?;
        return Ok((repo, FillSource::Cloud));
    }

    let repo = clone_from_github(repo_url, branch, cache_path)?;
    verify_fetched_head(&repo, expected_sha)?;
    Ok((repo, FillSource::Github))
}

fn clone_from_github(
    repo_url: &str,
    branch: &str,
    cache_path: &Path,
) -> anyhow::Result<Repository> {
    if wit_snapshot::auth::hostname()
        .ok()
        .and_then(|h| wit_snapshot::auth::token(&h))
        .is_some()
    {
        return clone_with_git_cli(repo_url, branch, cache_path);
    }
    match clone_with_gix(repo_url, branch, cache_path) {
        Ok(repo) => Ok(repo),
        Err(err) => {
            remove_cache_dir(cache_path)?;
            if should_fallback_to_git_cli(&err) {
                if let Some(parent) = cache_path.parent() {
                    std::fs::create_dir_all(parent).with_context(|| {
                        format!("failed to create cache parent '{}'", parent.display())
                    })?;
                }
                clone_with_git_cli(repo_url, branch, cache_path).with_context(|| {
                    format!("gix clone failed ({err:#}) and git fallback failed for '{repo_url}'")
                })
            } else {
                Err(err).with_context(|| format!("failed to cache repository from '{repo_url}'"))
            }
        }
    }
}

fn refresh_repo_preserving_existing(
    repo_url: &str,
    branch: &str,
    expected_sha: &str,
    cache_path: &Path,
) -> anyhow::Result<(Repository, FillSource)> {
    let parent = cache_path
        .parent()
        .with_context(|| format!("cache path '{}' has no parent", cache_path.display()))?;
    let staging_path = parent.join("repo.git.tmp");
    remove_cache_dir(&staging_path)?;

    match recache_repo(repo_url, branch, expected_sha, &staging_path) {
        Ok((_, source)) => {
            remove_cache_dir(cache_path)?;
            std::fs::rename(&staging_path, cache_path).with_context(|| {
                format!(
                    "failed to promote refreshed cache '{}' to '{}'",
                    staging_path.display(),
                    cache_path.display()
                )
            })?;
            let repo = gix::open(cache_path).with_context(|| {
                format!("failed to open refreshed cache '{}'", cache_path.display())
            })?;
            Ok((repo, source))
        }
        Err(err) => {
            remove_cache_dir(&staging_path)?;
            Err(err)
        }
    }
}

fn remove_cache_dir(cache_path: &Path) -> anyhow::Result<()> {
    if cache_path.exists() {
        std::fs::remove_dir_all(cache_path)
            .with_context(|| format!("failed to remove cache '{}'", cache_path.display()))?;
    }
    Ok(())
}

fn clone_with_gix(repo_url: &str, branch: &str, cache_path: &Path) -> anyhow::Result<Repository> {
    std::fs::create_dir_all(cache_path)
        .with_context(|| format!("failed to create cache '{}'", cache_path.display()))?;

    // Without a remote override gix clones with `Tags::All`, which turns a depth-1 clone into one
    // shallow tip per tag (openai/codex: ~1400 tags, ~400 MB instead of ~19 MB).
    let (repo, _) = gix::prepare_clone_bare(repo_url, cache_path)?
        .with_ref_name(Some(branch))?
        .with_shallow(gix::remote::fetch::Shallow::DepthAtRemote(
            1.try_into().unwrap(),
        ))
        .configure_remote(|remote| Ok(remote.with_fetch_tags(gix::remote::fetch::Tags::None)))
        .fetch_only(gix::progress::Discard, &gix::interrupt::IS_INTERRUPTED)?;

    Ok(repo)
}

fn clone_with_git_cli(
    repo_url: &str,
    branch: &str,
    cache_path: &Path,
) -> anyhow::Result<Repository> {
    let output = remote_git_output(|mut command| {
        command
            .arg("clone")
            .arg("--bare")
            .arg("--depth")
            .arg("1")
            .arg("--branch")
            .arg(branch)
            .arg("--single-branch")
            .arg(repo_url)
            .arg(cache_path)
            .output()
            .context("failed to invoke git for cache fallback")
    })?;

    if !output.status.success() {
        let stderr = "git diagnostic omitted".trim().to_string();
        let stdout = "git diagnostic omitted";
        anyhow::bail!(
            "git clone fallback failed (status: {}) stderr: '{}' stdout: '{}'",
            output.status,
            stderr,
            stdout
        );
    }

    gix::open(cache_path)
        .with_context(|| format!("failed to open fallback cache '{}'", cache_path.display()))
}

/// Transport failures worth retrying with the git CLI. Matched on messages because the HTTP/2
/// stack (h2) wraps the underlying `io::Error` without exposing it via `source()`.
const INTERRUPTED_TRANSFER_MESSAGES: &[&str] = &[
    "timed out",
    "timeout",
    "connection reset",
    "connection aborted",
    "broken pipe",
    "unexpected end of file",
    "unexpected eof",
    "early eof",
    "close_notify",
];

fn should_fallback_to_git_cli(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        let message = cause.to_string().to_ascii_lowercase();
        INTERRUPTED_TRANSFER_MESSAGES
            .iter()
            .any(|needle| message.contains(needle))
    })
}

struct MatchCollector<'a> {
    hits: &'a mut Vec<usize>,
    limit: usize,
}

impl Sink for MatchCollector<'_> {
    type Error = std::io::Error;

    fn matched(&mut self, _: &Searcher, mat: &SinkMatch<'_>) -> Result<bool, Self::Error> {
        let line = mat
            .line_number()
            .and_then(|n| usize::try_from(n).ok())
            .and_then(|n| n.checked_sub(1))
            .ok_or_else(|| std::io::Error::other("search engine omitted line number"))?;
        self.hits.push(line);
        Ok(self.hits.len() < self.limit)
    }
}

/// Like rg, match slash-free globs against file names and path globs
/// against the whole repository-relative path. A leading ! excludes.
pub(crate) fn path_glob(pattern: Option<&str>) -> anyhow::Result<impl Fn(&str) -> bool + use<>> {
    let pattern = pattern.unwrap_or("**").trim();
    let negated = pattern.starts_with('!');
    let pattern = pattern.strip_prefix('!').unwrap_or(pattern);
    let basename = !pattern.contains('/');
    let matcher = globset::GlobBuilder::new(pattern)
        .literal_separator(true)
        .build()
        .context("invalid --glob")?
        .compile_matcher();
    Ok(move |path: &str| {
        let value = if basename {
            path.rsplit('/').next().unwrap_or(path)
        } else {
            path
        };
        matcher.is_match(value) != negated
    })
}

#[cfg(test)]
fn matches_glob(path: &str, pattern: &str) -> bool {
    path_glob(Some(pattern)).unwrap()(path)
}

/// Search a repository for a pattern with options
pub fn grep_repo(repo: &gix::Repository, pattern: &str) -> anyhow::Result<GrepResult> {
    grep_repo_with_options(repo, pattern, &GrepOptions::default())
}

/// Search a repository for a pattern with full options
pub fn grep_repo_with_options(
    repo: &gix::Repository,
    pattern: &str,
    opts: &GrepOptions,
) -> anyhow::Result<GrepResult> {
    grep_repo_with_report(repo, pattern, opts, &mut ScanReport::default())
}

pub fn grep_repo_with_report(
    repo: &gix::Repository,
    pattern: &str,
    opts: &GrepOptions,
    report: &mut ScanReport,
) -> anyhow::Result<GrepResult> {
    let matcher = opts.matcher(pattern)?;
    let ignore_matcher = IgnoreMatcher::new(&opts.ignore)?;
    let mut scoped = opts.clone();
    for path in &mut scoped.paths {
        *path = super::links::resolve_path(repo, path, &ignore_matcher, false)?;
    }
    let selects = scoped.selector()?;
    let tree = repo.head_commit()?.tree()?;

    let mut recorder = gix::traverse::tree::Recorder::default();
    tree.traverse().breadthfirst(&mut recorder)?;

    // The global match budget must select the same paths as the memory backend.
    recorder.records.sort_by(|a, b| a.filepath.cmp(&b.filepath));

    // Collect matching files for -l and -c modes
    let mut file_matches: Vec<String> = Vec::new();
    let mut file_counts: Vec<(String, usize)> = Vec::new();
    let mut all_matches: Vec<GrepMatch> = Vec::new();
    let mut total_match_count = 0usize;

    for entry in recorder.records.iter().filter(|e| e.mode.is_blob()) {
        let path = entry.filepath.to_str()?.to_string();

        if ignore_matcher.is_ignored(&path) {
            continue;
        }

        // Apply path and glob filters if specified
        if !selects(&path) {
            continue;
        }

        let remaining = opts
            .max_count
            .map_or(usize::MAX, |max| max.saturating_sub(total_match_count));

        // Early exit if we've hit max count
        if remaining == 0 {
            report.stopped = true;
            break;
        }

        let object = repo.find_object(entry.oid)?;
        let blob = object.into_blob();
        if blob.data.contains(&0) {
            report.skip(&path, SkipReason::Binary);
            continue;
        }
        if let Some(target) = opts.go_target {
            let Ok(text) = std::str::from_utf8(&blob.data) else {
                report.skip(&path, SkipReason::Binary);
                continue;
            };
            if !target.accepts(&path, text, report) {
                continue;
            }
        }
        let file_match_list = search_with_matcher(&path, &blob.data, &matcher, opts, remaining)?;
        let match_count = file_match_list.iter().filter(|m| !m.is_context).count();

        if match_count > 0 {
            if opts.files_with_matches {
                file_matches.push(path.clone());
            } else if opts.count {
                file_counts.push((path.clone(), match_count));
            } else {
                all_matches.extend(file_match_list);
            }
            total_match_count += match_count;
            if opts.max_count == Some(total_match_count) {
                report.stopped = true;
                break;
            }
        }
    }

    if opts.files_with_matches {
        Ok(GrepResult::Files(file_matches))
    } else if opts.count {
        Ok(GrepResult::Counts(file_counts))
    } else {
        Ok(GrepResult::Matches(all_matches))
    }
}

/// Filters for [`walk_text_blobs`].
#[derive(Debug, Clone, Default)]
pub struct BlobWalkOptions {
    /// Select production Go sources for this target.
    pub go_target: Option<GoTarget>,
    /// Repository-relative file or directory to restrict the walk to.
    pub path_prefix: Option<String>,
    /// ripgrep-style glob (`*.rs`, `src/**`) applied to the full path.
    pub glob: Option<String>,
    /// `--ignore` patterns.
    pub ignore: Vec<String>,
    /// Blobs larger than this are skipped (0 = no limit).
    pub max_bytes: usize,
}

/// Whether `path` is `prefix` itself or lives under it (`""` matches all).
pub fn path_under_prefix(path: &str, prefix: &str) -> bool {
    let prefix = prefix.trim_matches('/');
    wit_contracts::paths::relative(path.as_bytes(), prefix.as_bytes()).is_some()
}

/// Visit every UTF-8 text blob of `HEAD` in path order, skipping binaries,
/// oversized blobs, ignored paths, and glob/prefix mismatches. `visit`
/// returns `false` to stop early.
pub fn walk_text_blobs(
    repo: &gix::Repository,
    opts: &BlobWalkOptions,
    visit: impl FnMut(&str, &str) -> anyhow::Result<bool>,
) -> anyhow::Result<()> {
    walk_text_blobs_filtered(repo, opts, |_| true, visit)
}

/// File names and object IDs in lexical order, without reading content.
pub fn sorted_blob_paths(repo: &gix::Repository) -> anyhow::Result<Vec<(String, gix::ObjectId)>> {
    let tree = repo.head_commit()?.tree()?;
    let mut recorder = gix::traverse::tree::Recorder::default();
    tree.traverse().breadthfirst(&mut recorder)?;
    let mut entries: Vec<(String, gix::ObjectId)> = recorder
        .records
        .iter()
        .filter(|entry| entry.mode.is_blob())
        .filter_map(|entry| {
            entry
                .filepath
                .to_str()
                .ok()
                .map(|path| (path.to_string(), entry.oid))
        })
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    Ok(entries)
}

pub fn walk_text_blobs_filtered(
    repo: &gix::Repository,
    opts: &BlobWalkOptions,
    accepts: impl Fn(&str) -> bool,
    visit: impl FnMut(&str, &str) -> anyhow::Result<bool>,
) -> anyhow::Result<()> {
    walk_text_blobs_with_report(repo, opts, accepts, &mut ScanReport::default(), visit)
}

pub fn walk_text_blobs_with_report(
    repo: &gix::Repository,
    opts: &BlobWalkOptions,
    accepts: impl Fn(&str) -> bool,
    report: &mut ScanReport,
    mut visit: impl FnMut(&str, &str) -> anyhow::Result<bool>,
) -> anyhow::Result<()> {
    let ignore_matcher = IgnoreMatcher::new(&opts.ignore)?;
    let matches = path_glob(opts.glob.as_deref())?;
    let prefix = opts
        .path_prefix
        .as_deref()
        .map(|path| super::links::resolve_path(repo, path, &ignore_matcher, false))
        .transpose()?
        .unwrap_or_default();
    let entries = sorted_blob_paths(repo)?;
    for (path, oid) in entries {
        if !accepts(&path)
            || opts
                .go_target
                .is_some_and(|target| !target.candidate(&path))
            || !path_under_prefix(&path, &prefix)
            || ignore_matcher.is_ignored(&path)
            || !matches(&path)
        {
            continue;
        }
        let object = repo.find_object(oid)?;
        let blob = object.into_blob();
        if opts.max_bytes > 0 && blob.data.len() > opts.max_bytes {
            report.skip(&path, SkipReason::Oversized);
            continue;
        }
        if blob.data.find_byte(0).is_some() {
            report.skip(&path, SkipReason::Binary);
            continue;
        }
        let Ok(text) = std::str::from_utf8(&blob.data) else {
            report.skip(&path, SkipReason::Binary);
            continue;
        };
        if opts
            .go_target
            .is_some_and(|target| !target.accepts(&path, text, report))
        {
            continue;
        }
        if !visit(&path, text)? {
            break;
        }
    }
    Ok(())
}

pub fn read_file(repo: &gix::Repository, path: &str) -> anyhow::Result<String> {
    read_file_with_ignore(repo, path, &[])
}

pub fn read_file_with_ignore(
    repo: &gix::Repository,
    path: &str,
    ignore_patterns: &[String],
) -> anyhow::Result<String> {
    let ignore = IgnoreMatcher::new(ignore_patterns)?;
    Ok(super::links::read_file_at(repo, path, &ignore)?.text)
}

/// Up to five repository paths an agent probably meant when `requested` does not exist.
///
/// Agents often drop or add a leading directory (`src/x.rs` for `tokio/src/x.rs` in a
/// workspace, or `tokio/tokio/src/x.rs` copied from a clone). Ranking: a candidate that
/// ends with the request, then a request that ends with the candidate, then the same file
/// name, each preferring more shared trailing components and then shorter paths.
pub(crate) fn rank_path_suggestions(
    candidates: impl IntoIterator<Item = String>,
    requested: &str,
) -> Vec<String> {
    let requested = requested.trim_matches('/');
    if requested.is_empty() {
        return Vec::new();
    }
    let req_parts: Vec<&str> = requested.split('/').collect();
    let req_name = *req_parts.last().unwrap_or(&requested);
    let mut scored: Vec<(u8, usize, String)> = candidates
        .into_iter()
        .filter_map(|candidate| {
            let shared = candidate
                .split('/')
                .rev()
                .zip(req_parts.iter().rev())
                .take_while(|(a, b)| a == *b)
                .count();
            let kind = if candidate.ends_with(&format!("/{requested}")) {
                3
            } else if requested.ends_with(&format!("/{candidate}")) {
                2
            } else if candidate.rsplit('/').next() == Some(req_name) {
                1
            } else {
                return None;
            };
            Some((kind, shared, candidate))
        })
        .collect();
    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then(b.1.cmp(&a.1))
            .then(a.2.len().cmp(&b.2.len()))
            .then(a.2.cmp(&b.2))
    });
    scored
        .into_iter()
        .take(5)
        .map(|(_, _, path)| path)
        .collect()
}

/// Paths in the snapshot that `requested` probably meant (files, or directories when `dirs`).
pub fn suggest_repo_paths(repo: &gix::Repository, requested: &str, dirs: bool) -> Vec<String> {
    let Some(tree) = repo
        .head_commit()
        .ok()
        .and_then(|commit| commit.tree().ok())
    else {
        return Vec::new();
    };
    let mut recorder = gix::traverse::tree::Recorder::default();
    if tree.traverse().breadthfirst(&mut recorder).is_err() {
        return Vec::new();
    }
    let candidates = recorder
        .records
        .iter()
        .filter(|entry| {
            if dirs {
                entry.mode.is_tree()
            } else {
                entry.mode.is_blob()
            }
        })
        .filter_map(|entry| entry.filepath.to_str().ok().map(str::to_string));
    rank_path_suggestions(candidates, &normalize_repo_path(requested))
}

/// Fail with suggestions when a tree/ls path does not exist, instead of printing an empty listing.
pub fn ensure_repo_path_exists(repo: &gix::Repository, path: Option<&str>) -> anyhow::Result<()> {
    if let Some(path) = path {
        super::links::resolve_path(repo, path, &IgnoreMatcher::new(&[])?, true)?;
    }
    Ok(())
}

/// Fail with suggestions when any `wit rg` search path is missing, instead of
/// printing no matches (which reads as "the pattern is not in the repo").
pub fn ensure_search_paths_exist(repo: &gix::Repository, paths: &[String]) -> anyhow::Result<()> {
    let ignore = IgnoreMatcher::new(&[])?;
    for path in paths {
        super::links::resolve_path(repo, path, &ignore, false)?;
    }
    Ok(())
}

/// "File not found" (or "Directory not found") with the closest real paths, so an agent
/// can retry once instead of listing directories.
pub fn not_found_message(repo: &gix::Repository, requested: &str, dirs: bool) -> String {
    path_error(requested, dirs, suggest_repo_paths(repo, requested, dirs))
}

pub(crate) fn path_error(requested: &str, dirs: bool, suggestions: Vec<String>) -> String {
    let what = if dirs { "Directory" } else { "File" };
    if suggestions.is_empty() {
        format!(
            "{what} not found: {requested}. Paths are relative to the repository root; list them with `wit tree` or find files with `wit rg -l PATTERN`."
        )
    } else {
        let mut message = format!(
            "{what} not found: {requested}. Did you mean: {}?",
            suggestions.join(", ")
        );
        if let Some(retry) = retry_command(requested, &suggestions[0]) {
            message.push_str(&format!("\nRun: {retry}"));
        }
        message
    }
}

/// The command line that failed, with `{path}` where the missing path was
/// (see [`set_retry_template`]).
static RETRY_TEMPLATE: std::sync::OnceLock<(String, String)> = std::sync::OnceLock::new();

/// Remember the failing command so a not-found error can print it again with
/// the suggested path. Agents that get only "Did you mean: tokio/src/x.rs"
/// often pass that path without the repository; a full command to copy
/// avoids the extra round trip.
///
/// `template` is the command with `{path}` in place of `requested`.
pub fn set_retry_template(requested: &str, template: String) {
    let _ = RETRY_TEMPLATE.set((requested.trim_matches('/').to_string(), template));
}

fn retry_command(requested: &str, suggestion: &str) -> Option<String> {
    let (path, template) = RETRY_TEMPLATE.get()?;
    (path == requested.trim_matches('/')).then(|| template.replace("{path}", suggestion))
}

/// Output the first N lines of a file (like POSIX head)
///
/// - `count`: number of lines to output (default behavior: 10)
/// - `number`: if true, prefix each line with its line number
pub fn head(
    repo: &gix::Repository,
    path: &str,
    count: usize,
    number: bool,
) -> anyhow::Result<String> {
    head_with_ignore(repo, path, count, number, &[])
}

pub fn head_with_ignore(
    repo: &gix::Repository,
    path: &str,
    count: usize,
    number: bool,
    ignore_patterns: &[String],
) -> anyhow::Result<String> {
    let content = read_file_with_ignore(repo, path, ignore_patterns)?;
    Ok(crate::snapshot::head_from_text(&content, count, number))
}

/// Output the last N lines of a file (like POSIX tail)
///
/// - `count`: number of lines to output from the end
/// - `from_line`: if Some(n), output starting from line n to end (like `tail -n +N`)
/// - `number`: if true, prefix each line with its line number
pub fn tail(
    repo: &gix::Repository,
    path: &str,
    count: usize,
    from_line: Option<usize>,
    number: bool,
) -> anyhow::Result<String> {
    tail_with_ignore(repo, path, count, from_line, number, &[])
}

pub fn tail_with_ignore(
    repo: &gix::Repository,
    path: &str,
    count: usize,
    from_line: Option<usize>,
    number: bool,
    ignore_patterns: &[String],
) -> anyhow::Result<String> {
    let content = read_file_with_ignore(repo, path, ignore_patterns)?;
    Ok(crate::snapshot::tail_from_text(
        &content, count, from_line, number,
    ))
}

/// Count lines in a byte slice. Empty data is 0 lines; any content starts at 1.
fn count_lines(data: &[u8]) -> usize {
    if data.is_empty() {
        return 0;
    }
    let newlines = data.iter().filter(|&&b| b == b'\n').count();
    if data.last() == Some(&b'\n') {
        newlines
    } else {
        newlines + 1
    }
}

/// Metadata about a file in the repository
pub struct FileMetadata {
    pub name: String,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub size_bytes: Option<u64>,
    pub lines: Option<usize>,
    pub is_binary: bool,
}

/// List immediate children of a directory in the repository.
/// If `long` is true, includes byte size, line count, and token estimate for files.
pub fn list_dir(
    repo: &gix::Repository,
    path: Option<&str>,
    long: bool,
) -> anyhow::Result<Vec<FileMetadata>> {
    list_dir_with_ignore(repo, path, long, &[])
}

pub fn list_dir_with_ignore(
    repo: &gix::Repository,
    path: Option<&str>,
    long: bool,
    ignore_patterns: &[String],
) -> anyhow::Result<Vec<FileMetadata>> {
    let ignore_matcher = IgnoreMatcher::new(ignore_patterns)?;
    let tree = repo.head_commit()?.tree()?;

    let mut recorder = gix::traverse::tree::Recorder::default();
    tree.traverse().breadthfirst(&mut recorder)?;

    let prefix = super::links::resolve_path(repo, path.unwrap_or(""), &ignore_matcher, true)?;

    // Collect immediate children: deduplicate directory components
    let mut dirs: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut files: std::collections::BTreeMap<String, (gix::ObjectId, bool)> =
        std::collections::BTreeMap::new();

    for entry in recorder
        .records
        .iter()
        .filter(|e| e.mode.is_blob() || e.mode.is_link())
    {
        let full_path = entry.filepath.to_str()?.to_string();
        if ignore_matcher.is_ignored(&full_path) {
            continue;
        }

        let Some((lo, hi)) = wit_contracts::paths::child(full_path.as_bytes(), prefix.as_bytes())
        else {
            continue;
        };
        let name = full_path[lo..hi].to_string();
        if hi < full_path.len() {
            dirs.insert(name);
        } else {
            files.insert(name, (entry.oid, entry.mode.is_link()));
        }
    }

    let mut results: Vec<FileMetadata> = Vec::new();

    // Directories first (sorted)
    for name in &dirs {
        results.push(FileMetadata {
            name: name.clone(),
            is_dir: true,
            is_symlink: false,
            size_bytes: None,
            lines: None,
            is_binary: false,
        });
    }

    // Files (sorted)
    for (name, (oid, is_symlink)) in &files {
        if long && !is_symlink {
            let object = repo.find_object(*oid)?;
            let blob = object.into_blob();
            let is_binary = blob.data.find_byte(0).is_some();
            let (size_bytes, lines) = if is_binary {
                (Some(blob.data.len() as u64), None)
            } else {
                let line_count = count_lines(&blob.data);
                (Some(blob.data.len() as u64), Some(line_count))
            };
            results.push(FileMetadata {
                name: name.clone(),
                is_dir: false,
                is_symlink: *is_symlink,
                size_bytes,
                lines,
                is_binary,
            });
        } else {
            results.push(FileMetadata {
                name: name.clone(),
                is_dir: false,
                is_symlink: *is_symlink,
                size_bytes: None,
                lines: None,
                is_binary: false,
            });
        }
    }

    Ok(results)
}

pub fn build_tree(repo: &gix::Repository, subdir: Option<&str>, long: bool) -> anyhow::Result<()> {
    build_tree_with_ignore(repo, subdir, long, &[])
}

pub fn build_tree_with_ignore(
    repo: &gix::Repository,
    subdir: Option<&str>,
    long: bool,
    ignore_patterns: &[String],
) -> anyhow::Result<()> {
    print_tree(&collect_tree(repo, subdir, long, ignore_patterns)?)?;
    Ok(())
}

/// Materialize the tree before writing to a potentially blocking stdout.
pub fn collect_tree(
    repo: &gix::Repository,
    subdir: Option<&str>,
    long: bool,
    ignore_patterns: &[String],
) -> anyhow::Result<ptree::item::StringItem> {
    let ignore_matcher = IgnoreMatcher::new(ignore_patterns)?;
    let tree = repo.head_commit()?.tree()?;

    let mut recorder = gix::traverse::tree::Recorder::default();
    tree.traverse().breadthfirst(&mut recorder)?;

    let base = super::links::resolve_path(repo, subdir.unwrap_or(""), &ignore_matcher, true)?;
    let root_label = if base.is_empty() {
        "."
    } else {
        base.rsplit('/').next().unwrap_or(&base)
    }
    .to_string();
    let mut builder = TreeBuilder::new(root_label);

    // Filter to only blobs (files) within the subdir and sort for consistent ordering
    let mut paths: Vec<_> = recorder
        .records
        .iter()
        .filter(|e| e.mode.is_blob() || e.mode.is_link())
        .filter(|e| {
            e.filepath
                .to_str()
                .map(|path| !ignore_matcher.is_ignored(path))
                .unwrap_or(false)
        })
        .filter_map(|entry| {
            let path = entry.filepath.to_str().ok()?;
            let start = wit_contracts::paths::relative(path.as_bytes(), base.as_bytes())?;
            (start < path.len()).then_some((entry, &path[start..]))
        })
        .collect();
    paths.sort_by_key(|(_, path)| *path);

    let mut current_stack: Vec<&str> = Vec::new();

    for (entry, relative_path) in paths {
        let parts: Vec<_> = relative_path.split('/').collect();

        // Find common prefix length with current stack
        let common_len = current_stack
            .iter()
            .zip(parts.iter())
            .take_while(|(a, b)| a == b)
            .count();

        // Pop back to common prefix (close directories we've left)
        while current_stack.len() > common_len {
            builder.end_child();
            current_stack.pop();
        }

        // Push new directories (all parts except the last one, which is the file)
        for &part in &parts[common_len..parts.len().saturating_sub(1)] {
            builder.begin_child(part.to_string());
            current_stack.push(part);
        }

        // Add the file (last part)
        if let Some(&filename) = parts.last() {
            if entry.mode.is_link() {
                builder.add_empty_child(format!("{filename} [symlink]"));
            } else if long {
                let object = repo.find_object(entry.oid)?;
                let blob = object.into_blob();
                let is_binary = blob.data.find_byte(0).is_some();
                let label = if is_binary {
                    format!("{} [bin]", filename)
                } else {
                    let lines = count_lines(&blob.data);
                    let tokens = lines * 5;
                    format!("{} ({} ln, ~{} tok)", filename, lines, tokens)
                };
                builder.add_empty_child(label);
            } else {
                builder.add_empty_child(filename.to_string());
            }
        }
    }

    // Close all remaining open directories
    while !current_stack.is_empty() {
        builder.end_child();
        current_stack.pop();
    }

    Ok(builder.build())
}

/// A depth-limited view of a tree that would print more than `max_lines`
/// entries, or `None` when the whole tree fits.
///
/// Whole-repository trees of mid-size projects run to thousands of lines; an
/// agent reads them once, keeps them in context for every later turn, and
/// usually needed only the top levels. Directories cut off at the chosen depth
/// show how many files they hold.
pub fn tree_overview(
    repo: &gix::Repository,
    subdir: Option<&str>,
    ignore_patterns: &[String],
    max_lines: usize,
) -> anyhow::Result<Option<TreeOverview>> {
    if max_lines == 0 {
        return Ok(None);
    }
    let ignore_matcher = IgnoreMatcher::new(ignore_patterns)?;
    let tree = repo.head_commit()?.tree()?;
    let mut recorder = gix::traverse::tree::Recorder::default();
    tree.traverse().breadthfirst(&mut recorder)?;
    let paths = recorder
        .records
        .iter()
        .filter(|entry| entry.mode.is_blob() || entry.mode.is_link())
        .filter_map(|entry| entry.filepath.to_str().ok())
        .filter(|path| !ignore_matcher.is_ignored(path));
    let base = super::links::resolve_path(repo, subdir.unwrap_or(""), &ignore_matcher, true)?;
    Ok(tree_overview_from_paths(paths, Some(&base), max_lines))
}

/// Summarize already filtered paths without opening blobs on either backend.
pub fn tree_overview_from_paths<'a>(
    paths: impl IntoIterator<Item = &'a str>,
    subdir: Option<&str>,
    max_lines: usize,
) -> Option<TreeOverview> {
    if max_lines == 0 {
        return None;
    }
    let base = normalize_repo_path(subdir.unwrap_or(""));
    let prefix = (!base.is_empty()).then_some(base.as_str());
    let mut paths: Vec<Vec<String>> = paths
        .into_iter()
        .filter_map(|path| {
            let start = wit_contracts::paths::relative(path.as_bytes(), base.as_bytes())?;
            (start < path.len()).then(|| path[start..].split('/').map(str::to_string).collect())
        })
        .collect();
    paths.sort();
    // Each unique component prefix contributes one line at its level and
    // every deeper level. Adjacent sorted paths share all repeated prefixes.
    let mut counts = vec![0; paths.iter().map(Vec::len).max().unwrap_or(0)];
    let mut previous: &[String] = &[];
    for parts in &paths {
        let shared = previous
            .iter()
            .zip(parts)
            .take_while(|(a, b)| a == b)
            .count();
        for n in &mut counts[shared..parts.len()] {
            *n += 1;
        }
        previous = parts;
    }
    let mut total = 0;
    for n in &mut counts {
        total += *n;
        *n = total;
    }
    if total <= max_lines {
        return None;
    }
    let depth = wit_contracts::paths::tree_depth(&counts, max_lines);

    // Files under each directory cut off at `depth`.
    let mut collapsed: BTreeMap<Vec<String>, usize> = BTreeMap::new();
    let mut root = TreeTextNode::default();
    for parts in &paths {
        if parts.len() > depth {
            *collapsed.entry(parts[..depth].to_vec()).or_default() += 1;
        }
        root.insert(&parts[..parts.len().min(depth)]);
    }
    let label = prefix
        .map(|dir| dir.rsplit('/').next().unwrap_or(dir).to_string())
        .unwrap_or_else(|| ".".to_string());
    let mut lines = vec![label];
    render_overview(&root.children, &mut Vec::new(), &collapsed, "", &mut lines);
    let shown = lines.len() - 1;
    lines.truncate(max_lines + 1);
    Some(TreeOverview {
        text: lines.join("\n"),
        depth,
        files: paths.len(),
        clipped: shown > max_lines,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeOverview {
    pub text: String,
    pub depth: usize,
    pub files: usize,
    /// Even depth 1 had more entries than the limit, so the list was cut.
    pub clipped: bool,
}

fn render_overview(
    children: &BTreeMap<String, TreeTextNode>,
    path: &mut Vec<String>,
    collapsed: &BTreeMap<Vec<String>, usize>,
    prefix: &str,
    lines: &mut Vec<String>,
) {
    let len = children.len();
    for (index, (name, child)) in children.iter().enumerate() {
        let is_last = index + 1 == len;
        let connector = if is_last { "└── " } else { "├── " };
        path.push(name.clone());
        let label = match collapsed.get(path.as_slice()) {
            Some(1) => format!("{name}/ (1 file)"),
            Some(files) => format!("{name}/ ({files} files)"),
            None => name.clone(),
        };
        lines.push(format!("{prefix}{connector}{label}"));
        let child_prefix = format!("{prefix}{}", if is_last { "    " } else { "│   " });
        render_overview(&child.children, path, collapsed, &child_prefix, lines);
        path.pop();
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeText {
    pub text: String,
    pub entries: usize,
    pub truncated: bool,
}

#[derive(Default)]
struct TreeTextNode {
    children: BTreeMap<String, TreeTextNode>,
}

impl TreeTextNode {
    fn insert(&mut self, parts: &[String]) {
        let Some((head, tail)) = parts.split_first() else {
            return;
        };
        self.children.entry(head.clone()).or_default().insert(tail);
    }
}

pub fn tree_text_with_ignore(
    repo: &gix::Repository,
    subdir: Option<&str>,
    long: bool,
    ignore_patterns: &[String],
    max_entries: Option<usize>,
) -> anyhow::Result<TreeText> {
    let ignore_matcher = IgnoreMatcher::new(ignore_patterns)?;
    let tree = repo.head_commit()?.tree()?;

    let mut recorder = gix::traverse::tree::Recorder::default();
    tree.traverse().breadthfirst(&mut recorder)?;

    let base = super::links::resolve_path(repo, subdir.unwrap_or(""), &ignore_matcher, true)?;
    let subdir = (!base.is_empty()).then_some(base.as_str());
    let (root_label, prefix_to_strip) = match subdir {
        Some(dir) => (
            dir.split('/').next_back().unwrap_or(dir).to_string(),
            Some(dir),
        ),
        None => (".".to_string(), None),
    };

    let mut paths: Vec<_> = recorder
        .records
        .iter()
        .filter(|entry| entry.mode.is_blob() || entry.mode.is_link())
        .filter(|entry| {
            entry
                .filepath
                .to_str()
                .map(|path| !ignore_matcher.is_ignored(path))
                .unwrap_or(false)
        })
        .filter(|entry| match prefix_to_strip {
            Some(prefix) => {
                let path = entry.filepath.to_str().unwrap();
                path.starts_with(prefix)
                    && (path.len() == prefix.len()
                        || path.as_bytes().get(prefix.len()) == Some(&b'/'))
            }
            None => true,
        })
        .collect();
    paths.sort_by_key(|entry| &entry.filepath);

    let total_entries = paths.len();
    let max_entries = max_entries.unwrap_or(usize::MAX);
    let mut root = TreeTextNode::default();
    let mut inserted = 0usize;

    for entry in paths.into_iter().take(max_entries) {
        let path_str = entry.filepath.to_str().unwrap();
        let relative_path = match prefix_to_strip {
            Some(prefix) => path_str
                .strip_prefix(prefix)
                .unwrap_or(path_str)
                .trim_start_matches('/'),
            None => path_str,
        };

        if relative_path.is_empty() {
            continue;
        }

        let mut parts = relative_path
            .split('/')
            .map(ToString::to_string)
            .collect::<Vec<_>>();

        if entry.mode.is_link()
            && let Some(filename) = parts.last_mut()
        {
            filename.push_str(" [symlink]");
        } else if long && let Some(filename) = parts.last_mut() {
            let object = repo.find_object(entry.oid)?;
            let blob = object.into_blob();
            if blob.data.find_byte(0).is_some() {
                *filename = format!("{filename} [bin]");
            } else {
                let lines = count_lines(&blob.data);
                *filename = format!("{filename} ({lines} ln, ~{} tok)", lines * 5);
            }
        }

        root.insert(&parts);
        inserted += 1;
    }

    let mut lines = vec![root_label];
    render_tree_text(&root.children, "", &mut lines);

    Ok(TreeText {
        text: lines.join("\n"),
        entries: inserted,
        truncated: inserted < total_entries,
    })
}

fn render_tree_text(
    children: &BTreeMap<String, TreeTextNode>,
    prefix: &str,
    lines: &mut Vec<String>,
) {
    let len = children.len();
    for (index, (name, child)) in children.iter().enumerate() {
        let is_last = index + 1 == len;
        let connector = if is_last { "└── " } else { "├── " };
        lines.push(format!("{prefix}{connector}{name}"));

        let child_prefix = if is_last {
            format!("{prefix}    ")
        } else {
            format!("{prefix}│   ")
        };
        render_tree_text(&child.children, &child_prefix, lines);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_do_not_share_repository_caches() {
        let root = Path::new("cache");
        assert_eq!(host_cache_root_for(root, "github.com"), root);
        assert_ne!(
            host_cache_root_for(root, "one.example"),
            host_cache_root_for(root, "two.example")
        );
        assert_eq!(
            host_cache_root_for(root, "one.example"),
            root.join("hosts/one.example")
        );
    }

    #[test]
    fn cache_branch_paths_include_owner_repo_and_branch() {
        let cache_dir = Path::new("/tmp/wit-cache");
        let main = CacheTarget::new("owner/repo", "main").unwrap();
        let feature = CacheTarget::new("owner/repo", "feature/x").unwrap();

        assert_eq!(
            main.repo_path(cache_dir),
            cache_dir
                .join("owner")
                .join("repo")
                .join("branches")
                .join("b-main")
                .join("repo.git")
        );
        assert_eq!(
            feature.repo_path(cache_dir),
            cache_dir
                .join("owner")
                .join("repo")
                .join("branches")
                .join("b-feature%2Fx")
                .join("repo.git")
        );
        assert_ne!(main.repo_path(cache_dir), feature.repo_path(cache_dir));
    }

    #[test]
    fn cache_branch_paths_percent_encode_without_collisions() {
        let slash = CacheTarget::new("owner/repo", "feature/x").unwrap();
        let literal_percent = CacheTarget::new("owner/repo", "feature%2Fx").unwrap();
        let lowercase_percent = CacheTarget::new("owner/repo", "feature%2fx").unwrap();
        let uppercase = CacheTarget::new("owner/repo", "Feature/x").unwrap();
        let dot = CacheTarget::new("owner/repo", ".").unwrap();
        let reserved = CacheTarget::new("owner/repo", "con").unwrap();

        let encoded = [
            slash.encoded_branch,
            literal_percent.encoded_branch,
            lowercase_percent.encoded_branch,
            uppercase.encoded_branch,
            dot.encoded_branch,
            reserved.encoded_branch,
        ];

        assert_eq!(encoded[0], "b-feature%2Fx");
        assert_eq!(encoded[1], "b-feature%252%46x");
        assert_eq!(encoded[2], "b-feature%252fx");
        assert_eq!(encoded[3], "b-%46eature%2Fx");
        assert_eq!(encoded[4], "b-%2E");
        assert_eq!(encoded[5], "b-con");

        let unique: HashSet<&String> = encoded.iter().collect();
        assert_eq!(unique.len(), encoded.len());
    }

    #[test]
    fn cache_branch_paths_reject_invalid_identity() {
        assert!(CacheTarget::new("owner", "main").is_err());
        assert!(CacheTarget::new("owner/repo/extra", "main").is_err());
        assert!(CacheTarget::new("../victim", "main").is_err());
        assert!(CacheTarget::new("owner/..", "main").is_err());
        assert!(CacheTarget::new("./repo", "main").is_err());
        assert!(CacheTarget::new("owner/.git", "main").is_ok());
        assert!(CacheTarget::new("own er/repo", "main").is_err());
        assert!(CacheTarget::new("owner/repo\nnext", "main").is_err());
        assert!(CacheTarget::new(r"owner\repo/name", "main").is_err());
        assert!(CacheTarget::new("owner/repo", "").is_err());
    }

    fn assert_utc_timestamp(actual: &str, expected_day: &str) {
        let expected_z = format!("{expected_day}T00:00:00Z");
        let expected_offset = format!("{expected_day}T00:00:00+00:00");
        assert!(
            actual == expected_z || actual == expected_offset,
            "unexpected timestamp {actual} (expected {expected_z} or {expected_offset})"
        );
    }

    #[test]
    fn branches_metadata_format() {
        let temp = tempfile::tempdir().unwrap();
        let fixture = create_branch_metadata_fixture(&temp);
        let branches =
            list_remote_branches_from_remote("owner/repo", fixture.remote.to_str().unwrap())
                .unwrap();

        let names: Vec<&str> = branches.iter().map(|branch| branch.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["main", "behind-only", "feature/active", "feature/merged"]
        );

        let main = branch_by_name(&branches, "main");
        assert!(main.is_default);
        assert_eq!(main.tip_sha, fixture.main_sha);
        assert_eq!(main.tip_author, "Main Author <main@example.com>");
        assert_utc_timestamp(&main.tip_time, "2024-01-05");
        assert_eq!(main.ahead, 0);
        assert_eq!(main.behind, 0);
        assert!(main.merged);
        assert_eq!(main.created_time, main.tip_time);
        assert_eq!(main.created_source, BranchCreatedSource::TipCommitFallback);
        assert_eq!(main.created_source.label(), "tip commit fallback");

        let active = branch_by_name(&branches, "feature/active");
        assert!(!active.is_default);
        assert_eq!(active.tip_sha, fixture.active_sha);
        assert_eq!(active.tip_author, "Feature Author <feature@example.com>");
        assert_utc_timestamp(&active.tip_time, "2024-01-02");
        assert_eq!(active.ahead, 1);
        assert_eq!(active.behind, 3);
        assert!(!active.merged);
        assert_utc_timestamp(&active.created_time, "2024-01-02");
        assert_eq!(
            active.created_source,
            BranchCreatedSource::FirstUniqueCommit
        );
        assert_eq!(active.created_source.label(), "first unique commit");

        let behind_only = branch_by_name(&branches, "behind-only");
        assert!(!behind_only.is_default);
        assert_eq!(behind_only.tip_sha, fixture.base_sha);
        assert_eq!(behind_only.ahead, 0);
        assert_eq!(behind_only.behind, 3);
        assert!(behind_only.merged);
        assert_eq!(behind_only.created_time, behind_only.tip_time);
        assert_eq!(
            behind_only.created_source,
            BranchCreatedSource::TipCommitFallback
        );

        let merged = branch_by_name(&branches, "feature/merged");
        assert!(!merged.is_default);
        assert_eq!(merged.tip_sha, fixture.merged_sha);
        assert_eq!(merged.tip_author, "Merged Author <merged@example.com>");
        assert_utc_timestamp(&merged.tip_time, "2024-01-03");
        assert_eq!(merged.ahead, 0);
        assert_eq!(merged.behind, 2);
        assert!(merged.merged);
        assert_eq!(merged.created_time, merged.tip_time);
        assert_eq!(
            merged.created_source,
            BranchCreatedSource::TipCommitFallback
        );
    }

    fn branch_by_name<'a>(branches: &'a [BranchMetadata], name: &str) -> &'a BranchMetadata {
        branches
            .iter()
            .find(|branch| branch.name == name)
            .unwrap_or_else(|| panic!("missing branch {name}"))
    }

    struct BranchMetadataFixture {
        remote: PathBuf,
        base_sha: String,
        active_sha: String,
        merged_sha: String,
        main_sha: String,
    }

    fn create_branch_metadata_fixture(temp: &tempfile::TempDir) -> BranchMetadataFixture {
        let worktree = temp.path().join("branches-worktree");
        let remote = temp.path().join("branches-remote.git");

        run_git(&["init", worktree.to_str().unwrap()], None);
        run_git(&["checkout", "-b", "main"], Some(&worktree));
        std::fs::write(worktree.join("README.md"), "main base\n").unwrap();
        let base_sha = commit_all_with_author(
            &worktree,
            "main base",
            "Main Author",
            "main@example.com",
            "2024-01-01T00:00:00 +0000",
        );

        run_git(&["init", "--bare", remote.to_str().unwrap()], None);
        run_git(
            &["remote", "add", "origin", remote.to_str().unwrap()],
            Some(&worktree),
        );
        run_git(&["push", "origin", "main"], Some(&worktree));
        run_git(&["symbolic-ref", "HEAD", "refs/heads/main"], Some(&remote));
        run_git(&["branch", "behind-only", &base_sha], Some(&worktree));
        run_git(&["push", "origin", "behind-only"], Some(&worktree));

        run_git(&["checkout", "-b", "feature/active"], Some(&worktree));
        std::fs::write(worktree.join("active.txt"), "active\n").unwrap();
        let active_sha = commit_all_with_author(
            &worktree,
            "active branch",
            "Feature Author",
            "feature@example.com",
            "2024-01-02T00:00:00 +0000",
        );
        run_git(&["push", "origin", "feature/active"], Some(&worktree));

        run_git(&["checkout", "main"], Some(&worktree));
        run_git(&["checkout", "-b", "feature/merged"], Some(&worktree));
        std::fs::write(worktree.join("merged.txt"), "merged\n").unwrap();
        let merged_sha = commit_all_with_author(
            &worktree,
            "merged branch",
            "Merged Author",
            "merged@example.com",
            "2024-01-03T00:00:00 +0000",
        );
        run_git(&["push", "origin", "feature/merged"], Some(&worktree));

        run_git(&["checkout", "main"], Some(&worktree));
        run_git_with_author(
            &[
                "-c",
                "user.name=Main Author",
                "-c",
                "user.email=main@example.com",
                "merge",
                "--no-ff",
                "feature/merged",
                "-m",
                "merge feature",
            ],
            Some(&worktree),
            "2024-01-04T00:00:00 +0000",
        );
        std::fs::write(worktree.join("README.md"), "main advanced\n").unwrap();
        let main_sha = commit_all_with_author(
            &worktree,
            "main advance",
            "Main Author",
            "main@example.com",
            "2024-01-05T00:00:00 +0000",
        );
        run_git(&["push", "origin", "main"], Some(&worktree));

        BranchMetadataFixture {
            remote,
            base_sha,
            active_sha,
            merged_sha,
            main_sha,
        }
    }

    fn commit_all_with_author(
        worktree: &Path,
        message: &str,
        name: &str,
        email: &str,
        date: &str,
    ) -> String {
        run_git(&["add", "."], Some(worktree));
        run_git_with_author(
            &[
                "-c",
                &format!("user.name={name}"),
                "-c",
                &format!("user.email={email}"),
                "commit",
                "-m",
                message,
            ],
            Some(worktree),
            date,
        );
        git_stdout(&["rev-parse", "HEAD"], Some(worktree))
    }

    fn run_git_with_author(args: &[&str], workdir: Option<&Path>, date: &str) {
        let mut command = Command::new("git");
        command.args(args);
        command.env("GIT_AUTHOR_DATE", date);
        command.env("GIT_COMMITTER_DATE", date);
        if let Some(dir) = workdir {
            command.current_dir(dir);
        }
        let output = command.output().expect("git command should run");
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            "git diagnostic omitted"
        );
    }

    fn run_git(args: &[&str], workdir: Option<&Path>) {
        let mut command = Command::new("git");
        command.args(args);
        if let Some(dir) = workdir {
            command.current_dir(dir);
        }
        let output = command.output().expect("git command should run");
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            "git diagnostic omitted"
        );
    }

    fn git_stdout(args: &[&str], workdir: Option<&Path>) -> String {
        let mut command = Command::new("git");
        command.args(args);
        if let Some(dir) = workdir {
            command.current_dir(dir);
        }
        let output = command.output().expect("git command should run");
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            "git diagnostic omitted"
        );
        String::from_utf8(output.stdout)
            .expect("git stdout should be utf-8")
            .trim()
            .to_string()
    }

    fn create_remote_with_default_branch(
        temp: &tempfile::TempDir,
        default_branch: &str,
    ) -> (PathBuf, String) {
        let worktree = temp.path().join("worktree");
        let bare_repo = temp.path().join("remote.git");

        run_git(&["init", worktree.to_str().unwrap()], None);
        run_git(&["checkout", "-b", default_branch], Some(&worktree));
        std::fs::write(worktree.join("README.md"), "hello\n").unwrap();
        run_git(&["add", "README.md"], Some(&worktree));
        run_git(
            &[
                "-c",
                "user.name=wit-test",
                "-c",
                "user.email=wit-test@example.com",
                "commit",
                "-m",
                "init",
            ],
            Some(&worktree),
        );

        run_git(&["init", "--bare", bare_repo.to_str().unwrap()], None);
        run_git(
            &["remote", "add", "origin", bare_repo.to_str().unwrap()],
            Some(&worktree),
        );
        run_git(&["push", "origin", default_branch], Some(&worktree));
        let branch_ref = format!("refs/heads/{default_branch}");
        run_git(&["symbolic-ref", "HEAD", &branch_ref], Some(&bare_repo));
        let sha = git_stdout(&["rev-parse", "HEAD"], Some(&worktree));

        (bare_repo, sha)
    }

    fn commit_and_push_file(temp: &tempfile::TempDir, branch: &str, content: &str) -> String {
        let worktree = temp.path().join("worktree");
        run_git(&["checkout", branch], Some(&worktree));
        std::fs::write(worktree.join("README.md"), content).unwrap();
        run_git(&["add", "README.md"], Some(&worktree));
        run_git(
            &[
                "-c",
                "user.name=wit-test",
                "-c",
                "user.email=wit-test@example.com",
                "commit",
                "-m",
                "update",
            ],
            Some(&worktree),
        );
        run_git(&["push", "origin", branch], Some(&worktree));
        git_stdout(&["rev-parse", "HEAD"], Some(&worktree))
    }

    fn create_branch_with_file(
        temp: &tempfile::TempDir,
        base_branch: &str,
        branch: &str,
        path: &str,
        content: &str,
    ) -> String {
        let worktree = temp.path().join("worktree");
        run_git(&["checkout", base_branch], Some(&worktree));
        run_git(&["checkout", "-B", branch], Some(&worktree));
        let file_path = worktree.join(path);
        if let Some(parent) = file_path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&file_path, content).unwrap();
        run_git(&["add", path], Some(&worktree));
        let message = format!("update {branch}");
        run_git(
            &[
                "-c",
                "user.name=wit-test",
                "-c",
                "user.email=wit-test@example.com",
                "commit",
                "-m",
                &message,
            ],
            Some(&worktree),
        );
        run_git(&["push", "--force", "origin", branch], Some(&worktree));
        git_stdout(&["rev-parse", "HEAD"], Some(&worktree))
    }

    fn create_bare_repo_with_commit(temp: &tempfile::TempDir, bare_repo: &Path) {
        let worktree = temp.path().join("atomic-worktree");
        run_git(&["init", worktree.to_str().unwrap()], None);
        run_git(&["checkout", "-b", "main"], Some(&worktree));
        std::fs::write(worktree.join("README.md"), "hello\n").unwrap();
        run_git(&["add", "README.md"], Some(&worktree));
        run_git(
            &[
                "-c",
                "user.name=wit-test",
                "-c",
                "user.email=wit-test@example.com",
                "commit",
                "-m",
                "init",
            ],
            Some(&worktree),
        );
        if let Some(parent) = bare_repo.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        run_git(
            &[
                "clone",
                "--bare",
                worktree.to_str().unwrap(),
                bare_repo.to_str().unwrap(),
            ],
            None,
        );
    }

    fn resolved_cache_target_for_test(branch: &str, sha: &str) -> ResolvedCacheTarget {
        ResolvedCacheTarget {
            target: CacheTarget::new("owner/repo", branch).unwrap(),
            remote_url: "/tmp/remote.git".to_string(),
            branch: ResolvedBranch {
                name: branch.to_string(),
                current_sha: sha.to_string(),
            },
        }
    }

    #[tokio::test]
    async fn cache_fill_prefers_verified_cloud_pack_and_records_source() {
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{method, path, query_param},
        };
        let fx = cloud::tests::fixture("pub fn from_cloud() {}\n");
        let server = MockServer::builder().start().await;
        Mock::given(method("GET"))
            .and(path(format!("/v1/github/octo/demo/{}.pack", fx.commit)))
            .and(query_param("branch", "main"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(fx.pack.clone()))
            .expect(1)
            .mount(&server)
            .await;
        let config = cloud::CloudCacheConfig::from_values(Some(&server.uri()), None, None, None);
        let temp = tempfile::tempdir().unwrap();
        let cache_dir = temp.path().to_path_buf();
        let commit = fx.commit.clone();

        let (head, metadata) = tokio::task::spawn_blocking(move || {
            cloud::set_test_config(config);
            let resolved = ResolvedCacheTarget {
                target: CacheTarget::new("octo/demo", "main").unwrap(),
                remote_url: "https://github.com/octo/demo".to_string(),
                branch: ResolvedBranch {
                    name: "main".to_string(),
                    current_sha: commit,
                },
            };
            let repo = cache_github_repo_target(
                &resolved,
                &cache_dir,
                CacheAcquisitionMode::ForceInvalidate,
            )
            .unwrap();
            let metadata = read_cache_metadata(&resolved.target.metadata_path(&cache_dir)).unwrap();
            (repo.head_commit().unwrap().id().to_string(), metadata)
        })
        .await
        .unwrap();

        assert_eq!(head, fx.commit);
        assert_eq!(metadata.current_sha, fx.commit);
        assert_eq!(metadata.fill_source, Some(FillSource::Cloud));
    }

    #[test]
    fn cache_metadata_without_fill_source_still_parses() {
        let resolved = resolved_cache_target_for_test("main", "abc");
        let mut value = serde_json::to_value(CacheMetadata::new(&resolved, 1, 2)).unwrap();
        assert!(value.get("fill_source").is_none());
        value["fill_source"] = serde_json::json!("github");
        let parsed: CacheMetadata = serde_json::from_value(value).unwrap();
        assert_eq!(parsed.fill_source, Some(FillSource::Github));
    }

    #[test]
    fn cache_default_branch_resolution_uses_remote_head_branch_and_sha() {
        let temp = tempfile::tempdir().unwrap();
        let (remote, sha) = create_remote_with_default_branch(&temp, "trunk");
        let cache_dir = temp.path().join("cache");

        let resolved = default_cache_target("owner/repo", remote.to_str().unwrap()).unwrap();

        assert_eq!(resolved.branch.name, "trunk");
        assert_eq!(resolved.branch.current_sha, sha);
        assert_eq!(resolved.target.owner_repo, "owner/repo");
        assert_eq!(resolved.target.branch, "trunk");
        assert_eq!(
            resolved.target.repo_path(&cache_dir),
            cache_dir
                .join("owner")
                .join("repo")
                .join("branches")
                .join("b-trunk")
                .join("repo.git")
        );
    }

    #[test]
    fn cache_default_branch_resolution_preserves_slash_branch_key() {
        let temp = tempfile::tempdir().unwrap();
        let (remote, sha) = create_remote_with_default_branch(&temp, "release/v1");
        let cache_dir = temp.path().join("cache");

        let resolved = default_cache_target("owner/repo", remote.to_str().unwrap()).unwrap();

        assert_eq!(resolved.branch.name, "release/v1");
        assert_eq!(resolved.branch.current_sha, sha);
        assert_eq!(
            resolved.target.repo_path(&cache_dir),
            cache_dir
                .join("owner")
                .join("repo")
                .join("branches")
                .join("b-release%2Fv1")
                .join("repo.git")
        );
    }

    #[test]
    fn cache_default_branch_resolution_rejects_unresolved_head() {
        let err = parse_default_branch_ls_remote("abc123\tHEAD\n").unwrap_err();
        assert!(err.to_string().contains("remote HEAD did not resolve"));
    }

    #[test]
    fn cache_default_branch_resolution_uses_cached_default_branch_metadata() {
        let temp = tempfile::tempdir().unwrap();
        let cache_dir = temp.path().join("cache");
        let remote_url = temp
            .path()
            .join("missing.git")
            .to_string_lossy()
            .to_string();
        let resolved = ResolvedCacheTarget {
            target: CacheTarget::new("owner/repo", "trunk").unwrap(),
            remote_url: remote_url.clone(),
            branch: ResolvedBranch {
                name: "trunk".to_string(),
                current_sha: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
            },
        };
        let metadata = CacheMetadata::new(&resolved, 100, 200);
        write_cache_metadata(&resolved.target.metadata_path(&cache_dir), &metadata).unwrap();
        write_default_branch_metadata(&cache_dir, &resolved).unwrap();

        let cached = default_cache_target_for_cache(
            "owner/repo",
            &remote_url,
            &cache_dir,
            CacheAcquisitionMode::ServeStaleAndRevalidate,
        )
        .unwrap();

        assert_eq!(cached.branch.name, "trunk");
        assert_eq!(
            cached.branch.current_sha,
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        );
        assert_eq!(
            cached.target.repo_path(&cache_dir),
            resolved.target.repo_path(&cache_dir)
        );
    }

    #[test]
    fn cli_read_guards_head_and_blobs_against_a_second_refresh() {
        let temp = tempfile::tempdir().unwrap();
        let cache_dir = temp.path().join("cache");
        let (remote, sha) = create_remote_with_default_branch(&temp, "trunk");
        let read = locked_branch_read(
            "owner/repo",
            remote.to_str().unwrap(),
            &cache_dir,
            CacheBranchSelection::Default,
            CacheAcquisitionMode::ForceInvalidate,
        )
        .unwrap();
        let target = CacheTarget::new("owner/repo", "trunk").unwrap();
        let path = target.lock_path(&cache_dir);
        assert!(try_acquire_cache_lock(&path).unwrap().is_none());
        assert_eq!(
            branch_read_provenance("owner/repo", &read)
                .unwrap()
                .commit_sha,
            sha
        );
        assert_eq!(read_file(&read, "README.md").unwrap(), "hello\n");
        drop(read);
        assert!(try_acquire_cache_lock(&path).unwrap().is_some());
    }

    #[test]
    fn cache_default_branch_stale_read_uses_marker_without_remote() {
        let temp = tempfile::tempdir().unwrap();
        let cache_dir = temp.path().join("cache");
        let (remote, _) = create_remote_with_default_branch(&temp, "trunk");
        let remote_url = remote.to_string_lossy().to_string();

        let initial = cache_github_repo_from_remote(
            "owner/repo",
            &remote_url,
            &cache_dir,
            CacheBranchSelection::Default,
            CacheAcquisitionMode::ForceInvalidate,
        )
        .unwrap();
        assert_eq!(read_file(&initial, "README.md").unwrap(), "hello\n");

        std::fs::rename(&remote, temp.path().join("remote-gone.git")).unwrap();
        let stale = cache_github_repo_from_remote(
            "owner/repo",
            &remote_url,
            &cache_dir,
            CacheBranchSelection::Default,
            CacheAcquisitionMode::ServeStaleAndRevalidate,
        )
        .unwrap();

        assert_eq!(read_file(&stale, "README.md").unwrap(), "hello\n");
        assert_eq!(stale.path(), initial.path());
    }

    #[test]
    fn cache_default_branch_resolution_cache_metadata_writes_real_cache_path() {
        let temp = tempfile::tempdir().unwrap();
        let cache_dir = temp.path().join("cache");
        let legacy_path = repo_cache_root(&cache_dir, "owner/repo").unwrap();
        create_bare_repo_with_commit(&temp, &legacy_path);
        assert!(is_legacy_bare_cache_dir(&legacy_path));

        let (remote, sha) = create_remote_with_default_branch(&temp, "trunk");
        remove_legacy_repo_cache_if_present(&cache_dir, "owner/repo").unwrap();
        let resolved = default_cache_target("owner/repo", remote.to_str().unwrap()).unwrap();
        let repo = cache_github_repo_target(
            &resolved,
            &cache_dir,
            CacheAcquisitionMode::ServeStaleAndRevalidate,
        )
        .unwrap();
        let repo_path = cache_dir
            .join("owner")
            .join("repo")
            .join("branches")
            .join("b-trunk")
            .join("repo.git");
        let metadata_path = repo_path.parent().unwrap().join(CACHE_METADATA_FILE);

        assert_eq!(repo.path(), repo_path);
        assert!(repo.head_commit().is_ok());
        assert!(!legacy_path.join("HEAD").exists());
        assert!(!legacy_path.join("objects").exists());
        assert!(repo_path.exists());

        let metadata = read_cache_metadata(&metadata_path).unwrap();
        assert_eq!(metadata.owner_repo, "owner/repo");
        assert_eq!(metadata.branch, "trunk");
        assert_eq!(metadata.remote_url, remote.to_str().unwrap());
        assert_eq!(metadata.current_sha, sha);
        assert_eq!(metadata.cache_schema_version, CACHE_SCHEMA_VERSION);
        assert!(metadata.last_checked_at > 0);
        assert!(metadata.last_updated_at > 0);
    }

    #[test]
    fn cache_explicit_branch_selection() {
        let temp = tempfile::tempdir().unwrap();
        let cache_dir = temp.path().join("cache");
        let (remote, default_sha) = create_remote_with_default_branch(&temp, "trunk");
        let branch_sha =
            create_branch_with_file(&temp, "trunk", "feature/api", "README.md", "feature\n");
        let remote_url = remote.to_str().unwrap();

        let default_repo = cache_github_repo_from_remote(
            "owner/repo",
            remote_url,
            &cache_dir,
            CacheBranchSelection::Default,
            CacheAcquisitionMode::ServeStaleAndRevalidate,
        )
        .unwrap();
        assert_eq!(read_file(&default_repo, "README.md").unwrap(), "hello\n");
        let default_target = CacheTarget::new("owner/repo", "trunk").unwrap();
        let default_metadata =
            read_cache_metadata(&default_target.metadata_path(&cache_dir)).unwrap();
        assert_eq!(default_metadata.branch, "trunk");
        assert_eq!(default_metadata.current_sha, default_sha);

        let named_repo = cache_github_repo_from_remote(
            "owner/repo",
            remote_url,
            &cache_dir,
            CacheBranchSelection::named("feature/api"),
            CacheAcquisitionMode::ServeStaleAndRevalidate,
        )
        .unwrap();
        assert_eq!(read_file(&named_repo, "README.md").unwrap(), "feature\n");
        let named_target = CacheTarget::new("owner/repo", "feature/api").unwrap();
        let named_metadata = read_cache_metadata(&named_target.metadata_path(&cache_dir)).unwrap();
        assert_eq!(named_metadata.branch, "feature/api");
        assert_eq!(named_metadata.current_sha, branch_sha);
        assert_ne!(default_repo.path(), named_repo.path());

        let missing = cache_target_for_cache(
            "owner/repo",
            remote_url,
            &cache_dir,
            &CacheBranchSelection::named("missing/branch"),
            CacheAcquisitionMode::ForceInvalidate,
        )
        .unwrap_err();
        assert!(missing.to_string().contains("missing/branch"));
    }

    #[test]
    fn cache_explicit_branch_isolation() {
        let temp = tempfile::tempdir().unwrap();
        let cache_dir = temp.path().join("cache");
        let (remote, _) = create_remote_with_default_branch(&temp, "trunk");
        let remote_url = remote.to_str().unwrap();
        let branches = [
            ("feature/x", "slash branch\n"),
            ("feature%2Fx", "percent branch\n"),
            ("Uppercase/x", "uppercase branch\n"),
            ("release/v1.0", "dot branch\n"),
        ];
        for (branch, content) in branches {
            create_branch_with_file(&temp, "trunk", branch, "branch.txt", content);
        }

        let default_repo = cache_github_repo_from_remote(
            "owner/repo",
            remote_url,
            &cache_dir,
            CacheBranchSelection::Default,
            CacheAcquisitionMode::ForceInvalidate,
        )
        .unwrap();
        assert_eq!(read_file(&default_repo, "README.md").unwrap(), "hello\n");

        let mut paths = HashSet::new();
        paths.insert(default_repo.path().to_path_buf());
        for (branch, content) in branches {
            let repo = cache_github_repo_from_remote(
                "owner/repo",
                remote_url,
                &cache_dir,
                CacheBranchSelection::named(branch),
                CacheAcquisitionMode::ForceInvalidate,
            )
            .unwrap();
            assert_eq!(read_file(&repo, "branch.txt").unwrap(), content);
            assert!(
                paths.insert(repo.path().to_path_buf()),
                "branch {branch} reused another branch cache path"
            );
            let metadata = read_cache_metadata(
                &CacheTarget::new("owner/repo", branch)
                    .unwrap()
                    .metadata_path(&cache_dir),
            )
            .unwrap();
            assert_eq!(metadata.branch, branch);
        }
    }

    #[test]
    fn cache_explicit_branch_revalidation() {
        let temp = tempfile::tempdir().unwrap();
        let cache_dir = temp.path().join("cache");
        let (remote, _) = create_remote_with_default_branch(&temp, "trunk");
        let remote_url = remote.to_str().unwrap();
        let old_sha = create_branch_with_file(&temp, "trunk", "feature/api", "README.md", "old\n");

        let initial = cache_github_repo_from_remote(
            "owner/repo",
            remote_url,
            &cache_dir,
            CacheBranchSelection::named("feature/api"),
            CacheAcquisitionMode::ForceInvalidate,
        )
        .unwrap();
        assert_eq!(read_file(&initial, "README.md").unwrap(), "old\n");

        let new_sha = commit_and_push_file(&temp, "feature/api", "new\n");
        assert_ne!(old_sha, new_sha);

        let stale = cache_github_repo_from_remote(
            "owner/repo",
            remote_url,
            &cache_dir,
            CacheBranchSelection::named("feature/api"),
            CacheAcquisitionMode::ServeStaleAndRevalidate,
        )
        .unwrap();
        assert_eq!(read_file(&stale, "README.md").unwrap(), "old\n");

        revalidate_github_repo_from_remote(
            "owner/repo",
            remote_url,
            &cache_dir,
            CacheBranchSelection::named("feature/api"),
        )
        .unwrap();
        let refreshed = gix::open(stale.path()).unwrap();
        assert_eq!(read_file(&refreshed, "README.md").unwrap(), "new\n");
        let metadata = read_cache_metadata(
            &CacheTarget::new("owner/repo", "feature/api")
                .unwrap()
                .metadata_path(&cache_dir),
        )
        .unwrap();
        assert_eq!(metadata.current_sha, new_sha);

        commit_and_push_file(&temp, "feature/api", "forced\n");
        let forced = cache_github_repo_from_remote(
            "owner/repo",
            remote_url,
            &cache_dir,
            CacheBranchSelection::named("feature/api"),
            CacheAcquisitionMode::ForceInvalidate,
        )
        .unwrap();
        assert_eq!(read_file(&forced, "README.md").unwrap(), "forced\n");
    }

    #[test]
    fn cache_revalidation_discards_sample_after_concurrent_refresh() {
        let temp = tempfile::tempdir().unwrap();
        let cache_dir = temp.path().join("cache");
        let (remote, old_sha) = create_remote_with_default_branch(&temp, "trunk");
        let remote_url = remote.to_str().unwrap();
        let original = default_cache_target("owner/repo", remote_url).unwrap();
        cache_github_repo_target(&original, &cache_dir, CacheAcquisitionMode::ForceInvalidate)
            .unwrap();

        let new_sha = commit_and_push_file(&temp, "trunk", "forced refresh\n");
        assert_ne!(old_sha, new_sha);
        let refreshed = default_cache_target("owner/repo", remote_url).unwrap();
        cache_github_repo_target(
            &refreshed,
            &cache_dir,
            CacheAcquisitionMode::ForceInvalidate,
        )
        .unwrap();
        let metadata_path = refreshed.target.metadata_path(&cache_dir);
        let expected_metadata = read_cache_metadata(&metadata_path).unwrap();

        apply_cache_revalidation(&original, &cache_dir, Ok(old_sha)).unwrap();
        assert_eq!(
            read_cache_metadata(&metadata_path).unwrap(),
            expected_metadata,
            "a stale SHA sample must not overwrite a concurrently refreshed cache"
        );

        apply_cache_revalidation(
            &original,
            &cache_dir,
            Err(anyhow::anyhow!("stale lookup failure")),
        )
        .unwrap();
        assert_eq!(
            read_cache_metadata(&metadata_path).unwrap(),
            expected_metadata,
            "a stale lookup failure must not overwrite newer refresh metadata"
        );
        let repo = gix::open(refreshed.target.repo_path(&cache_dir)).unwrap();
        assert_eq!(read_file(&repo, "README.md").unwrap(), "forced refresh\n");
    }

    #[test]
    fn cache_explicit_branch_revalidation_worker_args_include_branch() {
        let resolved = resolved_cache_target_for_test(
            "feature/api",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        );
        assert_eq!(
            cache_revalidation_args(&resolved),
            vec![
                "__cache-revalidate",
                "--repo",
                "owner/repo",
                "--branch",
                "feature/api"
            ]
        );
    }

    #[test]
    fn inconsistent_metadata_never_authorizes_a_cache_hit() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("cache");
        let (remote, original) = create_remote_with_default_branch(&temp, "trunk");
        let resolved = default_cache_target("owner/repo", remote.to_str().unwrap()).unwrap();
        let force = CacheAcquisitionMode::ForceInvalidate;
        let stale = CacheAcquisitionMode::ServeStaleAndRevalidate;
        drop(cache_github_repo_target(&resolved, &dir, force).unwrap());
        let metadata_path = resolved.target.metadata_path(&dir);
        let mut invalid = read_cache_metadata(&metadata_path).unwrap();
        invalid.current_sha = "f".repeat(40);
        let new_sha = commit_and_push_file(&temp, "trunk", "repaired\n");
        assert_ne!(new_sha, original);
        for contextual in [false, true] {
            write_cache_metadata(&metadata_path, &invalid).unwrap();
            assert!(
                reusable_branch(stale, &resolved, &invalid, &resolved.target.repo_path(&dir))
                    .is_none()
            );
            let repo = if contextual {
                cache_github_repo_target_with_context(
                    &OperationContext::default(),
                    &resolved,
                    &dir,
                    stale,
                )
            } else {
                cache_github_repo_target(&resolved, &dir, stale)
            }
            .unwrap();
            assert_eq!(read_file(&repo, "README.md").unwrap(), "repaired\n");
            assert_eq!(
                read_cache_metadata(&metadata_path).unwrap().current_sha,
                new_sha
            );
        }
    }

    #[test]
    fn branch_move_cannot_publish_a_mismatched_marker() {
        let temp = tempfile::tempdir().unwrap();
        let (remote, _) = create_remote_with_default_branch(&temp, "trunk");
        let resolved = default_cache_target("owner/repo", remote.to_str().unwrap()).unwrap();
        commit_and_push_file(&temp, "trunk", "changed\n");
        let dir = temp.path().join("cache");
        let err = cache_github_repo_target(&resolved, &dir, CacheAcquisitionMode::ForceInvalidate)
            .unwrap_err();
        assert!(err.to_string().contains("branch changed while fetching"));
        assert!(!resolved.target.metadata_path(&dir).exists());
    }

    #[test]
    fn cache_swr_serves_cached_first() {
        let temp = tempfile::tempdir().unwrap();
        let cache_dir = temp.path().join("cache");
        let (remote, old_sha) = create_remote_with_default_branch(&temp, "trunk");
        let remote_url = remote.to_str().unwrap();
        let resolved = default_cache_target("owner/repo", remote_url).unwrap();

        let repo =
            cache_github_repo_target(&resolved, &cache_dir, CacheAcquisitionMode::ForceInvalidate)
                .unwrap();
        assert_eq!(read_file(&repo, "README.md").unwrap(), "hello\n");

        let new_sha = commit_and_push_file(&temp, "trunk", "new content\n");
        let cached = default_cache_target_for_cache(
            "owner/repo",
            remote_url,
            &cache_dir,
            CacheAcquisitionMode::ServeStaleAndRevalidate,
        )
        .unwrap();
        assert_eq!(cached.branch.current_sha, old_sha);

        let stale_repo = cache_github_repo_target(
            &cached,
            &cache_dir,
            CacheAcquisitionMode::ServeStaleAndRevalidate,
        )
        .unwrap();
        assert_eq!(read_file(&stale_repo, "README.md").unwrap(), "hello\n");

        revalidate_cache_target(&cached, &cache_dir).unwrap();

        let refreshed_repo = gix::open(cached.target.repo_path(&cache_dir)).unwrap();
        assert_eq!(
            read_file(&refreshed_repo, "README.md").unwrap(),
            "new content\n"
        );
        let metadata = read_cache_metadata(&cached.target.metadata_path(&cache_dir)).unwrap();
        assert_eq!(metadata.current_sha, new_sha);
        assert!(metadata.last_error.is_none());
    }

    #[test]
    fn cache_swr_refreshes_on_sha_change_updates_checked_at_when_sha_matches() {
        let temp = tempfile::tempdir().unwrap();
        let cache_dir = temp.path().join("cache");
        let (remote, old_sha) = create_remote_with_default_branch(&temp, "trunk");
        let remote_url = remote.to_str().unwrap();
        let resolved = default_cache_target("owner/repo", remote_url).unwrap();
        cache_github_repo_target(&resolved, &cache_dir, CacheAcquisitionMode::ForceInvalidate)
            .unwrap();

        let metadata_path = resolved.target.metadata_path(&cache_dir);
        let mut metadata = read_cache_metadata(&metadata_path).unwrap();
        metadata.last_checked_at = 1;
        metadata.last_updated_at = 2;
        metadata.last_error = Some("old error".to_string());
        write_cache_metadata(&metadata_path, &metadata).unwrap();

        revalidate_cache_target(&resolved, &cache_dir).unwrap();

        let checked = read_cache_metadata(&metadata_path).unwrap();
        assert_eq!(checked.current_sha, old_sha);
        assert!(checked.last_checked_at > 1);
        assert_eq!(checked.last_updated_at, 2);
        assert!(checked.last_error.is_none());
    }

    #[test]
    fn cache_swr_refreshes_on_sha_change_refreshes_only_when_sha_differs() {
        let temp = tempfile::tempdir().unwrap();
        let cache_dir = temp.path().join("cache");
        let (remote, old_sha) = create_remote_with_default_branch(&temp, "trunk");
        let remote_url = remote.to_str().unwrap();
        let resolved = default_cache_target("owner/repo", remote_url).unwrap();
        cache_github_repo_target(&resolved, &cache_dir, CacheAcquisitionMode::ForceInvalidate)
            .unwrap();

        let new_sha = commit_and_push_file(&temp, "trunk", "new content\n");
        assert_ne!(old_sha, new_sha);

        revalidate_cache_target(&resolved, &cache_dir).unwrap();

        let refreshed_repo = gix::open(resolved.target.repo_path(&cache_dir)).unwrap();
        assert_eq!(
            read_file(&refreshed_repo, "README.md").unwrap(),
            "new content\n"
        );
        let metadata = read_cache_metadata(&resolved.target.metadata_path(&cache_dir)).unwrap();
        assert_eq!(metadata.current_sha, new_sha);
        assert!(metadata.last_error.is_none());
    }

    #[test]
    fn path_suggestions_fix_common_agent_guesses() {
        let paths = || {
            [
                "tokio/src/runtime/builder.rs",
                "tokio/src/task/builder.rs",
                "tokio-util/src/lib.rs",
                "README.md",
            ]
            .map(str::to_string)
        };
        // A missing workspace prefix.
        assert_eq!(
            rank_path_suggestions(paths(), "src/runtime/builder.rs"),
            vec!["tokio/src/runtime/builder.rs", "tokio/src/task/builder.rs"]
        );
        // A clone directory prefix.
        assert_eq!(
            rank_path_suggestions(paths(), "tokio/tokio/src/runtime/builder.rs")[0],
            "tokio/src/runtime/builder.rs"
        );
        assert!(rank_path_suggestions(paths(), "nothing/like/this.go").is_empty());
        assert!(rank_path_suggestions(paths(), "/").is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn remote_lookup_error_names_a_missing_repository() {
        use std::os::unix::process::ExitStatusExt;
        let output = |stderr: &str| std::process::Output {
            status: std::process::ExitStatus::from_raw(128 << 8),
            stdout: Vec::new(),
            stderr: stderr.as_bytes().to_vec(),
        };
        let missing = remote_lookup_error(
            "https://github.com/burntushi/ripgrep.git",
            &output(
                "fatal: could not read Username for 'https://github.com': terminal prompts disabled",
            ),
            "resolve the default branch",
        );
        assert!(
            missing
                .to_string()
                .starts_with("repository burntushi/ripgrep was not found on GitHub"),
            "{missing}"
        );
        assert!(!missing.to_string().contains("Username"), "{missing}");
        let offline = remote_lookup_error(
            "https://github.com/owner/repo",
            &output("fatal: unable to access: Could not resolve host"),
            "resolve the default branch",
        );
        assert!(
            offline
                .to_string()
                .starts_with("could not reach owner/repo"),
            "{offline}"
        );
    }

    #[test]
    fn cache_swr_refreshes_on_sha_change_preserves_cache_on_remote_failure() {
        let temp = tempfile::tempdir().unwrap();
        let cache_dir = temp.path().join("cache");
        let (remote, old_sha) = create_remote_with_default_branch(&temp, "trunk");
        let remote_url = remote.to_str().unwrap();
        let resolved = default_cache_target("owner/repo", remote_url).unwrap();
        cache_github_repo_target(&resolved, &cache_dir, CacheAcquisitionMode::ForceInvalidate)
            .unwrap();
        let missing_remote = temp.path().join("missing.git");
        let failing = ResolvedCacheTarget {
            target: resolved.target.clone(),
            remote_url: missing_remote.to_string_lossy().to_string(),
            branch: resolved.branch.clone(),
        };

        let err = revalidate_cache_target(&failing, &cache_dir).unwrap_err();
        assert!(err.to_string().contains("git ls-remote failed"));

        let repo = gix::open(resolved.target.repo_path(&cache_dir)).unwrap();
        assert_eq!(read_file(&repo, "README.md").unwrap(), "hello\n");
        let metadata = read_cache_metadata(&resolved.target.metadata_path(&cache_dir)).unwrap();
        assert_eq!(metadata.current_sha, old_sha);
        assert!(metadata.last_error.is_some());
    }

    #[test]
    fn cache_force_invalidation_refreshes_before_returning() {
        let temp = tempfile::tempdir().unwrap();
        let cache_dir = temp.path().join("cache");
        let (remote, old_sha) = create_remote_with_default_branch(&temp, "trunk");
        let remote_url = remote.to_str().unwrap();
        let initial = default_cache_target("owner/repo", remote_url).unwrap();
        cache_github_repo_target(&initial, &cache_dir, CacheAcquisitionMode::ForceInvalidate)
            .unwrap();

        let new_sha = commit_and_push_file(&temp, "trunk", "forced refresh\n");
        assert_ne!(old_sha, new_sha);
        let refreshed = default_cache_target_for_cache(
            "owner/repo",
            remote_url,
            &cache_dir,
            CacheAcquisitionMode::ForceInvalidate,
        )
        .unwrap();

        let repo = cache_github_repo_target(
            &refreshed,
            &cache_dir,
            CacheAcquisitionMode::ForceInvalidate,
        )
        .unwrap();

        assert_eq!(read_file(&repo, "README.md").unwrap(), "forced refresh\n");
        let metadata = read_cache_metadata(&refreshed.target.metadata_path(&cache_dir)).unwrap();
        assert_eq!(metadata.current_sha, new_sha);
        assert!(metadata.last_error.is_none());
    }

    #[test]
    fn cache_metadata_round_trips_required_fields() {
        let temp = tempfile::tempdir().unwrap();
        let resolved =
            resolved_cache_target_for_test("trunk", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        let metadata_path = resolved.target.metadata_path(temp.path());
        let metadata = CacheMetadata::new(&resolved, 100, 200);

        write_cache_metadata(&metadata_path, &metadata).unwrap();

        let stored = read_cache_metadata(&metadata_path).unwrap();
        assert_eq!(stored, metadata);
        assert!(read_cache_metadata(&metadata_path).is_ok_and(|m| m.matches_identity(&resolved)));

        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&metadata_path).unwrap()).unwrap();
        for key in [
            "cache_schema_version",
            "owner_repo",
            "branch",
            "remote_url",
            "current_sha",
            "last_checked_at",
            "last_updated_at",
        ] {
            assert!(raw.get(key).is_some(), "metadata missing {key}");
        }
        assert_eq!(raw["owner_repo"], "owner/repo");
        assert_eq!(raw["branch"], "trunk");
        assert_eq!(raw["remote_url"], "/tmp/remote.git");
        assert_eq!(
            raw["current_sha"],
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        );
        assert_eq!(raw["cache_schema_version"], CACHE_SCHEMA_VERSION);
    }

    #[test]
    fn cache_metadata_rejects_missing_corrupt_or_incompatible_metadata() {
        let temp = tempfile::tempdir().unwrap();
        let resolved =
            resolved_cache_target_for_test("trunk", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        let metadata_path = resolved.target.metadata_path(temp.path());

        assert!(!read_cache_metadata(&metadata_path).is_ok_and(|m| m.matches_identity(&resolved)));

        std::fs::create_dir_all(metadata_path.parent().unwrap()).unwrap();
        std::fs::write(&metadata_path, b"{").unwrap();
        assert!(!read_cache_metadata(&metadata_path).is_ok_and(|m| m.matches_identity(&resolved)));

        let mut old_schema = CacheMetadata::new(&resolved, 100, 200);
        old_schema.cache_schema_version = 0;
        std::fs::write(&metadata_path, serde_json::to_vec(&old_schema).unwrap()).unwrap();
        assert!(!read_cache_metadata(&metadata_path).is_ok_and(|m| m.matches_identity(&resolved)));

        let other_branch = resolved_cache_target_for_test(
            "release/v1",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        );
        let wrong_identity = CacheMetadata::new(&other_branch, 100, 200);
        std::fs::write(&metadata_path, serde_json::to_vec(&wrong_identity).unwrap()).unwrap();
        assert!(!read_cache_metadata(&metadata_path).is_ok_and(|m| m.matches_identity(&resolved)));
    }

    #[test]
    fn cache_metadata_atomicity_preserves_valid_metadata_when_temp_write_is_partial() {
        let temp = tempfile::tempdir().unwrap();
        let resolved =
            resolved_cache_target_for_test("trunk", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        let repo_path = resolved.target.repo_path(temp.path());
        let metadata_path = resolved.target.metadata_path(temp.path());
        let metadata = CacheMetadata::new(&resolved, 100, 200);

        create_bare_repo_with_commit(&temp, &repo_path);
        let repo = gix::open(&repo_path).unwrap();
        assert!(repo.head_commit().is_ok());

        write_cache_metadata(&metadata_path, &metadata).unwrap();
        let updated = CacheMetadata::new(&resolved, 300, 400);
        let temp_path = write_cache_metadata_temp(&metadata_path, &updated).unwrap();

        let repo = gix::open(&repo_path).unwrap();
        assert!(repo.head_commit().is_ok());
        assert_eq!(read_cache_metadata(&metadata_path).unwrap(), metadata);
        assert!(read_cache_metadata(&metadata_path).is_ok_and(|m| m.matches_identity(&resolved)));

        std::fs::write(&temp_path, b"{").unwrap();

        let repo = gix::open(&repo_path).unwrap();
        assert!(repo.head_commit().is_ok());
        assert_eq!(read_cache_metadata(&metadata_path).unwrap(), metadata);
        assert!(read_cache_metadata(&metadata_path).is_ok_and(|m| m.matches_identity(&resolved)));

        write_cache_metadata(&metadata_path, &updated).unwrap();
        assert_eq!(read_cache_metadata(&metadata_path).unwrap(), updated);
        assert!(!temp_path.exists());
    }

    #[test]
    fn cache_metadata_atomicity_removes_stale_metadata_before_repo_replacement() {
        let temp = tempfile::tempdir().unwrap();
        let resolved =
            resolved_cache_target_for_test("trunk", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        let repo_path = resolved.target.repo_path(temp.path());
        let metadata_path = resolved.target.metadata_path(temp.path());
        let metadata = CacheMetadata::new(&resolved, 100, 200);

        create_bare_repo_with_commit(&temp, &repo_path);
        write_cache_metadata(&metadata_path, &metadata).unwrap();
        assert!(read_cache_metadata(&metadata_path).is_ok_and(|m| m.matches_identity(&resolved)));

        remove_cache_metadata(&metadata_path).unwrap();

        let repo = gix::open(&repo_path).unwrap();
        assert!(repo.head_commit().is_ok());
        assert!(!read_cache_metadata(&metadata_path).is_ok_and(|m| m.matches_identity(&resolved)));
    }

    // ==================== Glob Matching Tests ====================

    #[test]
    fn compiled_globs_distinguish_basename_and_path_boundaries() {
        assert!(matches_glob("src/io/read.rs", "r?ad.rs"));
        assert!(!matches_glob("src/io/read.rs", "src/*.rs"));
        assert!(matches_glob("src/io/read.rs", "src/**/*.rs"));
        assert!(!matches_glob("src2/io/read.rs", "src/**"));
        assert!(!matches_glob("README.md.old", "README.md"));
        assert!(path_glob(Some("[invalid")).is_err());
    }

    #[test]
    fn test_glob_star_extension() {
        assert!(matches_glob("src/main.rs", "*.rs"));
        assert!(matches_glob("lib/utils/helper.rs", "*.rs"));
        assert!(!matches_glob("src/main.py", "*.rs"));
        assert!(!matches_glob("README.md", "*.rs"));
    }

    #[test]
    fn test_glob_double_star() {
        assert!(matches_glob("src/lib/mod.rs", "**/mod.rs"));
        assert!(matches_glob("mod.rs", "**/mod.rs"));
        assert!(matches_glob("a/b/c/mod.rs", "**/mod.rs"));
        assert!(!matches_glob("src/lib/main.rs", "**/mod.rs"));
    }

    #[test]
    fn test_glob_directory_prefix() {
        assert!(matches_glob("src/main.rs", "src/**"));
        assert!(matches_glob("src/lib/mod.rs", "src/**"));
        assert!(!matches_glob("tests/main.rs", "src/**"));
    }

    #[test]
    fn test_glob_negation() {
        assert!(!matches_glob("src/main.rs", "!*.rs"));
        assert!(matches_glob("src/main.py", "!*.rs"));
    }

    #[test]
    fn test_glob_exact_match() {
        assert!(matches_glob("Cargo.toml", "Cargo.toml"));
        assert!(matches_glob("src/Cargo.toml", "Cargo.toml"));
        assert!(!matches_glob("Cargo.lock", "Cargo.toml"));
    }

    // ==================== IgnoreMatcher Tests ====================

    #[test]
    fn test_ignore_matcher_literal_file_path() {
        let matcher = IgnoreMatcher::new(&["src/main.rs".to_string()]).unwrap();
        assert!(matcher.is_ignored("src/main.rs"));
        assert!(!matcher.is_ignored("src/lib.rs"));
    }

    #[test]
    fn test_ignore_matcher_literal_directory_path() {
        let matcher = IgnoreMatcher::new(&["src/generated".to_string()]).unwrap();
        assert!(matcher.is_ignored("src/generated/output.rs"));
        assert!(matcher.is_ignored("src/generated"));
        assert!(!matcher.is_ignored("src/core/mod.rs"));
    }

    #[test]
    fn test_ignore_matcher_component_name() {
        let matcher = IgnoreMatcher::new(&[".git".to_string()]).unwrap();
        assert!(matcher.is_ignored(".git/config"));
        assert!(matcher.is_ignored("vendor/.git/HEAD"));
        assert!(!matcher.is_ignored("src/gitops/mod.rs"));
    }

    #[test]
    fn test_ignore_matcher_glob_pattern() {
        let matcher = IgnoreMatcher::new(&["*.png".to_string()]).unwrap();
        assert!(matcher.is_ignored("assets/logo.png"));
        assert!(matcher.is_ignored("logo.png"));
        assert!(!matcher.is_ignored("assets/logo.svg"));
    }

    #[test]
    fn function_context_merges_overlapping_cuts_and_counts_only_hits() {
        let source = format!(
            "fn long() {{\n{}    hit();\n    hit();\n{} }}\n",
            "    step();\n".repeat(40),
            "    step();\n".repeat(40)
        );
        let options = GrepOptions {
            function_context: true,
            ..Default::default()
        };
        let rows = search_blob_bytes("lib.rs", source.as_bytes(), "hit", &options, 2).unwrap();
        assert_eq!(rows.iter().filter(|row| !row.is_context).count(), 2);
        assert_eq!(rows.iter().filter(|row| row.line_number == 0).count(), 1);
        assert_eq!(rows[0].content, "lib.rs:1-84 long (truncated)");
        assert_eq!(rows.len(), 62);
        assert!(
            rows[1..]
                .windows(2)
                .all(|w| w[0].line_number + 1 == w[1].line_number)
        );
    }

    // ==================== GrepOptions Builder Tests ====================

    #[test]
    fn test_grep_options_default() {
        let opts = GrepOptions::default();
        assert!(!opts.ignore_case);
        assert!(!opts.smart_case);
        assert!(!opts.word_regexp);
        assert!(!opts.invert_match);
        assert_eq!(opts.max_count, None);
        assert_eq!(opts.before_context, 0);
        assert_eq!(opts.after_context, 0);
        assert!(opts.glob.is_none());
        assert!(!opts.files_with_matches);
        assert!(!opts.count);
        assert!(opts.ignore.is_empty());
    }

    #[test]
    fn test_grep_options_builder() {
        let opts = GrepOptions::new()
            .ignore_case(true)
            .word_regexp(true)
            .max_count(10)
            .context(3)
            .glob(Some("*.rs".to_string()))
            .ignore(vec![".git".to_string(), "*.png".to_string()])
            .files_with_matches(true);

        assert!(opts.ignore_case);
        assert!(opts.word_regexp);
        assert_eq!(opts.max_count, Some(10));
        assert_eq!(opts.before_context, 3);
        assert_eq!(opts.after_context, 3);
        assert_eq!(opts.glob, Some("*.rs".to_string()));
        assert_eq!(opts.ignore, vec![".git".to_string(), "*.png".to_string()]);
        assert!(opts.files_with_matches);
    }

    #[test]
    fn test_grep_options_separate_context() {
        let opts = GrepOptions::new().before_context(2).after_context(5);

        assert_eq!(opts.before_context, 2);
        assert_eq!(opts.after_context, 5);
    }

    // ==================== GrepMatch Tests ====================

    #[test]
    fn test_grep_match_equality() {
        let m1 = GrepMatch {
            path: "src/main.rs".to_string(),
            line_number: 10,
            content: "fn main()".to_string(),
            is_context: false,
        };
        let m2 = GrepMatch {
            path: "src/main.rs".to_string(),
            line_number: 10,
            content: "fn main()".to_string(),
            is_context: false,
        };
        assert_eq!(m1, m2);
    }

    #[test]
    fn test_grep_match_context_flag() {
        let match_line = GrepMatch {
            path: "test.rs".to_string(),
            line_number: 5,
            content: "match line".to_string(),
            is_context: false,
        };
        let context_line = GrepMatch {
            path: "test.rs".to_string(),
            line_number: 4,
            content: "context line".to_string(),
            is_context: true,
        };

        assert!(!match_line.is_context);
        assert!(context_line.is_context);
    }

    #[test]
    fn test_should_fallback_to_git_cli_on_timeout_error() {
        let timeout_err = anyhow::anyhow!("operation timed out while streaming");
        assert!(should_fallback_to_git_cli(&timeout_err));
    }

    #[test]
    fn test_should_not_fallback_to_git_cli_on_non_timeout_error() {
        let auth_err = anyhow::anyhow!("received HTTP status 401");
        assert!(!should_fallback_to_git_cli(&auth_err));
    }

    #[test]
    fn test_should_fallback_to_git_cli_on_mid_stream_connection_reset() {
        // h2 surfaces the reset as an opaque leaf, not a downcastable `io::Error`.
        let reset = anyhow::anyhow!("connection reset")
            .context("error reading a body from connection")
            .context("request or response body error")
            .context("An IO operation failed while streaming an entry")
            .context("Failed to consume the pack sent by the remote");
        assert!(should_fallback_to_git_cli(&reset));
    }

    #[test]
    fn test_should_fallback_to_git_cli_on_truncated_tls_stream() {
        let truncated = anyhow::anyhow!(
            "peer closed connection without sending TLS close_notify: \
             https://docs.rs/rustls/latest/rustls/manual/_03_howto/index.html#unexpected-eof"
        )
        .context("error reading a body from connection")
        .context("Failed to consume the pack sent by the remote");
        assert!(should_fallback_to_git_cli(&truncated));
    }

    #[test]
    fn test_should_not_fallback_to_git_cli_on_local_io_error() {
        let denied = anyhow::Error::new(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
            .context("failed to create cache");
        assert!(!should_fallback_to_git_cli(&denied));
    }

    #[test]
    fn clone_with_gix_fetches_only_branch_tip_without_tags() {
        let temp = tempfile::tempdir().unwrap();
        let (remote, tagged_sha) = create_remote_with_default_branch(&temp, "main");
        let worktree = temp.path().join("worktree");
        run_git(&["tag", "v0.1.0", &tagged_sha], Some(&worktree));
        run_git(
            &[
                "-c",
                "user.name=wit-test",
                "-c",
                "user.email=wit-test@example.com",
                "tag",
                "-a",
                "v0.1.0-annotated",
                "-m",
                "release",
                &tagged_sha,
            ],
            Some(&worktree),
        );
        let tip_sha = commit_and_push_file(&temp, "main", "tip\n");
        run_git(&["push", "origin", "--tags"], Some(&worktree));

        let cache_path = temp.path().join("cache").join("repo.git");
        let remote_url = format!("file://{}", remote.display());
        let repo = clone_with_gix(&remote_url, "main", &cache_path).unwrap();

        assert_eq!(repo.head_commit().unwrap().id().to_string(), tip_sha);
        let tags: Vec<String> = repo
            .references()
            .unwrap()
            .tags()
            .unwrap()
            .map(|reference| reference.unwrap().name().as_bstr().to_string())
            .collect();
        assert!(tags.is_empty(), "shallow cache fetched tags: {tags:?}");
        let tagged_id = gix::ObjectId::from_hex(tagged_sha.as_bytes()).unwrap();
        assert!(
            !repo.has_object(tagged_id),
            "shallow cache fetched history outside the branch tip"
        );
    }

    #[test]
    fn test_cache_has_head_commit_false_for_empty_bare_repo() {
        let temp = tempfile::tempdir().unwrap();
        let bare_repo = temp.path().join("empty.git");
        run_git(&["init", "--bare", bare_repo.to_str().unwrap()], None);

        let repo = gix::open(&bare_repo).unwrap();
        assert!(!repo.head_commit().is_ok());
    }

    #[test]
    fn test_cache_has_head_commit_true_for_repo_with_commit() {
        let temp = tempfile::tempdir().unwrap();
        let worktree = temp.path().join("worktree");
        let bare_repo = temp.path().join("with-commit.git");

        run_git(&["init", worktree.to_str().unwrap()], None);
        std::fs::write(worktree.join("README.md"), "hello").unwrap();
        run_git(&["add", "README.md"], Some(&worktree));
        run_git(
            &[
                "-c",
                "user.name=wit-test",
                "-c",
                "user.email=wit-test@example.com",
                "commit",
                "-m",
                "init",
            ],
            Some(&worktree),
        );
        run_git(
            &[
                "clone",
                "--bare",
                worktree.to_str().unwrap(),
                bare_repo.to_str().unwrap(),
            ],
            None,
        );

        let repo = gix::open(&bare_repo).unwrap();
        assert!(repo.head_commit().is_ok());
    }

    #[test]
    fn cache_branch_locks_same_branch_serializes_unrelated_branches_do_not() {
        let temp = tempfile::tempdir().unwrap();
        let main = CacheTarget::new("owner/repo", "main").unwrap();
        let feature = CacheTarget::new("owner/repo", "feature/x").unwrap();
        let other_repo = CacheTarget::new("owner/other", "main").unwrap();
        let first_lock = acquire_cache_lock(&main.lock_path(temp.path())).unwrap();

        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (acquired_tx, acquired_rx) = std::sync::mpsc::channel();
        let same_path = main.lock_path(temp.path());

        let handle = std::thread::spawn(move || {
            started_tx.send(()).unwrap();
            let _second_lock = acquire_cache_lock(&same_path).unwrap();
            acquired_tx.send(()).unwrap();
        });

        started_rx
            .recv_timeout(std::time::Duration::from_secs(1))
            .expect("worker thread did not start");
        assert!(
            acquired_rx
                .recv_timeout(std::time::Duration::from_millis(200))
                .is_err(),
            "second lock should block while first lock is held"
        );

        let _feature_lock = acquire_cache_lock(&feature.lock_path(temp.path())).unwrap();
        let _other_repo_lock = acquire_cache_lock(&other_repo.lock_path(temp.path())).unwrap();

        drop(first_lock);

        acquired_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("worker thread did not acquire lock after release");
        handle.join().unwrap();
    }

    #[test]
    fn operation_cache_lock_wait_stops_at_deadline() {
        let temp = tempfile::tempdir().unwrap();
        let target = CacheTarget::new("owner/repo", "main").unwrap();
        let lock_path = target.lock_path(temp.path());
        let _held = acquire_cache_lock(&lock_path).unwrap();
        let context = OperationContext::with_deadline(
            std::time::Instant::now() + std::time::Duration::from_millis(50),
        );
        let started = std::time::Instant::now();
        let error = match acquire_cache_lock_with_context(&context, &lock_path) {
            Ok(_) => panic!("contended operation lock should not be acquired"),
            Err(error) => error,
        };
        assert_eq!(error.to_string(), "operation deadline exceeded");
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
    }

    #[test]
    fn cancelled_cache_clone_removes_staging_and_preserves_published_cache() {
        let temp = tempfile::tempdir().unwrap();
        let cache_path = temp.path().join("repo.git");
        create_bare_repo_with_commit(&temp, &cache_path);
        let original_head = git_stdout(&["rev-parse", "HEAD"], Some(&cache_path));
        let context = OperationContext::with_deadline(
            std::time::Instant::now() - std::time::Duration::from_millis(1),
        );

        let error = refresh_repo_with_context(
            &context,
            temp.path().join("missing.git").to_str().unwrap(),
            "main",
            &"0".repeat(40),
            &cache_path,
        )
        .unwrap_err();

        assert_eq!(error.to_string(), "operation deadline exceeded");
        assert_eq!(
            git_stdout(&["rev-parse", "HEAD"], Some(&cache_path)),
            original_head
        );
        assert!(
            !temp
                .path()
                .join(format!("repo.git.{}.tmp", std::process::id()))
                .exists()
        );
    }

    #[test]
    fn cache_revalidation_lock_is_single_flight_and_separate_from_mutation_lock() {
        let temp = tempfile::tempdir().unwrap();
        let target = CacheTarget::new("owner/repo", "main").unwrap();
        let revalidation_path = target.revalidation_lock_path(temp.path());

        let first = try_acquire_cache_lock(&revalidation_path)
            .unwrap()
            .expect("first revalidation should acquire the lock");
        assert!(
            try_acquire_cache_lock(&revalidation_path)
                .unwrap()
                .is_none(),
            "a concurrent revalidation should skip instead of waiting"
        );

        let _mutation_lock = acquire_cache_lock(&target.lock_path(temp.path())).unwrap();
        drop(first);

        assert!(
            try_acquire_cache_lock(&revalidation_path)
                .unwrap()
                .is_some(),
            "the next revalidation should run after the first finishes"
        );
    }

    #[test]
    fn cache_try_lock_recognizes_os_file_lock_contention() {
        let temp = tempfile::tempdir().unwrap();
        let lock_path = temp.path().join(".cache.lock");
        let held_file = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .unwrap();
        held_file.lock_exclusive().unwrap();

        assert!(
            try_acquire_cache_lock(&lock_path).unwrap().is_none(),
            "OS file-lock contention should be reported as a skipped try-lock"
        );
        held_file.unlock().unwrap();
        drop(held_file);

        assert!(
            try_acquire_cache_lock(&lock_path).unwrap().is_some(),
            "a contended try-lock must release its in-process reservation"
        );
    }

    #[test]
    fn test_grep_repo_max_count_zero_returns_no_matches() {
        let temp = tempfile::tempdir().unwrap();
        let repo_dir = temp.path().join("repo");

        run_git(&["init", repo_dir.to_str().unwrap()], None);
        std::fs::write(repo_dir.join("README.md"), "Hello\nHello\n").unwrap();
        run_git(&["add", "README.md"], Some(&repo_dir));
        run_git(
            &[
                "-c",
                "user.name=wit-test",
                "-c",
                "user.email=wit-test@example.com",
                "commit",
                "-m",
                "init",
            ],
            Some(&repo_dir),
        );

        let repo = gix::open(&repo_dir).unwrap();
        let opts = GrepOptions::new().max_count(0);
        let result = grep_repo_with_options(&repo, "Hello", &opts).unwrap();

        if let GrepResult::Matches(matches) = result {
            assert!(
                matches.is_empty(),
                "max_count=0 should behave like ripgrep and return no matches"
            );
        } else {
            panic!("Expected Matches result");
        }
    }

    #[test]
    fn test_grep_repo_with_ignore_patterns_skips_ignored_files() {
        let temp = tempfile::tempdir().unwrap();
        let repo_dir = temp.path().join("repo");

        run_git(&["init", repo_dir.to_str().unwrap()], None);
        std::fs::create_dir_all(repo_dir.join(".hidden")).unwrap();
        std::fs::write(repo_dir.join("README.md"), "needle\n").unwrap();
        std::fs::write(repo_dir.join(".hidden").join("secret.txt"), "needle\n").unwrap();
        run_git(&["add", "."], Some(&repo_dir));
        run_git(
            &[
                "-c",
                "user.name=wit-test",
                "-c",
                "user.email=wit-test@example.com",
                "commit",
                "-m",
                "init",
            ],
            Some(&repo_dir),
        );

        let repo = gix::open(&repo_dir).unwrap();
        let opts = GrepOptions::new().ignore(vec![".hidden".to_string()]);
        let result = grep_repo_with_options(&repo, "needle", &opts).unwrap();

        if let GrepResult::Matches(matches) = result {
            assert_eq!(matches.len(), 1);
            assert_eq!(matches[0].path, "README.md");
        } else {
            panic!("Expected Matches result");
        }
    }

    #[test]
    fn test_read_file_with_ignore_blocks_explicit_path() {
        let temp = tempfile::tempdir().unwrap();
        let repo_dir = temp.path().join("repo");

        run_git(&["init", repo_dir.to_str().unwrap()], None);
        std::fs::write(repo_dir.join("allowed.txt"), "ok").unwrap();
        std::fs::write(repo_dir.join("blocked.txt"), "nope").unwrap();
        run_git(&["add", "."], Some(&repo_dir));
        run_git(
            &[
                "-c",
                "user.name=wit-test",
                "-c",
                "user.email=wit-test@example.com",
                "commit",
                "-m",
                "init",
            ],
            Some(&repo_dir),
        );

        let repo = gix::open(&repo_dir).unwrap();
        let allowed =
            read_file_with_ignore(&repo, "allowed.txt", &["blocked.txt".to_string()]).unwrap();
        assert_eq!(allowed, "ok");

        let err = read_file_with_ignore(&repo, "blocked.txt", &["blocked.txt".to_string()])
            .unwrap_err()
            .to_string();
        assert!(err.contains("excluded by --ignore"));
    }

    #[test]
    fn test_list_dir_with_ignore_hides_ignored_entries() {
        let temp = tempfile::tempdir().unwrap();
        let repo_dir = temp.path().join("repo");

        run_git(&["init", repo_dir.to_str().unwrap()], None);
        std::fs::create_dir_all(repo_dir.join("src")).unwrap();
        std::fs::create_dir_all(repo_dir.join("vendor")).unwrap();
        std::fs::write(repo_dir.join("src").join("main.rs"), "fn main() {}\n").unwrap();
        std::fs::write(repo_dir.join("vendor").join("lib.rs"), "pub fn x() {}\n").unwrap();
        run_git(&["add", "."], Some(&repo_dir));
        run_git(
            &[
                "-c",
                "user.name=wit-test",
                "-c",
                "user.email=wit-test@example.com",
                "commit",
                "-m",
                "init",
            ],
            Some(&repo_dir),
        );

        let repo = gix::open(&repo_dir).unwrap();
        let entries = list_dir_with_ignore(&repo, None, false, &["vendor".to_string()]).unwrap();
        let names: Vec<String> = entries.into_iter().map(|entry| entry.name).collect();
        assert!(names.contains(&"src".to_string()));
        assert!(!names.contains(&"vendor".to_string()));
    }

    // ==================== Integration Tests (require network) ====================
    // These are marked with #[ignore] and can be run with: cargo test -- --ignored

    #[tokio::test]
    #[ignore = "requires network access"]
    async fn test_grep_repo_basic() {
        let repo = cache_github_repo(
            "ratatui/ratatui",
            CacheBranchSelection::Default,
            CacheAcquisitionMode::ServeStaleAndRevalidate,
        )
        .await
        .unwrap();
        let result = grep_repo(&repo, "impl Widget").unwrap();

        if let GrepResult::Matches(matches) = result {
            assert!(!matches.is_empty(), "Should find 'impl Widget' in ratatui");
            assert!(matches.iter().any(|m| m.path.ends_with(".rs")));
        } else {
            panic!("Expected Matches result");
        }
    }

    #[tokio::test]
    #[ignore = "requires network access"]
    async fn test_grep_repo_ignore_case() {
        let repo = cache_github_repo(
            "ratatui/ratatui",
            CacheBranchSelection::Default,
            CacheAcquisitionMode::ServeStaleAndRevalidate,
        )
        .await
        .unwrap();
        let opts = GrepOptions::new().ignore_case(true);
        let result = grep_repo_with_options(&repo, "README", &opts).unwrap();

        if let GrepResult::Matches(matches) = result {
            // Should match "README" in various cases
            assert!(!matches.is_empty());
        } else {
            panic!("Expected Matches result");
        }
    }

    #[tokio::test]
    #[ignore = "requires network access"]
    async fn test_grep_repo_max_count() {
        let repo = cache_github_repo(
            "ratatui/ratatui",
            CacheBranchSelection::Default,
            CacheAcquisitionMode::ServeStaleAndRevalidate,
        )
        .await
        .unwrap();
        let opts = GrepOptions::new().max_count(5);
        let result = grep_repo_with_options(&repo, "fn", &opts).unwrap();

        if let GrepResult::Matches(matches) = result {
            let actual_matches: Vec<_> = matches.iter().filter(|m| !m.is_context).collect();
            assert!(actual_matches.len() <= 5, "Should respect max_count");
        } else {
            panic!("Expected Matches result");
        }
    }

    #[tokio::test]
    #[ignore = "requires network access"]
    async fn test_grep_repo_glob_filter() {
        let repo = cache_github_repo(
            "ratatui/ratatui",
            CacheBranchSelection::Default,
            CacheAcquisitionMode::ServeStaleAndRevalidate,
        )
        .await
        .unwrap();
        let opts = GrepOptions::new().glob(Some("*.toml".to_string()));
        let result = grep_repo_with_options(&repo, "version", &opts).unwrap();

        if let GrepResult::Matches(matches) = result {
            assert!(
                matches.iter().all(|m| m.path.ends_with(".toml")),
                "All matches should be in .toml files"
            );
        } else {
            panic!("Expected Matches result");
        }
    }

    #[tokio::test]
    #[ignore = "requires network access"]
    async fn test_grep_repo_files_with_matches() {
        let repo = cache_github_repo(
            "ratatui/ratatui",
            CacheBranchSelection::Default,
            CacheAcquisitionMode::ServeStaleAndRevalidate,
        )
        .await
        .unwrap();
        let opts = GrepOptions::new()
            .glob(Some("*.rs".to_string()))
            .files_with_matches(true);
        let result = grep_repo_with_options(&repo, "struct", &opts).unwrap();

        if let GrepResult::Files(files) = result {
            assert!(!files.is_empty());
            assert!(files.iter().all(|f| f.ends_with(".rs")));
        } else {
            panic!("Expected Files result");
        }
    }

    #[tokio::test]
    #[ignore = "requires network access"]
    async fn test_grep_repo_count() {
        let repo = cache_github_repo(
            "ratatui/ratatui",
            CacheBranchSelection::Default,
            CacheAcquisitionMode::ServeStaleAndRevalidate,
        )
        .await
        .unwrap();
        let opts = GrepOptions::new()
            .glob(Some("Cargo.toml".to_string()))
            .count(true);
        let result = grep_repo_with_options(&repo, "version", &opts).unwrap();

        if let GrepResult::Counts(counts) = result {
            assert!(!counts.is_empty());
            for (path, count) in &counts {
                assert!(path.ends_with("Cargo.toml"));
                assert!(*count > 0);
            }
        } else {
            panic!("Expected Counts result");
        }
    }

    #[tokio::test]
    #[ignore = "requires network access"]
    async fn test_head_basic() {
        let repo = cache_github_repo(
            "ratatui/ratatui",
            CacheBranchSelection::Default,
            CacheAcquisitionMode::ServeStaleAndRevalidate,
        )
        .await
        .unwrap();
        let result = head(&repo, "Cargo.toml", 5, false).unwrap();
        let lines: Vec<&str> = result.lines().collect();
        assert_eq!(lines.len(), 5, "head should return exactly 5 lines");
    }

    #[tokio::test]
    #[ignore = "requires network access"]
    async fn test_head_with_numbers() {
        let repo = cache_github_repo(
            "ratatui/ratatui",
            CacheBranchSelection::Default,
            CacheAcquisitionMode::ServeStaleAndRevalidate,
        )
        .await
        .unwrap();
        let result = head(&repo, "Cargo.toml", 3, true).unwrap();
        let lines: Vec<&str> = result.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(
            lines[0].trim().starts_with("1"),
            "First line should start with 1"
        );
        assert!(
            lines[1].trim().starts_with("2"),
            "Second line should start with 2"
        );
    }

    #[tokio::test]
    #[ignore = "requires network access"]
    async fn test_tail_basic() {
        let repo = cache_github_repo(
            "ratatui/ratatui",
            CacheBranchSelection::Default,
            CacheAcquisitionMode::ServeStaleAndRevalidate,
        )
        .await
        .unwrap();
        let result = tail(&repo, "Cargo.toml", 5, None, false).unwrap();
        let lines: Vec<&str> = result.lines().collect();
        assert_eq!(lines.len(), 5, "tail should return exactly 5 lines");
    }

    #[tokio::test]
    #[ignore = "requires network access"]
    async fn test_tail_from_line() {
        let repo = cache_github_repo(
            "ratatui/ratatui",
            CacheBranchSelection::Default,
            CacheAcquisitionMode::ServeStaleAndRevalidate,
        )
        .await
        .unwrap();
        // Get total lines first
        let full = read_file(&repo, "Cargo.toml").unwrap();
        let total_lines = full.lines().count();

        // tail from line 5 should give us (total - 4) lines
        let result = tail(&repo, "Cargo.toml", 0, Some(5), false).unwrap();
        let lines: Vec<&str> = result.lines().collect();
        assert_eq!(
            lines.len(),
            total_lines - 4,
            "tail +5 should skip first 4 lines"
        );
    }

    #[tokio::test]
    #[ignore = "requires network access"]
    async fn test_tail_with_numbers() {
        let repo = cache_github_repo(
            "ratatui/ratatui",
            CacheBranchSelection::Default,
            CacheAcquisitionMode::ServeStaleAndRevalidate,
        )
        .await
        .unwrap();
        let full = read_file(&repo, "Cargo.toml").unwrap();
        let total_lines = full.lines().count();

        let result = tail(&repo, "Cargo.toml", 3, None, true).unwrap();
        let lines: Vec<&str> = result.lines().collect();
        assert_eq!(lines.len(), 3);

        // Last line should have line number equal to total_lines
        let last_line_num: usize = lines[2].split_whitespace().next().unwrap().parse().unwrap();
        assert_eq!(last_line_num, total_lines);
    }

    // ==================== Cache Refresh Tests ====================

    #[tokio::test]
    #[ignore = "requires network access"]
    async fn test_cache_github_repo_uses_existing() {
        // First cache the repo
        let repo1 = cache_github_repo(
            "ratatui/ratatui",
            CacheBranchSelection::Default,
            CacheAcquisitionMode::ServeStaleAndRevalidate,
        )
        .await
        .unwrap();
        let path1 = repo1.path().to_path_buf();

        // Second call with refresh=false should reuse the cache
        let repo2 = cache_github_repo(
            "ratatui/ratatui",
            CacheBranchSelection::Default,
            CacheAcquisitionMode::ServeStaleAndRevalidate,
        )
        .await
        .unwrap();
        let path2 = repo2.path().to_path_buf();

        // Both should point to the same path (cache was reused)
        assert_eq!(path1, path2, "Cache should be reused when refresh=false");
    }

    #[tokio::test]
    #[ignore = "requires network access"]
    async fn test_cache_github_repo_refresh_replaces() {
        // First cache the repo
        let repo1 = cache_github_repo(
            "ratatui/ratatui",
            CacheBranchSelection::Default,
            CacheAcquisitionMode::ServeStaleAndRevalidate,
        )
        .await
        .unwrap();
        let path1 = repo1.path().to_path_buf();

        // Verify cache path exists
        assert!(
            path1.exists(),
            "Cache path should exist after initial clone"
        );

        // Second call with refresh=true should delete and re-clone
        let repo2 = cache_github_repo(
            "ratatui/ratatui",
            CacheBranchSelection::Default,
            CacheAcquisitionMode::ForceInvalidate,
        )
        .await
        .unwrap();
        let path2 = repo2.path().to_path_buf();

        // Paths should be the same location, but cache was refreshed
        assert_eq!(path1, path2, "Cache path should be the same location");
        // Verify the repo is valid (refresh succeeded)
        assert!(path2.exists(), "Refreshed cache should exist");

        // Try to read a file to confirm the repo is functional
        let result = read_file(&repo2, "Cargo.toml");
        assert!(
            result.is_ok(),
            "Should be able to read file from refreshed cache"
        );
    }

    // ==================== list_dir Tests ====================

    #[tokio::test]
    #[ignore = "requires network access"]
    async fn test_list_dir_root() {
        let repo = cache_github_repo(
            "ratatui/ratatui",
            CacheBranchSelection::Default,
            CacheAcquisitionMode::ServeStaleAndRevalidate,
        )
        .await
        .unwrap();
        let entries = list_dir(&repo, None, false).unwrap();
        assert!(!entries.is_empty(), "Root should have entries");

        // Should have both dirs and files
        let has_dirs = entries.iter().any(|e| e.is_dir);
        let has_files = entries.iter().any(|e| !e.is_dir);
        assert!(has_dirs, "Root should contain directories");
        assert!(has_files, "Root should contain files");

        // Directories should come before files
        let first_file_idx = entries.iter().position(|e| !e.is_dir);
        let last_dir_idx = entries.iter().rposition(|e| e.is_dir);
        if let (Some(first_file), Some(last_dir)) = (first_file_idx, last_dir_idx) {
            assert!(
                last_dir < first_file,
                "Directories should be listed before files"
            );
        }
    }

    #[tokio::test]
    #[ignore = "requires network access"]
    async fn test_list_dir_subdir() {
        let repo = cache_github_repo(
            "ratatui/ratatui",
            CacheBranchSelection::Default,
            CacheAcquisitionMode::ServeStaleAndRevalidate,
        )
        .await
        .unwrap();
        let entries = list_dir(&repo, Some("ratatui/src"), false).unwrap();
        assert!(!entries.is_empty(), "ratatui/src/ should have entries");

        // All entries should be immediate children (no slashes in names)
        for entry in &entries {
            assert!(
                !entry.name.contains('/'),
                "Entry '{}' should not contain slashes",
                entry.name
            );
        }
    }

    #[tokio::test]
    #[ignore = "requires network access"]
    async fn test_list_dir_long() {
        let repo = cache_github_repo(
            "ratatui/ratatui",
            CacheBranchSelection::Default,
            CacheAcquisitionMode::ServeStaleAndRevalidate,
        )
        .await
        .unwrap();
        let entries = list_dir(&repo, Some("ratatui/src"), true).unwrap();
        assert!(!entries.is_empty());

        // Files should have size and line info populated
        for entry in entries.iter().filter(|e| !e.is_dir && !e.is_binary) {
            assert!(
                entry.size_bytes.is_some(),
                "File '{}' should have size_bytes in long mode",
                entry.name
            );
            assert!(
                entry.lines.is_some(),
                "File '{}' should have line count in long mode",
                entry.name
            );
        }

        // Directories should have None for size/lines
        for entry in entries.iter().filter(|e| e.is_dir) {
            assert!(
                entry.size_bytes.is_none(),
                "Dir '{}' should not have size_bytes",
                entry.name
            );
            assert!(
                entry.lines.is_none(),
                "Dir '{}' should not have line count",
                entry.name
            );
        }
    }

    #[tokio::test]
    #[ignore = "requires network access"]
    async fn test_list_dir_nonexistent() {
        let repo = cache_github_repo(
            "ratatui/ratatui",
            CacheBranchSelection::Default,
            CacheAcquisitionMode::ServeStaleAndRevalidate,
        )
        .await
        .unwrap();
        let entries = list_dir(&repo, Some("nonexistent_dir_xyz"), false).unwrap();
        assert!(
            entries.is_empty(),
            "Nonexistent directory should return empty vec"
        );
    }

    #[tokio::test]
    #[ignore = "requires network access"]
    async fn test_list_dir_file_path() {
        let repo = cache_github_repo(
            "ratatui/ratatui",
            CacheBranchSelection::Default,
            CacheAcquisitionMode::ServeStaleAndRevalidate,
        )
        .await
        .unwrap();
        let entries = list_dir(&repo, Some("Cargo.toml"), false).unwrap();
        // Cargo.toml is a file, not a directory, so nothing is "under" it
        assert!(
            entries.is_empty(),
            "File path should return empty vec (not a directory)"
        );
    }
}
