//! npm v2/v3 locks describe the installed tree. A file in a workspace
//! sees the nearest matching node_modules entry, including hoisted modules.
use super::{Candidate, Query, Target, github_repo, join, parent, registry, valid_path};
use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{Value, value::RawValue};
use std::collections::BTreeMap;

pub(super) const LOCK: &str = "package-lock.json";

fn part(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with(['.', '_'])
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.' | b'_' | b'~'))
}

pub(super) fn module_name(import: &str) -> Option<&str> {
    if !valid_path(import) {
        return None;
    }
    let name = if let Some(scoped) = import.strip_prefix('@') {
        let (scope, rest) = scoped.split_once('/')?;
        let package = rest.split('/').next()?;
        if !part(scope) || !part(package) {
            return None;
        }
        &import[..scope.len() + package.len() + 2]
    } else {
        let name = import.split('/').next()?;
        if !part(name) {
            return None;
        }
        name
    };
    (name.len() <= 214).then_some(name)
}

#[derive(Deserialize)]
struct Lock<'a> {
    #[serde(rename = "lockfileVersion")]
    version: u32,
    #[serde(borrow)]
    packages: BTreeMap<String, &'a RawValue>,
}

fn nearest<'a>(lock: &Lock<'a>, root: &str, importer: &str, suffix: &str) -> Option<&'a RawValue> {
    let mut dir = if root.is_empty() {
        importer
    } else if root == importer {
        ""
    } else {
        importer.strip_prefix(root)?.strip_prefix('/')?
    };
    loop {
        if let Some(raw) = lock.packages.get(&join(dir, suffix)) {
            return Some(*raw);
        }
        if dir.is_empty() {
            return None;
        }
        dir = parent(dir);
    }
}

pub(super) fn candidates(
    query: &Query,
    path: &str,
    text: &str,
    importer: Option<&str>,
) -> Result<Vec<Candidate>> {
    let lock: Lock<'_> = serde_json::from_str(text).context("invalid npm lockfile")?;
    ensure!(
        matches!(lock.version, 2 | 3),
        "npm lockfileVersion 2 or 3 required"
    );
    let suffix = format!("node_modules/{}", query.name);
    let entries: Vec<_> = if let Some(dir) = importer {
        nearest(&lock, parent(path), dir, &suffix)
            .into_iter()
            .collect()
    } else {
        let ending = format!("/{suffix}");
        lock.packages
            .iter()
            .filter(|(key, _)| **key == suffix || key.ends_with(&ending))
            .map(|(_, row)| *row)
            .collect()
    };
    let mut result = Vec::new();
    for entry in entries {
        let value: Value = serde_json::from_str(entry.get())?;
        let package = value
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(&query.name);
        ensure!(
            module_name(package) == Some(package),
            "invalid npm package name"
        );
        let version = value["version"].as_str().unwrap_or("");
        ensure!(
            value["link"] == true
                || (version.len() <= 128 && semver::Version::parse(version).is_ok()),
            "invalid npm package version"
        );
        let source = if value["link"] == true {
            ""
        } else {
            value["resolved"].as_str().unwrap_or("")
        };
        let checksum = value["integrity"].as_str();
        // Identical copies may be installed in multiple workspaces. Distinct
        // sources and differing integrity fields must stay separate.
        if result.iter().any(|c: &Candidate| {
            c.package == package
                && c.version == version
                && c.source == source
                && c.checksum.as_deref() == checksum
        }) {
            continue;
        }
        // RawValue borrows the exact element in the original input. Identify
        // its opening line even for repeated or minified JSON.
        let offset = (entry.get().as_ptr() as usize)
            .checked_sub(text.as_ptr() as usize)
            .and_then(|n| text.get(..n))
            .context("missing npm source location")?;
        let line = offset.bytes().filter(|&b| b == b'\n').count() + 1;
        result.push(Candidate {
            package: package.into(),
            version: version.into(),
            lockfile: path.into(),
            line,
            source: source.into(),
            checksum: checksum.map(str::to_owned),
        });
    }
    Ok(result)
}

fn tarball(row: &Candidate) -> String {
    let name = &row.package;
    let base = name.rsplit('/').next().unwrap();
    format!(
        "https://registry.npmjs.org/{name}/-/{base}-{}.tgz",
        row.version
    )
}

pub(super) async fn release(row: &Candidate) -> Result<Target> {
    // Never send requests to an arbitrary resolved URL or private registry.
    ensure!(
        row.source == tarball(row),
        "unsupported npm source or workspace link at {}:{}",
        row.lockfile,
        row.line
    );
    let integrity = row.checksum.as_deref().context("missing npm integrity")?;
    let (algorithm, bytes) = integrity.split_once('-').context("invalid npm integrity")?;
    let size = match algorithm {
        "sha512" => 64,
        "sha256" => 32,
        _ => anyhow::bail!("npm integrity requires SHA-256 or SHA-512"),
    };
    ensure!(
        bytes.len() <= 88
            && STANDARD
                .decode(bytes)
                .is_ok_and(|decoded| decoded.len() == size),
        "invalid npm integrity"
    );
    let name = row.package.replace('/', "%2F");
    let url = format!("https://registry.npmjs.org/{name}/{}", row.version);
    let body = registry::get(&url, 1024 * 1024).await?;
    inspect(&serde_json::from_slice(&body)?, row, integrity)
}

fn inspect(metadata: &Value, row: &Candidate, integrity: &str) -> Result<Target> {
    let dist = &metadata["dist"];
    ensure!(
        dist["tarball"] == row.source
            && wit_contracts::navigation::release_matches(
                &row.package,
                &row.version,
                integrity,
                metadata["name"].as_str().unwrap_or_default(),
                metadata["version"].as_str().unwrap_or_default(),
                dist["integrity"].as_str().unwrap_or_default()
            ),
        "npm release metadata differs from package-lock.json"
    );
    let remote = &metadata["repository"];
    let url = remote["url"]
        .as_str()
        .or_else(|| remote.as_str())
        .context("npm release has no repository")?;
    let repo = github_repo(url.strip_prefix("git+").unwrap_or(url))?;
    let root = remote["directory"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    ensure!(
        root.as_deref().is_none_or(valid_path),
        "invalid npm package directory"
    );
    Ok(Target {
        repo,
        revision: metadata["gitHead"]
            .as_str()
            .context("npm release records no Git commit")?
            .into(),
        root,
        clean: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dependency::choose;
    use serde_json::json;

    const MULTIPLE: &str = r#"{
        "lockfileVersion": 3,
        "packages": {
            "node_modules/@org/lib": {"version":"1.0.0","resolved":"git+https://github.com/org/up#abc"},
            "packages/ui/node_modules/@org/lib": {"version":"2.0.0","resolved":"git+https://github.com/org/fork#def"},
            "node_modules/other/node_modules/@org/lib": {"version":"1.0.0","resolved":"git+https://github.com/org/up#abc"}
        }
    }"#;

    fn selected(name: &str, dir: Option<&str>) -> Result<Candidate> {
        let query = Query::parse(name)?;
        let rows = candidates(&query, "site/package-lock.json", MULTIPLE, dir)?;
        choose(&query, rows)
    }

    #[test]
    fn scoped_subpaths_resolve_at_the_closest_node_modules_directory() {
        let row = selected("@org/lib/subpath", Some("site/packages/ui/src")).unwrap();
        assert_eq!(row.line, 5);
        assert_eq!(row.version, "2.0.0");
        assert!(row.source.contains("org/fork"));
        assert!(selected("@org/lib@1.0.0", Some("site/packages/ui/src")).is_err());
        assert_eq!(
            selected("@org/lib", Some("site/packages/ui2"))
                .unwrap()
                .line,
            4
        );
        assert!(selected("@org/lib", Some("site2/src")).is_err());
        assert!(selected("@org/lib", None).is_err());
        assert_eq!(selected("@org/lib@1.0.0", None).unwrap().version, "1.0.0");
        for bad in [
            "@", "@scope", "@/pkg", "@a/..", "@a%2Fpkg", "@a/p?q", "../file",
        ] {
            assert!(module_name(bad).is_none());
        }
    }

    #[test]
    fn npm_aliases_require_matching_registry_metadata_including_integrity() {
        let query = Query::parse("alias").unwrap();
        let lock = r#"{"lockfileVersion":2,"packages":{"node_modules/alias":{
            "name":"@org/actual","version":"1.2.3","integrity":"expected",
            "resolved":"https://registry.npmjs.org/@org/actual/-/actual-1.2.3.tgz"}}}"#;
        let row = candidates(&query, LOCK, lock, None).unwrap().pop().unwrap();
        assert_eq!(row.package, "@org/actual");
        assert_eq!(tarball(&row), row.source);
        let metadata = json!({"name":"@org/actual","version":"1.2.3","gitHead":"f".repeat(40),
            "dist":{"tarball":row.source,"integrity":"expected"},
            "repository":{"url":"git+ssh://git@github.com/org/source.git","directory":"pkgs/subdir"}
        });
        let target = inspect(&metadata, &row, "expected").unwrap();
        assert_eq!(target.repo, "org/source");
        assert_eq!(target.root.as_deref(), Some("pkgs/subdir"));
        for key in [
            "/name",
            "/version",
            "/gitHead",
            "/dist/tarball",
            "/dist/integrity",
            "/repository/url",
        ] {
            let mut broken = metadata.clone();
            *broken.pointer_mut(key).unwrap() = Value::Null;
            assert!(inspect(&broken, &row, "expected").is_err(), "{key}");
        }
    }

    #[tokio::test]
    async fn reject_registry_overrides_and_unverifiable_packages_before_network() {
        let query = Query::parse("@org/lib").unwrap();
        let mut row = candidates(&query, LOCK, MULTIPLE, None)
            .unwrap()
            .pop()
            .unwrap();
        row.source = "https://example.invalid/o/r.tgz".into();
        assert!(
            release(&row)
                .await
                .err()
                .unwrap()
                .to_string()
                .contains("unsupported npm source")
        );
        row.source = tarball(&row);
        row.checksum = Some("sha512-short".into());
        assert!(
            release(&row)
                .await
                .err()
                .unwrap()
                .to_string()
                .contains("invalid npm integrity")
        );
    }
}
