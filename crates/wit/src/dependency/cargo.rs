//! A manifest explains the name used in source. Cargo.lock identifies the
//! resolved package, including overrides, exact versions and Git revisions.
use super::{Candidate, Query};
use anyhow::{Context, Result, ensure};
use semver::{Version, VersionReq};
use toml_edit::{ImDocument, Item, Table};

fn parse<'a>(text: &'a str, path: &str) -> Result<ImDocument<&'a str>> {
    // Avoid echoing the contents of a remote file in parser errors.
    ImDocument::parse(text).map_err(|_| anyhow::anyhow!("invalid TOML in {path}"))
}

fn line(text: &str, item: &Item) -> Result<usize> {
    let start = item
        .span()
        .context("missing lockfile source location")?
        .start;
    Ok(text.as_bytes()[..start]
        .iter()
        .filter(|&&byte| byte == b'\n')
        .count()
        + 1)
}

fn name_matches(import: &str, name: &str) -> bool {
    import == name || name.replace('-', "_") == import
}

struct Binding {
    package: String,
    requirement: Option<VersionReq>,
}

pub(super) struct Consumer {
    pub manifest: String,
    package: Option<String>,
    bindings: Vec<Binding>,
}

impl Consumer {
    pub fn parse(import: &str, path: &str, text: &str, workspace: Option<&str>) -> Result<Self> {
        let manifest = parse(text, path)?;
        let root = manifest.as_table();
        let package = root
            .get("package")
            .map(|p| {
                p.get("name")
                    .and_then(Item::as_str)
                    .map(str::to_owned)
                    .context("missing Cargo package name")
            })
            .transpose()?;
        let parent = workspace
            .map(|s| parse(s, "workspace Cargo.toml"))
            .transpose()?;
        let shared = parent
            .as_ref()
            .unwrap_or(&manifest)
            .as_table()
            .get("workspace")
            .and_then(|w| w.get("dependencies"));
        let mut groups = Vec::new();
        if package.is_none() {
            groups.extend(shared);
        } else {
            for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
                groups.extend(root.get(section));
                if let Some(targets) = root.get("target").and_then(Item::as_table_like) {
                    groups.extend(targets.iter().filter_map(|(_, target)| target.get(section)));
                }
            }
        }
        let mut bindings = Vec::new();
        for group in groups {
            let table = group.as_table_like().context("invalid dependency table")?;
            for (key, dep) in table.iter().filter(|(key, _)| name_matches(import, key)) {
                let spec = if dep.get("workspace").and_then(Item::as_bool) == Some(true) {
                    shared
                        .and_then(|table| table.get(key))
                        .context("missing workspace dependency")?
                } else {
                    dep
                };
                let actual = spec
                    .get("package")
                    .map(|p| p.as_str().context("invalid package alias"))
                    .transpose()?
                    .unwrap_or(key);
                let version = spec
                    .as_str()
                    .or_else(|| spec.get("version").and_then(Item::as_str));
                bindings.push(Binding {
                    package: actual.to_owned(),
                    requirement: version
                        .map(VersionReq::parse)
                        .transpose()
                        .context("invalid dependency version requirement")?,
                });
            }
        }
        ensure!(
            !bindings.is_empty(),
            "{import} is not a declared dependency in {path}"
        );
        Ok(Self {
            manifest: path.into(),
            package,
            bindings,
        })
    }

    fn edges<'a>(
        &self,
        rows: &'a toml_edit::ArrayOfTables,
    ) -> Result<Option<&'a toml_edit::Array>> {
        let Some(name) = &self.package else {
            return Ok(None);
        };
        let mut local = rows.iter().filter(|row| {
            !row.contains_key("source") && row.get("name").and_then(Item::as_str) == Some(name)
        });
        let package = local
            .next()
            .context("consumer is missing from Cargo.lock")?;
        ensure!(
            local.next().is_none(),
            "multiple local packages match the consumer"
        );
        Ok(Some(
            package
                .get("dependencies")
                .and_then(Item::as_array)
                .context("consumer has no locked dependencies")?,
        ))
    }
}

fn edge_matches(edge: &str, name: &str, version: &str, source: &str) -> bool {
    let source = source.split_once('#').map_or(source, |(git, _)| git);
    edge == name
        || edge == format!("{name} {version}")
        || edge == format!("{name} {version} ({source})")
}

fn field<'a>(row: &'a Table, key: &str) -> Result<&'a str> {
    row.get(key)
        .and_then(Item::as_str)
        .with_context(|| format!("invalid Cargo.lock package {key}"))
}

pub(super) fn candidates(
    query: &Query,
    path: &str,
    text: &str,
    consumer: Option<&Consumer>,
) -> Result<Vec<Candidate>> {
    let lock = parse(text, path)?;
    let rows = lock
        .as_table()
        .get("package")
        .and_then(Item::as_array_of_tables)
        .context("no packages in Cargo.lock")?;
    let edges = consumer.map(|c| c.edges(rows)).transpose()?.flatten();
    let mut result = Vec::new();
    for row in rows {
        let name = field(row, "name")?;
        let version = field(row, "version")?;
        let source = row
            .get("source")
            .map(|_| field(row, "source"))
            .transpose()?
            .unwrap_or("");
        if let Some(consumer) = consumer {
            if !consumer.bindings.iter().any(|b| {
                b.package == name
                    && b.requirement
                        .as_ref()
                        .is_none_or(|r| Version::parse(version).is_ok_and(|v| r.matches(&v)))
            }) {
                continue;
            }
            if let Some(edges) = edges
                && !edges
                    .iter()
                    .filter_map(|edge| edge.as_str())
                    .any(|e| edge_matches(e, name, version, source))
            {
                continue;
            }
        } else if !name_matches(&query.name, name) {
            continue;
        }
        ensure!(
            super::valid_name(name) && version.len() <= 128 && Version::parse(version).is_ok(),
            "invalid locked package"
        );
        // Keep *all* matches, even local, unsupported or malformed sources.
        // Skipping one could make another version look unambiguous.
        let entry = row.get("source").unwrap_or(&row["name"]);
        result.push(Candidate {
            package: name.to_owned(),
            version: version.to_owned(),
            lockfile: path.to_owned(),
            line: line(text, entry)?,
            source: source.to_owned(),
            checksum: row
                .get("checksum")
                .and_then(Item::as_str)
                .map(str::to_owned),
        });
    }
    Ok(result)
}
