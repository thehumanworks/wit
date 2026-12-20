//! crates.io records the publishing commit in the crate archive. Read two
//! metadata files after checking the lockfile digest. Never extract or run it.
use super::{Candidate, Target, github_repo, valid_path};
use anyhow::{Context, Result, ensure};
use flate2::read::GzDecoder;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{io::Read, time::Duration};

const MAX_DOWNLOAD: usize = 8 * 1024 * 1024;
const MAX_EXPANDED: u64 = 32 * 1024 * 1024;
const MAX_METADATA: u64 = 256 * 1024;

#[derive(Deserialize)]
struct Vcs {
    git: Revision,
    #[serde(default)]
    path_in_vcs: Option<String>,
}

#[derive(Deserialize)]
struct Revision {
    sha1: String,
    #[serde(default)]
    dirty: bool,
}

pub(super) async fn download(row: &Candidate) -> Result<Target> {
    let checksum = row
        .checksum
        .as_deref()
        .filter(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit()))
        .context("no valid crates.io checksum in Cargo.lock")?;
    // Only canonical crates.io sources reach here. Use a dedicated client
    // without GitHub auth, redirects, or a URL supplied by a repository.
    let url = format!(
        "https://static.crates.io/crates/{0}/{0}-{1}.crate",
        row.package, row.version
    );
    let bytes = get(&url, MAX_DOWNLOAD).await?;
    inspect(&bytes, checksum, &row.package, &row.version)
}

pub(super) async fn get(url: &str, limit: usize) -> Result<Vec<u8>> {
    let mut response = reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .user_agent("wit (https://github.com/thehumanworks/wit)")
        .build()?
        .get(url)
        .send()
        .await
        .context("could not fetch the locked package")?;
    ensure!(
        response.status().is_success(),
        "registry lookup failed ({})",
        response.status()
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            chunk.len() <= limit - bytes.len(),
            "registry response exceeds {limit} bytes"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn inspect(bytes: &[u8], checksum: &str, name: &str, version: &str) -> Result<Target> {
    let digest = format!("{:x}", Sha256::digest(bytes));
    ensure!(
        checksum.eq_ignore_ascii_case(&digest),
        "crate checksum differs from Cargo.lock"
    );
    let mut archive = tar::Archive::new(GzDecoder::new(bytes).take(MAX_EXPANDED));
    let manifest = format!("{name}-{version}/Cargo.toml");
    let info = format!("{name}-{version}/.cargo_vcs_info.json");
    let mut toml = None;
    let mut vcs = None;
    for entry in archive.entries()?.raw(true) {
        let mut entry = entry?;
        let destination = if entry.path_bytes().as_ref() == manifest.as_bytes() {
            &mut toml
        } else if entry.path_bytes().as_ref() == info.as_bytes() {
            &mut vcs
        } else {
            continue;
        };
        ensure!(
            entry.header().entry_type().is_file() && entry.size() <= MAX_METADATA,
            "invalid crate metadata entry"
        );
        ensure!(destination.is_none(), "duplicate crate metadata entry");
        let mut value = String::new();
        entry.read_to_string(&mut value)?;
        ensure!(
            value.len() as u64 == entry.size(),
            "truncated crate metadata"
        );
        *destination = Some(value);
    }
    ensure!(
        archive.into_inner().limit() != 0,
        "expanded crate exceeds 32 MiB"
    );
    let toml = toml.context("crate lacks a manifest")?;
    let manifest = toml_edit::ImDocument::parse(toml.as_str())
        .map_err(|_| anyhow::anyhow!("invalid crate manifest"))?;
    let package = manifest
        .as_table()
        .get("package")
        .context("missing crate package metadata")?;
    let field = |key: &str| package.get(key).and_then(|i| i.as_str());
    ensure!(
        wit_contracts::navigation::release_matches(
            name,
            version,
            &checksum.to_ascii_lowercase(),
            field("name").unwrap_or_default(),
            field("version").unwrap_or_default(),
            &digest
        ),
        "crate identity differs from Cargo.lock"
    );
    let repo = github_repo(field("repository").context("crate records no repository")?)?;
    let vcs: Vcs = serde_json::from_str(&vcs.context("crate records no Git revision")?)
        .map_err(|_| anyhow::anyhow!("invalid crate source metadata"))?;
    let root = vcs.path_in_vcs.filter(|path| !path.is_empty());
    ensure!(
        root.as_deref().is_none_or(valid_path),
        "invalid source directory in crate metadata"
    );
    Ok(Target {
        repo,
        revision: vcs.git.sha1,
        root,
        clean: !vcs.git.dirty,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};
    use serde_json::json;

    fn fixture(pkg: &str, vcs: &str) -> (Vec<u8>, String) {
        let mut archive = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        for (name, contents) in [
            ("Cargo.toml", pkg),
            (".cargo_vcs_info.json", vcs),
            ("build.rs", "panic!()"),
        ] {
            let mut header = tar::Header::new_gnu();
            header.set_size(contents.len() as u64);
            header.set_cksum();
            archive
                .append_data(
                    &mut header,
                    format!("demo-1.0.0/{name}"),
                    contents.as_bytes(),
                )
                .unwrap();
        }
        let bytes = archive.into_inner().unwrap().finish().unwrap();
        let sum = format!("{:x}", Sha256::digest(&bytes));
        (bytes, sum)
    }

    const MANIFEST: &str =
        "[package]\nname='demo'\nversion='1.0.0'\nrepository='https://github.com/team/demo.git'";

    #[test]
    fn release_evidence_comes_from_the_checksummed_package() {
        for dirty in [false, true] {
            let vcs =
                json!({"git":{"sha1":"a".repeat(40),"dirty":dirty},"path_in_vcs":"crates/demo"});
            let (bytes, sum) = fixture(MANIFEST, &vcs.to_string());
            let target = inspect(&bytes, &sum, "demo", "1.0.0").unwrap();
            assert_eq!(target.repo, "team/demo");
            assert_eq!(target.root.as_deref(), Some("crates/demo"));
            assert_eq!(target.revision, "a".repeat(40));
            assert_eq!(target.clean, !dirty);
            assert!(inspect(&bytes, &"0".repeat(64), "demo", "1.0.0").is_err());
        }
    }

    #[test]
    fn missing_or_inconsistent_metadata_cannot_suggest_a_pin() {
        let vcs = json!({"git":{"sha1":"a".repeat(40)}});
        for (manifest, info) in [
            (MANIFEST.to_owned(), "{}".to_owned()),
            (
                MANIFEST.replace("github.com", "example.org"),
                vcs.to_string(),
            ),
            (MANIFEST.replace("1.0.0", "1.0.1"), vcs.to_string()),
            (
                MANIFEST.replace("name='demo'", "name='other'"),
                vcs.to_string(),
            ),
            (
                MANIFEST.to_owned(),
                json!({"git":{"sha1":"b".repeat(40)},"path_in_vcs":"../other"}).to_string(),
            ),
            (MANIFEST.to_owned(), "x".repeat(MAX_METADATA as usize + 1)),
        ] {
            let (bytes, checksum) = fixture(&manifest, &info);
            assert!(inspect(&bytes, &checksum, "demo", "1.0.0").is_err());
        }
    }
}
