//! Small source-backed answers shared by CLI and MCP. These are candidates,
//! not claims about which settings or tests ran.
use crate::ast::{AstLanguage, Functions};
use regex::Regex;
use wit_contracts::navigation::{Role, evidence};

#[derive(Debug)]
pub struct Snippet {
    pub path: String,
    pub blob_sha: String,
    pub start: usize,
    pub lines: Vec<String>,
    pub label: String,
}

impl Snippet {
    pub(crate) fn new(
        path: &str,
        oid: &str,
        lines: &[&str],
        range: (usize, usize),
        label: String,
    ) -> Self {
        let (lo, hi) = range;
        Self {
            path: path.into(),
            blob_sha: oid.into(),
            start: lo + 1,
            lines: lines[lo..hi].iter().map(|s| s.to_string()).collect(),
            label,
        }
    }

    pub fn end(&self) -> usize {
        self.start + self.lines.len() - 1
    }
}

struct Candidate {
    rank: (u8, bool, bool),
    snippet: Snippet,
}

/// Keep at most one assignment, production use and test. Selection is
/// independent of the order in which a backend visits files.
pub struct Pair {
    term: String,
    word: Regex,
    best: [Option<Candidate>; 3],
}

impl Pair {
    pub fn new(term: &str) -> Result<Self, String> {
        if term.len() > 256
            || !term.starts_with(|c: char| c == '_' || c.is_alphabetic())
            || !term.chars().all(|c| c == '_' || c.is_alphanumeric())
        {
            return Err(
                "pairing tests requires one exact identifier, e.g. TRAP_HTTP_EXCEPTIONS".into(),
            );
        }
        Ok(Self {
            term: term.to_string(),
            word: Regex::new(&format!(r"\b{term}\b")).map_err(|e| e.to_string())?,
            best: [None, None, None],
        })
    }

    pub fn accepts(path: &str) -> bool {
        AstLanguage::from_path(path).is_some()
    }

    pub fn observe(&mut self, path: &str, oid: &str, text: &str) {
        if !text.contains(&self.term) {
            return;
        }
        let lines: Vec<_> = text.lines().collect();
        let mut functions = None;
        let test_file = is_test_path(path);
        let primary = !path.split('/').any(|s| {
            matches!(
                s,
                "vendor" | "examples" | "docs" | "fixtures" | "third_party"
            )
        });
        for (index, line) in lines.iter().enumerate() {
            let code = line.trim_start();
            if code.starts_with('#')
                || code.starts_with("//")
                || code.starts_with("/*")
                || code.starts_with("* ")
            {
                continue;
            }
            let Some(hit) = self.word.find(line) else {
                continue;
            };
            let function = functions
                .get_or_insert_with(|| Functions::for_file(path, text))
                .enclosing(index, hit.start());
            let test = test_file
                || function.as_ref().is_some_and(|f| {
                    f.name.starts_with("test_")
                        || f.name.starts_with("Test")
                        || lines[f.start_line.saturating_sub(4)..f.start_line - 1]
                            .iter()
                            .rev()
                            .take_while(|s| s.trim_start().starts_with(['#', '@']))
                            .any(|s| matches!(s.trim(), "#[test]" | "#[tokio::test]" | "@Test"))
                });
            let before = line[..hit.start()].trim_start();
            let guard = [
                "if ", "if(", "elif ", "else if ", "unless ", "switch ", "match ", "while ",
            ]
            .iter()
            .any(|prefix| before.starts_with(prefix));
            let after = line[hit.end()..].trim_start_matches(['"', '\'', ' ', '\t']);
            let rhs = after.trim_start_matches([']', ' ', '\t']);
            // A type annotation alone (e.g. a parameter) supplies no value.
            let colon_value = after.starts_with(':')
                && !after.starts_with("::")
                && (before.ends_with(['\'', '"']) || after.contains('='));
            let assignment = !guard
                && (colon_value
                    || (rhs.starts_with('=') && !rhs.starts_with("==") && !rhs.starts_with("=>")));
            let range = if test {
                // Prefer the entire enclosing test. Cap very long tests around
                // the reference, keeping room for assertions that follow it.
                let (lo, hi) = function
                    .as_ref()
                    .map(|f| f.window(index))
                    .unwrap_or_else(|| wit_contracts::lines::around(lines.len(), index, 2, 6));
                let start = lo.max(index.saturating_sub(7).min(hi.saturating_sub(24)));
                (start, hi.min(start + 24))
            } else if assignment {
                (index, index + 1)
            } else {
                wit_contracts::lines::around(lines.len(), index, 0, if guard { 2 } else { 1 })
            };
            let check = test && lines[range.0..range.1].iter().any(|s| has_check(s));
            let (role, strength) = evidence(test, assignment, guard, check);
            let (slot, label) = match role {
                Role::Setting => (0, "assignment"),
                Role::Use => (1, if guard { "guard" } else { "use" }),
                Role::Test => (
                    2,
                    if check {
                        "test"
                    } else {
                        "test candidate, no check in excerpt"
                    },
                ),
            };
            let rank = (strength, primary, test && assignment);
            if let Some(best) = &self.best[slot]
                && (rank < best.rank
                    || (rank == best.rank
                        && (path, range.0 + 1) >= (best.snippet.path.as_str(), best.snippet.start)))
            {
                continue;
            }
            self.best[slot] = Some(Candidate {
                rank,
                snippet: Snippet::new(path, oid, &lines, range, label.to_string()),
            });
        }
    }

    pub fn finish(self) -> Vec<Snippet> {
        let note = match &self.best {
            [_, _, None] => Some("no matching test found"),
            [None, None, _] => Some("no production match found"),
            _ => None,
        };
        let mut items = self
            .best
            .into_iter()
            .flatten()
            .map(|item| item.snippet)
            .collect::<Vec<_>>();
        if let (Some(note), Some(first)) = (note, items.first_mut()) {
            first.label.push_str(", ");
            first.label.push_str(note);
        }
        items
    }
}

fn is_test_path(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    path.split('/')
        .any(|s| matches!(s, "test" | "tests" | "__tests__" | "spec"))
        || matches!(stem, "test" | "tests")
        || stem.starts_with("test_")
        || stem.ends_with("_test")
        || stem.ends_with("_tests")
        || stem.ends_with(".test")
        || stem.ends_with(".spec")
        || stem.ends_with("Test")
}

fn has_check(line: &str) -> bool {
    let code = line.trim_start();
    !code.starts_with('#')
        && !code.starts_with("//")
        && !code.starts_with("def ")
        && !code.starts_with("fn ")
        && [
            "assert",
            "pytest.raises(",
            "expect(",
            "require.",
            ".Fatal(",
            ".Error(",
        ]
        .iter()
        .any(|word| code.contains(word))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rule_and_test_stay_separate_even_when_the_test_sets_the_option() {
        let mut pair = Pair::new("TRAP").unwrap();
        pair.observe("tests/test_config.py", "a", "def test_config(app):\n    app.config['TRAP'] = True\n    with pytest.raises(NotFound):\n        fail()\n\ndef unrelated(): pass\n");
        pair.observe("tests/test_a.py", "b", "def test_other():\n    use(TRAP)\n");
        pair.observe(
            "config.py",
            "c",
            "# TRAP = True\nTRAPPER = True\nconfig = {\n    \"TRAP\": False,\n}\n",
        );
        pair.observe(
            "logic.py",
            "d",
            "log(TRAP)\nif self.config[\"TRAP\"]:\n    return True\n",
        );
        let hits = pair.finish();
        assert_eq!(
            hits.iter()
                .map(|h| (h.label.as_str(), h.blob_sha.as_str(), h.start, h.end()))
                .collect::<Vec<_>>(),
            [
                ("assignment", "c", 4, 4),
                ("guard", "d", 2, 3),
                ("test", "a", 1, 4)
            ]
        );
        assert!(hits[2].lines.last().unwrap().contains("fail()"));
    }

    #[test]
    fn a_type_annotation_and_the_prior_functions_test_attribute_are_not_evidence() {
        let mut pair = Pair::new("TRAP").unwrap();
        pair.observe(
            "src/a.rs",
            "a",
            "#[test]\nfn tiny() {}\nfn run(TRAP: bool) {\n    if TRAP { panic!() }\n}\n",
        );
        pair.observe("src/b.py", "b", "TRAP: bool = False\n");
        pair.observe("tests.py", "t", "def test_assertion():\n    enable(TRAP)\n");
        let items = pair.finish();
        assert_eq!(items[0].path, "src/b.py");
        assert_eq!(items[1].label, "guard");
        assert_eq!(items[2].path, "tests.py");
        assert!(items[2].label.contains("no check"));
    }

    #[test]
    fn one_sided_matches_never_invent_the_other_side() {
        for bad in ["", "alpha.*", "a b", "0", "a|b"] {
            assert!(Pair::new(bad).is_err());
        }
        assert!(!Pair::accepts("README.md"));
        let mut pair = Pair::new("OPT").unwrap();
        pair.observe(
            "src/lib.rs",
            "s",
            "#[test]\nfn regression() {\n    let OPT = true;\n    assert!(OPT);\n}",
        );
        let hits = pair.finish();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].label.contains("no production match"));
        let mut pair = Pair::new("OPT").unwrap();
        pair.observe("config.py", "s", "OTHER_OPT = True\nOPT = False");
        let hits = pair.finish();
        assert_eq!(hits[0].start, 2);
        assert!(hits[0].label.contains("no matching test"));
    }
}
