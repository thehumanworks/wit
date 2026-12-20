//! Resolve a package from the consumer's lockfile, then open only the
//! exact upstream GitHub commit. No package manager or checkout is run.
mod cargo;
mod npm;
mod registry;

use anyhow::{Context, Result, bail, ensure};
use cargo::Consumer;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use wit_contracts::{navigation, refs};
use wit_snapshot::{
    EntryKind, MemoryBackend, MemoryPin, MemorySnapshot, RepoSnapshot, ReqwestGitHubClient,
    split_owner_repo,
};

const MAX_LOCKS: usize = 8;
type Backend = MemoryBackend<ReqwestGitHubClient>;
type Pin = MemoryPin<ReqwestGitHubClient>;
type Index = MemorySnapshot<ReqwestGitHubClient>;

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Evidence {
    /// Immutable consumer snapshot where the lockfile was read.
    pub consumer: String,
    pub lockfile: String,
    pub line: usize,
    pub package: String,
    pub version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manifest: Option<String>,
    /// Package directory in the upstream repository, if recorded by the publisher.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_root: Option<String>,
}

impl std::fmt::Display for Evidence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}:{}:{} {}@{}",
            self.consumer, self.lockfile, self.line, self.package, self.version
        )?;
        if let Some(path) = &self.manifest {
            write!(f, " via {path}")?;
        }
        if let Some(path) = &self.source_root {
            write!(f, " root={path}")?;
        }
        Ok(())
    }
}

/// A lockfile claim is only usable after checking the upstream commit.
pub struct LockedDependency {
    pub repo: String,
    pub revision: String,
    pub evidence: Evidence,
    clean: bool,
}

impl LockedDependency {
    pub fn verify(&self, pin: &wit_snapshot::SnapshotProvenance) -> Result<()> {
        ensure!(
            pin.repo == self.repo
                && navigation::dependency_pin(
                    self.clean,
                    self.revision.as_bytes(),
                    pin.commit_sha.as_bytes()
                ),
            "dependency source differs from the locked revision"
        );
        Ok(())
    }

    pub async fn open(&self, backend: &Backend) -> Result<Pin> {
        let snapshot = backend
            .pin(&self.repo, Some(&self.revision))
            .await
            .with_context(|| {
                format!(
                    "could not verify {}@{} from {}:{}",
                    self.repo, self.revision, self.evidence.lockfile, self.evidence.line
                )
            })?;
        self.verify(snapshot.provenance())?;
        Ok(snapshot)
    }
}

const CARGO: &str = "Cargo.lock";
const LOCKS: [&str; 2] = [CARGO, npm::LOCK];

struct Query {
    manager: Option<&'static str>,
    name: String,
    version: String,
}

fn valid_name(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

impl Query {
    fn parse(import: &str) -> Result<Self> {
        let (module, version) = import
            .rsplit_once('@')
            .filter(|(m, _)| !m.is_empty())
            .unwrap_or((import, ""));
        let (name, manager) = if module.contains("::") {
            ensure!(
                module.len() <= 1024 && module.split("::").all(valid_name),
                "expected a Rust import path"
            );
            (module.split("::").next().unwrap(), Some(CARGO))
        } else if valid_name(module) {
            (module, None)
        } else {
            (
                npm::module_name(module)
                    .context("expected a Cargo or npm package name or import path")?,
                Some(npm::LOCK),
            )
        };
        if module != import {
            ensure!(
                version.len() <= 128 && semver::Version::parse(version).is_ok(),
                "use an exact version such as rand@0.9.3"
            );
        }
        Ok(Self {
            name: name.into(),
            version: version.into(),
            manager,
        })
    }

    fn accepts(&self, path: &str) -> bool {
        path.rsplit('/')
            .next()
            .is_some_and(|name| LOCKS.contains(&name) && self.manager.is_none_or(|m| m == name))
    }
}

#[derive(Debug)]
struct Candidate {
    package: String,
    version: String,
    lockfile: String,
    line: usize,
    source: String,
    checksum: Option<String>,
}

struct Target {
    repo: String,
    revision: String,
    root: Option<String>,
    clean: bool,
}

fn github_repo(url: &str) -> Result<String> {
    let repo = [
        "https://github.com/",
        "ssh://git@github.com/",
        "git://github.com/",
    ]
    .iter()
    .find_map(|base| url.strip_prefix(base))
    .context("dependency source is not a supported GitHub URL")?;
    let repo = repo.strip_suffix('/').unwrap_or(repo);
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    ensure!(
        repo.len() <= 256 && split_owner_repo(repo).is_ok(),
        "invalid GitHub dependency repository"
    );
    Ok(repo.into())
}

fn git(source: &str) -> Result<Target> {
    let (url, revision) = source
        .split_once('#')
        .context("dependency has no locked Git revision")?;
    // A branch, tag or rev query is the requested constraint. Only the
    // fragment identifies what Cargo actually resolved.
    let url = url.split_once('?').map_or(url, |(url, _)| url);
    ensure!(
        refs::full_sha(revision.as_bytes()),
        "dependency needs a full locked Git commit"
    );
    Ok(Target {
        repo: github_repo(url)?,
        revision: revision.into(),
        root: None,
        clean: true,
    })
}

fn choose(query: &Query, mut candidates: Vec<Candidate>) -> Result<Candidate> {
    let versions: Vec<_> = candidates.iter().map(|c| c.version.as_str()).collect();
    if let Some(i) = navigation::locked_row(&versions, &query.version) {
        return Ok(candidates.swap_remove(i));
    }
    ensure!(
        !candidates.is_empty(),
        "no locked dependency for {} in this scope",
        query.name
    );
    let choices = candidates
        .iter()
        .take(6)
        .map(|c| format!("{}@{} ({}:{})", c.package, c.version, c.lockfile, c.line))
        .collect::<Vec<_>>()
        .join(", ");
    let more = if candidates.len() > 6 { ", …" } else { "" };
    let why = if !query.version.is_empty() && !versions.contains(&query.version.as_str()) {
        "version not locked"
    } else {
        "ambiguous dependency"
    };
    bail!("{why}: {choices}{more}. Specify the importing file with --from or an exact name@version")
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_owned()
    } else {
        format!("{dir}/{name}")
    }
}

fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

fn valid_path(path: &str) -> bool {
    path.len() <= 1024
        && path.split('/').count() <= 32
        && !path.split('/').any(|s| matches!(s, "" | "." | ".."))
        && !path.contains('\\')
        && !path.chars().any(char::is_control)
}

struct Scope {
    lock: String,
    manifest: Option<String>,
    workspace: Option<String>,
    importer: Option<String>,
}

/// Resolve only ancestor locks. A source path disambiguates an npm
/// workspace by directory or a Rust package by its Cargo manifest.
async fn scope(pin: &Pin, query: &Query, path: &str) -> Result<Scope> {
    let kind = match path.rsplit('/').next().unwrap_or_default() {
        "Cargo.toml" => Some(CARGO),
        "package.json" => Some(npm::LOCK),
        name => match name.rsplit_once('.').map(|(_, ext)| ext) {
            Some("rs") => Some(CARGO),
            Some("ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "mts" | "cts") => Some(npm::LOCK),
            _ => None,
        },
    };
    let base = if kind.is_some() { parent(path) } else { path };
    let mut dir = base;
    let mut manifest = None;
    loop {
        let index = pin.listing(dir, 1, usize::MAX).await?;
        let exists = |p: &str| index.entry(p).is_some_and(|e| e.kind == EntryKind::File);
        if kind.is_some() && dir == base {
            ensure!(exists(path), "importing file not found: {path}");
        }
        let toml = join(dir, "Cargo.toml");
        if manifest.is_none() && exists(&toml) {
            manifest = Some(toml.clone());
        }
        let mut locks = LOCKS
            .iter()
            .filter(|&&name| kind.is_none_or(|k| k == name) && query.accepts(name))
            .map(|name| join(dir, name))
            .filter(|p| exists(p));
        if let Some(lock) = locks.next() {
            ensure!(
                locks.next().is_none(),
                "multiple lockfiles here. Specify an importing file or lockfile"
            );
            if lock.ends_with(npm::LOCK) {
                return Ok(Scope {
                    lock,
                    manifest: None,
                    workspace: None,
                    importer: Some(base.into()),
                });
            }
            ensure!(
                kind.is_none() || manifest.is_some(),
                "no Cargo.toml for {path}"
            );
            let workspace = (exists(&toml) && manifest.as_ref() != Some(&toml)).then_some(toml);
            return Ok(Scope {
                lock,
                manifest,
                workspace,
                importer: None,
            });
        }
        ensure!(
            !dir.is_empty(),
            "no matching Cargo.lock or package-lock.json above {path}"
        );
        dir = parent(dir);
    }
}

async fn prefetch(index: &Index, paths: &[String]) -> Result<()> {
    let entries = paths
        .iter()
        .filter_map(|path| index.entry(path))
        .collect::<Vec<_>>();
    index.prefetch_files(&entries).await?;
    Ok(())
}

async fn read_candidates(
    index: &Index,
    query: &Query,
    paths: &[String],
    consumer: Option<&Consumer>,
    importer: Option<&str>,
) -> Result<Candidate> {
    let mut rows = Vec::new();
    for path in paths {
        ensure!(valid_path(path), "unsupported lockfile path");
        let text = index
            .read(path)
            .await
            .with_context(|| format!("cannot read {path} at the pinned consumer commit"))?
            .text;
        let selected = if path.ends_with(npm::LOCK) {
            npm::candidates(query, path, &text, importer)
        } else {
            cargo::candidates(query, path, &text, consumer)
        };
        rows.extend(selected.with_context(|| format!("cannot resolve {} in {path}", query.name))?);
    }
    choose(query, rows)
}

async fn locate(
    backend: &Backend,
    repo: &str,
    reference: Option<&str>,
    query: &Query,
    from: Option<&str>,
) -> Result<(String, Candidate, Option<String>)> {
    if let Some(path) = from {
        ensure!(
            valid_path(path),
            "--from expects a repository-relative source file, manifest, directory or lockfile"
        );
        if query.accepts(path) {
            let paths = [path.to_owned()];
            let index = backend.open_paths(repo, reference, &paths).await?;
            let row = read_candidates(&index, query, &paths, None, None).await?;
            return Ok((index.provenance().commit_sha.clone(), row, None));
        }
    }
    let pin = backend.pin(repo, reference).await?;
    let commit = pin.provenance().commit_sha.clone();
    if let Some(path) = from {
        let Scope {
            lock,
            manifest,
            workspace,
            importer,
        } = scope(&pin, query, path).await?;
        let mut paths = vec![lock];
        paths.extend(manifest.iter().chain(workspace.iter()).cloned());
        let index = pin.index(&paths).await?;
        prefetch(&index, &paths).await?;
        let consumer = if let Some(manifest) = &manifest {
            let text = index.read(manifest).await?.text;
            let shared = match workspace {
                Some(path) => Some(index.read(&path).await?.text),
                None => None,
            };
            Some(Consumer::parse(
                &query.name,
                manifest,
                &text,
                shared.as_deref(),
            )?)
        } else {
            None
        };
        let row = read_candidates(
            &index,
            query,
            &paths[..1],
            consumer.as_ref(),
            importer.as_deref(),
        )
        .await?;
        return Ok((commit, row, consumer.map(|c| c.manifest)));
    }
    let root = pin.listing("", 1, usize::MAX).await?;
    let root_locks: Vec<String> = LOCKS
        .into_iter()
        .filter(|name| query.accepts(name) && root.entry(name).is_some())
        .map(String::from)
        .collect();
    let (index, paths) = if !root_locks.is_empty() {
        (root, root_locks)
    } else {
        // Monorepos can contain independent workspaces. Never choose the
        // first match, or ignore the remainder of a clipped candidate set.
        let index = pin
            .index(&[])
            .await
            .context("specify a lockfile with --from to avoid a whole-repository lookup")?;
        let paths = index
            .walk_entries()
            .into_iter()
            .filter(|e| e.kind == EntryKind::File && query.accepts(&e.path))
            .map(|e| e.path)
            .collect::<Vec<_>>();
        ensure!(
            !paths.is_empty(),
            "no matching Cargo.lock or package-lock.json at this commit"
        );
        ensure!(
            paths.len() <= MAX_LOCKS,
            "{} lockfiles found. Specify a lockfile with --from",
            paths.len()
        );
        prefetch(&index, &paths).await?;
        (index, paths)
    };
    Ok((
        commit,
        read_candidates(&index, query, &paths, None, None).await?,
        None,
    ))
}

/// Look up the locked source via the same credential boundary as other
/// public reads. Do not use an enterprise credential on a GitHub.com URL.
pub async fn lookup(
    backend: &Backend,
    repo: &str,
    reference: Option<&str>,
    import: &str,
    from: Option<&str>,
) -> Result<LockedDependency> {
    ensure!(
        wit_snapshot::auth::hostname()? == "github.com",
        "dependency lookup requires github.com"
    );
    let query = Query::parse(import)?;
    let (commit, row, manifest) = locate(backend, repo, reference, &query, from).await?;
    ensure!(refs::full_sha(commit.as_bytes()), "missing consumer commit");
    let target = match row.source.as_str() {
        source if source.starts_with("git+") => git(&source[4..])?,
        _ if row.lockfile.ends_with(npm::LOCK) => npm::release(&row).await?,
        "registry+https://github.com/rust-lang/crates.io-index"
        | "sparse+https://index.crates.io/" => registry::download(&row).await?,
        "" => bail!(
            "{} is local to {repo}@{commit} ({}:{})",
            row.package,
            row.lockfile,
            row.line
        ),
        _ => bail!(
            "{}:{} uses an unsupported package source",
            row.lockfile,
            row.line
        ),
    };
    ensure!(
        target.clean,
        "crate was published from a dirty checkout. Cannot attribute it to a single commit"
    );
    ensure!(
        refs::full_sha(target.revision.as_bytes()),
        "no full Git revision in the published package"
    );
    Ok(LockedDependency {
        repo: target.repo,
        revision: target.revision,
        clean: target.clean,
        evidence: Evidence {
            consumer: refs::snapshot_id(repo, &commit),
            lockfile: row.lockfile,
            line: row.line,
            package: row.package,
            version: row.version,
            manifest,
            source_root: target.root,
        },
    })
}
#[cfg(test)]
mod tests;
