//! Resolve a single Python name from an explicit API module. Never execute
//! project code or fall back to the first repository-wide name match.
use super::{AstLanguage, AstSymbol, line_range, node_text, parse, truncate_snippet};
use std::future::Future;

#[derive(Debug, serde::Serialize)]
pub struct ExportSite {
    pub path: String,
    #[serde(flatten)]
    pub symbol: AstSymbol,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unresolved: Option<String>,
}

enum Binding {
    Import(String, String),
    Definition,
    Unresolved(&'static str),
}

/// Inspect module-level bindings only. A class method with the right name
/// cannot implement a module export. Do not infer runtime assignments.
fn binding(source: &str, name: &str) -> Result<Option<(AstSymbol, Binding)>, String> {
    let tree = parse(AstLanguage::Python, source).map_err(|err| err.to_string())?;
    let root = tree.root_node();
    let mut found = Vec::new();
    let mut dynamic = None;
    for stmt in root.named_children(&mut root.walk()) {
        let node = stmt.child_by_field_name("definition").unwrap_or(stmt);
        match node.kind() {
            "function_definition" | "class_definition" => {
                let Some(id) = node.child_by_field_name("name") else {
                    continue;
                };
                match node_text(id, source) {
                    n if n == name => found.push((node, Binding::Definition)),
                    "__getattr__" => dynamic = Some(node),
                    _ => {}
                }
            }
            "import_from_statement" | "import_statement" => {
                let module = node.child_by_field_name("module_name");
                for item in node.children_by_field_name("name", &mut node.walk()) {
                    let original = item.child_by_field_name("name").unwrap_or(item);
                    let public = item.child_by_field_name("alias").unwrap_or(original);
                    if node_text(public, source).split('.').next() != Some(name) {
                        continue;
                    }
                    let target = match module {
                        Some(m) => Binding::Import(
                            node_text(m, source).to_owned(),
                            node_text(original, source).to_owned(),
                        ),
                        None => Binding::Unresolved("module import, not a named definition"),
                    };
                    found.push((node, target));
                }
                if node
                    .named_children(&mut node.walk())
                    .any(|n| n.kind() == "wildcard_import")
                {
                    found.push((node, Binding::Unresolved("wildcard import")));
                }
            }
            "expression_statement" => {
                let Some(expr) = node.named_child(0) else {
                    continue;
                };
                if let Some(lhs) = expr.child_by_field_name("left")
                    && mentions(node_text(lhs, source), name)
                {
                    found.push((node, Binding::Unresolved("runtime assignment")));
                }
            }
            "if_statement" | "try_statement" | "with_statement" | "for_statement"
            | "while_statement" | "match_statement" | "delete_statement"
                if mentions(node_text(node, source), name) =>
            {
                found.push((node, Binding::Unresolved("conditional or dynamic binding")));
            }
            _ => {}
        }
    }
    let Some((node, mut target)) = found
        .pop()
        .or_else(|| dynamic.map(|node| (node, Binding::Unresolved("dynamic module __getattr__"))))
    else {
        return Ok(None);
    };
    if root.has_error() {
        target = Binding::Unresolved("incomplete Python syntax tree");
    } else if !found.is_empty() {
        target = Binding::Unresolved("ambiguous module bindings");
    }
    let (start_line, end_line) = line_range(node).map_err(|err| err.to_string())?;
    let kind = match target {
        Binding::Import(..) => "export",
        Binding::Definition => AstLanguage::Python.kind_label(node.kind()),
        Binding::Unresolved(_) => "unresolved",
    };
    Ok(Some((
        AstSymbol {
            kind: kind.to_owned(),
            name: name.to_owned(),
            start_line,
            end_line,
            start_col: node.start_position().column,
            end_col: node.end_position().column,
            parent: None,
            depth: 0,
            signature: truncate_snippet(node_text(node, source)),
        },
        target,
    )))
}

fn mentions(text: &str, name: &str) -> bool {
    text.split(|c: char| c != '_' && !c.is_alphanumeric())
        .any(|word| word == name)
}

/// Relative imports are anchored to the importing module. For absolute
/// imports only accept the same package in a root or src/ layout.
fn module_paths(path: &str, module: &str, exists: &impl Fn(&str) -> bool) -> Vec<String> {
    let rest = module.trim_start_matches('.');
    let level = module.len() - rest.len();
    let mut parts: Vec<_> = path.split('/').collect();
    // A directory named src can itself be the Python package.
    let root = usize::from(parts.first() == Some(&"src") && !exists("src/__init__.py"));
    if level > 0 {
        if level >= parts.len() - root {
            return vec![];
        }
        parts.truncate(parts.len() - level);
    } else {
        if parts.get(root).copied() != rest.split('.').next() {
            return vec![];
        }
        parts.truncate(root);
    }
    if !rest.is_empty() {
        parts.extend(rest.split('.'));
    }
    let stem = parts.join("/");
    if rest.is_empty() {
        vec![format!("{stem}/__init__.py")]
    } else {
        vec![format!("{stem}.py"), format!("{stem}/__init__.py")]
    }
}

/// Follow only explicit import edges at the caller's pinned snapshot. The
/// path index is metadata only. Load bodies solely along the selected chain.
pub async fn trace_export<F: Future<Output = Result<String, String>>>(
    entry: &str,
    public: &str,
    max_files: usize,
    exists: impl Fn(&str) -> bool,
    allowed: impl Fn(&str) -> bool,
    mut read: impl FnMut(String) -> F,
) -> Result<Vec<ExportSite>, String> {
    if !entry.ends_with(".py")
        || entry.split('/').any(|p| matches!(p, "" | "." | ".."))
        || !exists(entry)
        || !allowed(entry)
    {
        return Err("export needs one in-scope Python module path ending in .py".into());
    }
    if !public.starts_with(|c: char| c == '_' || c.is_alphabetic())
        || !public.chars().all(|c| c == '_' || c.is_alphanumeric())
    {
        return Err("export needs an exact Python identifier".into());
    }
    if max_files == 0 {
        return Err("export needs max_files of at least 1".into());
    }
    let mut sites: Vec<ExportSite> = Vec::new();
    let (mut path, mut name) = (entry.to_owned(), public.to_owned());
    loop {
        let source = read(path.clone()).await?;
        let Some((symbol, target)) = binding(&source, &name)? else {
            let reason = format!("no static binding for {name} in {path}");
            if let Some(last) = sites.last_mut() {
                last.unresolved = Some(reason);
                break;
            }
            return Err(format!("unresolved export: {reason}"));
        };
        let mut site = ExportSite {
            path,
            symbol,
            unresolved: None,
        };
        match target {
            Binding::Definition => {}
            Binding::Unresolved(reason) => site.unresolved = Some(reason.into()),
            Binding::Import(module, original) => {
                let files = module_paths(&site.path, &module, &exists)
                    .into_iter()
                    .filter(|p| exists(p))
                    .collect::<Vec<_>>();
                let next = files.first();
                let in_scope = next.is_some_and(|p| allowed(p));
                let cycle = next.is_some_and(|p| {
                    sites
                        .iter()
                        .chain([&site])
                        .any(|s| s.path == *p && s.symbol.name == original)
                });
                if wit_contracts::ast::follow_export(
                    files.len(),
                    in_scope,
                    cycle,
                    sites.len() + 1,
                    max_files.min(12),
                ) {
                    sites.push(site);
                    path = files.into_iter().next().unwrap();
                    name = original;
                    continue;
                }
                site.unresolved = Some(
                    match files.len() {
                        0 => "no local module",
                        1 if !in_scope => "excluded module",
                        1 if cycle => "import cycle",
                        1 => "export file limit reached",
                        _ => "ambiguous module",
                    }
                    .into(),
                );
            }
        }
        sites.push(site);
        break;
    }
    Ok(sites)
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn resolve(files: &[(&str, &str)], limit: usize) -> Vec<ExportSite> {
        trace_export(
            "src/pkg/__init__.py",
            "redirect",
            limit,
            |p| files.iter().any(|f| f.0 == p),
            |_| true,
            |p| std::future::ready(Ok(files.iter().find(|f| f.0 == p).unwrap().1.to_owned())),
        )
        .await
        .unwrap()
    }

    #[test]
    fn relative_imports_stay_inside_the_package_even_when_it_is_named_src() {
        let package = |path: &str| path == "src/__init__.py";
        assert!(module_paths("src/pkg/__init__.py", "..helpers", &|_| false).is_empty());
        assert_eq!(
            module_paths("src/__init__.py", ".helpers", &package)[0],
            "src/helpers.py"
        );
        assert_eq!(
            module_paths("src/pkg/__init__.py", "..helpers", &package)[0],
            "src/helpers.py"
        );
    }

    #[tokio::test]
    async fn follows_named_imports_and_aliases_to_top_level_definitions_only() {
        let files = [
            (
                "src/pkg/__init__.py",
                "from pkg.api import (\n    public as redirect,\n    other,\n)\n",
            ),
            (
                "src/pkg/api/__init__.py",
                "from ..helpers import send as public\n",
            ),
            (
                "src/pkg/helpers.py",
                "class App:\n    def send(self): pass\n\n@decorator\nasync def send():\n    return 1\n",
            ),
            ("src/pkg/other.py", "def redirect(): pass\n"),
        ];
        let sites = resolve(&files, 12).await;
        assert_eq!(sites.len(), 3);
        assert_eq!(sites[0].symbol.end_line, 4);
        assert_eq!(sites[1].symbol.name, "public");
        assert_eq!(sites[2].path, "src/pkg/helpers.py");
        assert_eq!(sites[2].symbol.name, "send");
        assert_eq!(sites[2].symbol.start_line, 5);
        assert!(sites.iter().all(|s| s.unresolved.is_none()));
        assert!(
            resolve(&files, 1).await[0]
                .unresolved
                .as_ref()
                .unwrap()
                .contains("limit")
        );
    }

    #[tokio::test]
    async fn never_guesses_a_dynamic_ambiguous_external_or_cyclic_target() {
        for source in [
            "redirect = lookup('redirect')",
            "def __getattr__(name): return lookup(name)",
            "from .helpers import *",
            "if flag:\n    from .helpers import redirect",
            "from .helpers import redirect\nredirect = other",
            "from external import redirect",
            "from .missing import redirect",
            "from . import redirect",
        ] {
            let sites = resolve(
                &[
                    ("src/pkg/__init__.py", source),
                    ("src/pkg/helpers.py", "def redirect(): pass"),
                ],
                12,
            )
            .await;
            assert_eq!(sites.len(), 1, "{source}");
            assert!(sites[0].unresolved.is_some(), "{source}");
        }
        let cycle = resolve(
            &[
                ("src/pkg/__init__.py", "from .helpers import redirect"),
                ("src/pkg/helpers.py", "from . import redirect"),
            ],
            12,
        )
        .await;
        assert_eq!(cycle.len(), 2);
        assert_eq!(cycle[1].unresolved.as_deref(), Some("import cycle"));
        let ambiguous = resolve(
            &[
                ("src/pkg/__init__.py", "from .helpers import redirect"),
                ("src/pkg/helpers.py", "def redirect(): pass"),
                ("src/pkg/helpers/__init__.py", "def redirect(): pass"),
            ],
            12,
        )
        .await;
        assert_eq!(ambiguous[0].unresolved.as_deref(), Some("ambiguous module"));
    }
}
