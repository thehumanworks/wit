//! A finite, stdin-driven investigation. The same command handlers serve
//! ordinary invocations and session reads. The only shared state is a pinned
//! commit and its bounded directory and blob caches, dropped on EOF.
use super::{Commands, WitCli, cli_command, execute};
use anyhow::{Context, Result, ensure};
use clap::FromArgMatches;
use std::io::{BufRead, Read, Write};
use std::sync::Arc;
use wit_snapshot::{MemoryBackend, MemoryPin, MemorySnapshot, RepoSnapshot, ReqwestGitHubClient};

pub(super) type Snapshot = Arc<MemorySnapshot<ReqwestGitHubClient>>;

pub(super) enum Memory {
    Once,
    Pinned(Arc<MemoryPin<ReqwestGitHubClient>>),
    Dependency {
        backend: MemoryBackend<ReqwestGitHubClient>,
        locked: Box<wit::dependency::LockedDependency>,
    },
}

impl Memory {
    fn bound(
        &self,
        repo: &str,
        reference: Option<&str>,
    ) -> Result<Option<&Arc<MemoryPin<ReqwestGitHubClient>>>> {
        let (bound, commit, pin) = match self {
            Self::Once => return Ok(None),
            Self::Pinned(pin) => {
                let p = pin.provenance();
                (&p.repo, &p.commit_sha, Some(pin))
            }
            Self::Dependency { locked, .. } => (&locked.repo, &locked.revision, None),
        };
        ensure!(
            wit_contracts::navigation::session_read(
                repo,
                bound,
                reference.unwrap_or_default().as_bytes(),
                commit.as_bytes(),
            ),
            "command does not match the session repository and commit"
        );
        Ok(pin)
    }

    fn backend(&self) -> Result<MemoryBackend<ReqwestGitHubClient>> {
        match self {
            Self::Dependency { backend, .. } => Ok(backend.clone()),
            _ => Ok(MemoryBackend::from_env()?),
        }
    }

    fn verify(&self, provenance: &wit_snapshot::SnapshotProvenance) -> Result<()> {
        if let Self::Dependency { locked, .. } = self {
            locked.verify(provenance)?;
            eprintln!("{} -> {}@{}", locked.evidence, locked.repo, locked.revision);
        } else {
            super::print_memory_provenance(provenance);
        }
        Ok(())
    }

    pub(super) async fn browser(
        &self,
        repo: &str,
        reference: Option<&str>,
        path: &str,
    ) -> Result<Arc<MemoryPin<ReqwestGitHubClient>>> {
        if let Some(pin) = self.bound(repo, reference)? {
            return Ok(pin.clone());
        }
        let pin = self.backend()?.pin_at(repo, reference, path).await?;
        self.verify(pin.provenance())?;
        Ok(Arc::new(pin))
    }

    pub(super) async fn open(
        &self,
        repo: &str,
        reference: Option<&str>,
        paths: &[String],
        index_only: bool,
    ) -> Result<Snapshot> {
        if let Some(pin) = self.bound(repo, reference)? {
            return Ok(pin.index(paths).await?);
        }
        let backend = self.backend()?;
        let snapshot = if index_only {
            backend.open_index(repo, reference, paths).await?
        } else {
            backend.open_paths(repo, reference, paths).await?
        };
        self.verify(snapshot.provenance())?;
        Ok(Arc::new(snapshot))
    }
}

#[derive(clap::Args)]
pub(super) struct Options {
    /// Public repository in owner/repo format
    repo: String,
    /// Branch, tag or full commit to resolve once
    #[arg(long = "ref", visible_alias = "branch")]
    reference: Option<String>,
    /// Restrict the index to a directory. Paths stay repository-relative.
    #[arg(long, value_name = "DIR")]
    scope: Option<String>,
}

const MAX_COMMAND: u64 = 64 * 1024;

pub(super) async fn run(options: Options, ignore: Vec<String>) -> Result<()> {
    let backend = MemoryBackend::from_env()?;
    let scope = options
        .scope
        .as_deref()
        .filter(|dir| !matches!(dir.trim(), "." | "./" | "/"))
        .map(wit_snapshot::normalize_repo_path);
    if let Some(dir) = &scope {
        ensure!(
            !dir.split('/').any(|p| matches!(p, "" | "." | "..")),
            "invalid session directory"
        );
    }
    let snapshot = if let Some(dir) = &scope {
        let mut index = backend
            .open_index(
                &options.repo,
                options.reference.as_deref(),
                scope.as_slice(),
            )
            .await?;
        index.restrict_to_directory(dir)?;
        MemoryPin::from_snapshot(index)
    } else {
        backend
            .pin(&options.repo, options.reference.as_deref())
            .await?
    };
    let pin = snapshot.provenance();
    let commit = pin.commit_sha.clone();
    ensure!(
        wit_contracts::refs::full_sha(commit.as_bytes()),
        "session requires a full commit ID"
    );
    eprintln!(
        "session: repo={} commit={} scope={}",
        options.repo,
        commit,
        scope.as_deref().unwrap_or(".")
    );
    run_commands(
        std::io::stdin().lock(),
        &options.repo,
        &commit,
        &ignore,
        Memory::Pinned(Arc::new(snapshot)),
    )
    .await
}

async fn run_commands(
    mut input: impl BufRead,
    repo: &str,
    commit: &str,
    ignore: &[String],
    memory: Memory,
) -> Result<()> {
    for line_no in 1usize.. {
        let mut line = String::new();
        let bytes = input.by_ref().take(MAX_COMMAND + 1).read_line(&mut line)?;
        if bytes == 0 {
            break;
        }
        ensure!(
            bytes as u64 <= MAX_COMMAND,
            "session line {line_no} exceeds 64 KiB"
        );
        let words = shell_words::split(&line).with_context(|| format!("session line {line_no}"))?;
        if words.is_empty() {
            continue;
        }
        let (cli, argv) = parse(words, repo, commit, ignore)
            .with_context(|| format!("session line {line_no}"))?;
        execute(cli, argv, &memory)
            .await
            .with_context(|| format!("session line {line_no}"))?;
        std::io::stdout().flush()?;
        eprintln!("session: done {line_no} @{}", &commit[..12]);
    }
    Ok(())
}

/// Only accept the read-only shell vocabulary. This parses quotes but never
/// expands variables, invokes a shell or evaluates command substitutions.
pub(super) fn parse(
    mut words: Vec<String>,
    repo: &str,
    commit: &str,
    ignore: &[String],
) -> Result<(WitCli, Vec<String>)> {
    if words.first().is_some_and(|s| s == "wit") {
        words.remove(0);
    }
    let insert = match words.first().map(String::as_str) {
        Some("ast") if words.len() >= 2 => 2,
        Some("rg" | "grep" | "cat" | "head" | "tail" | "ls" | "tree" | "t" | "sed") => 1,
        _ => anyhow::bail!("expected rg, cat, head, tail, ls, tree, sed or ast"),
    };
    words.splice(
        insert..insert,
        [
            "--repo".to_owned(),
            repo.to_owned(),
            "--backend=memory".to_owned(),
            format!("--ref={commit}"),
        ],
    );
    words.insert(0, "wit".into());
    let matches = cli_command().try_get_matches_from(&words)?;
    let mut args = &matches;
    while let Some((_, nested)) = args.subcommand() {
        args = nested;
    }
    ensure!(
        !args.get_flag("refresh_cache"),
        "start a new session to refresh"
    );
    let mut cli = WitCli::from_arg_matches(&matches)?;
    ensure!(
        cli.hostname.is_none(),
        "set --hostname when opening the session"
    );
    if let Commands::Sed { files, .. } = &cli.command {
        ensure!(files.is_empty(), "session sed does not read local scripts");
    }
    cli.ignore.extend_from_slice(ignore);
    Ok((cli, words))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};

    const PIN: &str = "0123456789abcdef0123456789abcdef01234567";
    const REPO: &str = "owner/repo";

    #[test]
    fn lines_cannot_switch_backend_repo_or_pin() {
        for line in [
            "session other/repo",
            "dep other other/repo",
            "cache owner/repo",
            "search foo",
            "skill install",
            "cat -r other/repo file",
            "rg --ref main pattern",
            "ls --branch=side",
            "head --backend disk file",
            "tree --refresh-cache",
            "cat --hostname host file",
            "sed -f ./script file",
            "ast symbols --repo=other/repo",
            "wit",
            "ast",
        ] {
            assert!(
                parse(shell_words::split(line).unwrap(), REPO, PIN, &[]).is_err(),
                "{line}"
            );
        }
    }

    #[tokio::test]
    async fn scoped_commands_read_one_tree_and_download_the_blob_once() {
        let server = MockServer::start().await;
        let file = "def answer():\n    return 42\n";
        for (suffix, body) in [
            ("", json!({"private":false,"default_branch":"main"})),
            (
                "/commits/main",
                json!({"sha":PIN,"commit":{"tree":{"sha":"tree"}}}),
            ),
            (
                "/git/trees/tree",
                json!({"tree":[
                    {"type":"tree","path":"src","sha":"src"},
                    {"type":"blob","path":"src/demo.py","sha":"source","size":file.len()},
                    {"type":"blob","path":"outside.py","sha":"other","size":10}
                ]}),
            ),
            (
                "/git/blobs/source",
                json!({"encoding":"utf-8","content":file,"size":file.len()}),
            ),
        ] {
            Mock::given(path(format!("/repos/{REPO}{suffix}")))
                .respond_with(ResponseTemplate::new(200).set_body_json(body))
                .expect(5)
                .mount(&server)
                .await;
        }
        let client = ReqwestGitHubClient::new(server.uri(), None).unwrap();
        let backend = MemoryBackend::new(client, Default::default());
        // Replay the same four reads with a fresh index each time, then
        // check real HTTP request counts against a single scoped session.
        let lines = [
            "rg 'return 42' src",
            "wit cat src/demo.py",
            "cat --ranges src/demo.py:1-2",
            "ast symbols src",
        ];
        let transfers = || async {
            let calls = server.received_requests().await.unwrap();
            let bodies = calls
                .iter()
                .filter(|r| r.url.path().ends_with("/blobs/source"))
                .count();
            (calls.len(), bodies * file.len())
        };
        for command in lines {
            let fresh = backend.open_index(REPO, Some("main"), &[]).await.unwrap();
            run_commands(
                command.as_bytes(),
                REPO,
                PIN,
                &[],
                Memory::Pinned(Arc::new(MemoryPin::from_snapshot(fresh))),
            )
            .await
            .unwrap();
        }
        assert_eq!(transfers().await, (16, 4 * file.len()));
        let mut snapshot = backend.open_index(REPO, Some("main"), &[]).await.unwrap();
        assert!(snapshot.restrict_to_directory("src/demo.py").is_err());
        assert!(snapshot.restrict_to_directory("absent").is_err());
        snapshot.restrict_to_directory("src").unwrap();
        assert!(snapshot.entry("outside.py").is_none());
        let snap = Arc::new(MemoryPin::from_snapshot(snapshot));
        let run = |input: &str| {
            let input = std::io::Cursor::new(input.as_bytes().to_owned());
            run_commands(input, REPO, PIN, &[], Memory::Pinned(snap.clone()))
        };
        run(&lines.join("\n")).await.unwrap();
        assert_eq!(transfers().await, (20, 5 * file.len()));
        run("\n# session\nhead src/demo.py\ntail src/demo.py\nls src\ntree src\nsed -n '2p' src/demo.py\n").await.unwrap();
        assert_eq!(
            snap.index(&[])
                .await
                .unwrap()
                .read("src/demo.py")
                .await
                .unwrap()
                .text,
            file
        );
        for input in [
            "cat outside.py",
            "cat --traceback",
            "cat --ignore src src/demo.py",
            "sed '1p' src/demo.py --backend disk",
            "sed '1p' src/demo.py --ref other",
            "sed 'r local' src/demo.py",
            "cat 'unterminated",
            "cat src/demo.py\ncache owner/repo\ncat outside.py",
        ] {
            assert!(run(input).await.is_err(), "{input}");
        }
        for (repo, pin) in [(REPO, "main"), ("other/repo", PIN)] {
            assert!(
                Memory::Pinned(snap.clone())
                    .open(repo, Some(pin), &[], false)
                    .await
                    .is_err()
            );
        }
        assert!(run(&" ".repeat(65537)).await.is_err());
        server.verify().await;
    }
}
