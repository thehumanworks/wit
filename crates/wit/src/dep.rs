//! CLI adapter for following a lockfile pin with an optional read.
use super::{Memory, execute, resolve_repo, session};
use anyhow::Result;
use wit_snapshot::MemoryBackend;

#[derive(clap::Args)]
pub(super) struct Options {
    /// Package name or import path. Append @VERSION to pick an exact version.
    import: String,
    /// Public GitHub repository that uses the dependency
    #[arg(value_name = "OWNER/REPO", required_unless_present = "repo")]
    positional: Option<String>,
    /// Alternative to the positional repository
    #[arg(short = 'r', long)]
    repo: Option<String>,
    /// Branch, tag or commit of the consuming repository
    #[arg(long = "ref", visible_alias = "branch")]
    reference: Option<String>,
    /// Importing file, manifest, directory, Cargo.lock or package-lock.json
    #[arg(long, value_name = "PATH")]
    from: Option<String>,
    /// Run one session read against the pinned dependency, using repository-relative paths
    #[arg(last = true, value_name = "COMMAND")]
    read: Vec<String>,
}

pub(super) async fn run(options: Options, ignore: Vec<String>) -> Result<()> {
    let repo = resolve_repo(options.repo, options.positional)?;
    let backend = MemoryBackend::from_env()?;
    let locked = wit::dependency::lookup(
        &backend,
        &repo,
        options.reference.as_deref(),
        &options.import,
        options.from.as_deref(),
    )
    .await?;
    if options.read.is_empty() {
        let pin = locked.open(&backend).await?;
        eprintln!("{}", locked.evidence);
        println!(
            "{}",
            wit_contracts::refs::snapshot_id(&pin.provenance().repo, &pin.provenance().commit_sha)
        );
        return Ok(());
    }
    // The read itself checks the target commit, avoiding a second open.
    let (cli, argv) = session::parse(options.read, &locked.repo, &locked.revision, &ignore)?;
    execute(
        cli,
        argv,
        &Memory::Dependency {
            backend,
            locked: Box::new(locked),
        },
    )
    .await
}
