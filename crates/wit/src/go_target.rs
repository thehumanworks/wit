//! Static Go source selection for repository navigation. Only GOOS, optional
//! GOARCH and their aliases are known. Don't guess build tags from this host.
//! See Go's src/go/build/build.go and src/internal/syslist/syslist.go.
use crate::{
    ast,
    coverage::{ScanReport, SkipReason},
};
use wit_contracts::navigation::combine;

const UNIX: &[&str] = &[
    "aix",
    "android",
    "darwin",
    "dragonfly",
    "freebsd",
    "hurd",
    "illumos",
    "ios",
    "linux",
    "netbsd",
    "openbsd",
    "solaris",
];
const OTHER: &[&str] = &["js", "nacl", "plan9", "wasip1", "windows", "zos"];
const ARCH: &[&str] = &[
    "386",
    "amd64",
    "amd64p32",
    "arm",
    "armbe",
    "arm64",
    "arm64be",
    "loong64",
    "mips",
    "mipsle",
    "mips64",
    "mips64le",
    "mips64p32",
    "mips64p32le",
    "ppc",
    "ppc64",
    "ppc64le",
    "riscv",
    "riscv64",
    "s390",
    "s390x",
    "sparc",
    "sparc64",
    "wasm",
    "wasm32",
];

fn os(name: &str) -> bool {
    UNIX.contains(&name) || OTHER.contains(&name)
}

#[derive(Debug, Clone, Copy)]
pub struct GoTarget {
    system: &'static str,
    arch: Option<&'static str>,
}

impl std::str::FromStr for GoTarget {
    type Err = String;
    fn from_str(input: &str) -> Result<Self, String> {
        let (system, arch) = input
            .split_once('/')
            .map_or((input, None), |(s, a)| (s, Some(a)));
        let system = UNIX
            .iter()
            .chain(OTHER)
            .copied()
            .find(|s| *s == system)
            .ok_or_else(|| {
                format!("unknown Go OS '{system}', use GOOS or GOOS/GOARCH, e.g. linux/amd64")
            })?;
        let arch = arch
            .map(|a| {
                ARCH.iter()
                    .copied()
                    .find(|name| *name == a)
                    .ok_or_else(|| format!("unknown Go architecture '{a}'"))
            })
            .transpose()?;
        Ok(Self { system, arch })
    }
}

impl GoTarget {
    fn tag(self, name: &str) -> Option<bool> {
        if name == "unix" {
            Some(UNIX.contains(&self.system))
        } else if os(name) {
            Some(
                self.system == name
                    || matches!(
                        (self.system, name),
                        ("android", "linux") | ("ios", "darwin") | ("illumos", "solaris")
                    ),
            )
        } else if ARCH.contains(&name) {
            self.arch.map(|arch| arch == name)
        } else {
            None
        }
    }

    /// Reject known mismatches before any content fetch. The "unix" tag
    /// has no special meaning in a filename. A bare linux.go is portable.
    fn filename(self, path: &str) -> Option<bool> {
        let name = path.rsplit('/').next().unwrap_or(path);
        if !name.ends_with(".go") || name.starts_with(['.', '_']) || name.ends_with("_test.go") {
            return Some(false);
        }
        let stem = name.split('.').next().unwrap_or_default();
        let Some((_, suffix)) = stem.split_once('_') else {
            return Some(true);
        };
        let mut parts = suffix.rsplit('_');
        let last = parts.next().unwrap_or_default();
        if ARCH.contains(&last) {
            let system = parts
                .next()
                .filter(|name| os(name))
                .map_or(Some(true), |name| self.tag(name));
            combine(system, self.tag(last), true)
        } else if os(last) {
            self.tag(last)
        } else {
            Some(true)
        }
    }

    pub(crate) fn candidate(self, path: &str) -> bool {
        self.filename(path) != Some(false)
    }

    /// Exclude indeterminate files from positive answers and mark the scan
    /// incomplete, including when there were no matches at all.
    pub(crate) fn accepts(self, path: &str, text: &str, report: &mut ScanReport) -> bool {
        let mut enabled = combine(self.filename(path), self.header(text), true);
        // Importing the pseudo-package C implies cgo even without a directive.
        if enabled == Some(true) && (text.contains("\"C\"") || text.contains("`C`")) {
            let imports =
                ast::run_query(ast::AstLanguage::Go, text, "(import_spec path: (_) @path)");
            if imports.is_err()
                || imports.is_ok_and(|hits| {
                    hits.iter()
                        .any(|c| matches!(c.text.as_str(), "\"C\"" | "`C`"))
                })
            {
                enabled = None;
            }
        }
        if enabled.is_none() {
            report.skip(path, SkipReason::UnknownBuild);
        }
        enabled == Some(true)
    }

    fn header(self, text: &str) -> Option<bool> {
        let mut modern = None;
        let mut legacy = Some(true);
        let mut separated = Some(true);
        let mut block = false;
        let mut allow_legacy = true;
        for line in text.trim_start_matches('\u{feff}').lines() {
            let mut line = line.trim();
            if !block && line.is_empty() && allow_legacy {
                separated = legacy;
                continue;
            }
            if !block && let Some(comment) = line.strip_prefix("//") {
                if let Some(expr) = directive(comment, "go:build") {
                    if modern.replace(expr).is_some() {
                        return None;
                    }
                } else if allow_legacy && let Some(expr) = directive(comment.trim_start(), "+build")
                {
                    legacy = combine(legacy, self.legacy(expr), true);
                }
                continue;
            }
            allow_legacy = false;
            while !line.is_empty() {
                if block {
                    let Some((_, rest)) = line.split_once("*/") else {
                        break;
                    };
                    line = rest.trim_start();
                    block = false;
                } else if let Some(rest) = line.strip_prefix("/*") {
                    block = true;
                    line = rest;
                } else if line.starts_with("//") {
                    break;
                } else {
                    return modern.map_or(separated, |expr| self.expression(expr));
                }
            }
        }
        modern.map_or(separated, |expr| self.expression(expr))
    }

    fn legacy(self, text: &str) -> Option<bool> {
        if text.is_empty() || text.len() > 4096 {
            return None;
        }
        let mut result = Some(false);
        for clause in text.split_whitespace() {
            let mut value = Some(true);
            for term in clause.split(',') {
                let name = term.strip_prefix('!').unwrap_or(term);
                if name.is_empty() || !name.chars().all(valid_tag) {
                    return None;
                }
                value = combine(
                    value,
                    self.tag(name).map(|v| v != term.starts_with('!')),
                    true,
                );
            }
            result = combine(result, value, false);
        }
        result
    }

    fn expression(self, text: &str) -> Option<bool> {
        if text.len() > 4096 {
            return None;
        }
        let mut parser = Parser {
            target: self,
            rest: text,
        };
        let value = parser.or(0).ok()?;
        if parser.rest.trim().is_empty() {
            value
        } else {
            None
        }
    }
}

fn directive<'a>(line: &'a str, prefix: &str) -> Option<&'a str> {
    let rest = line.strip_prefix(prefix)?;
    (rest.is_empty() || rest.starts_with(char::is_whitespace)).then(|| rest.trim())
}

fn valid_tag(c: char) -> bool {
    c == '_' || c == '.' || c.is_alphanumeric()
}

/// Distinguish an unknown tag (which can be masked by a known alternative)
/// from malformed input, which makes the whole condition uncertain.
struct Parser<'a> {
    target: GoTarget,
    rest: &'a str,
}
type Expr = Result<Option<bool>, ()>;

impl Parser<'_> {
    fn eat(&mut self, token: &str) -> bool {
        self.rest = self.rest.trim_start();
        if let Some(rest) = self.rest.strip_prefix(token) {
            self.rest = rest;
            true
        } else {
            false
        }
    }

    fn or(&mut self, depth: usize) -> Expr {
        let mut value = self.and(depth)?;
        while self.eat("||") {
            value = combine(value, self.and(depth)?, false);
        }
        Ok(value)
    }

    fn and(&mut self, depth: usize) -> Expr {
        let mut value = self.atom(depth)?;
        while self.eat("&&") {
            value = combine(value, self.atom(depth)?, true);
        }
        Ok(value)
    }

    fn atom(&mut self, depth: usize) -> Expr {
        let negate = self.eat("!");
        let value = if self.eat("(") {
            if depth >= 64 {
                return Err(());
            }
            let value = self.or(depth + 1)?;
            if !self.eat(")") {
                return Err(());
            }
            value
        } else {
            let n = self.rest.find(|c| !valid_tag(c)).unwrap_or(self.rest.len());
            if n == 0 {
                return Err(());
            }
            let (tag, rest) = self.rest.split_at(n);
            self.rest = rest;
            self.target.tag(tag)
        };
        Ok(value.map(|v| v != negate))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filenames_are_component_aware_and_do_not_treat_unix_as_an_os() {
        let windows = "windows/amd64".parse::<GoTarget>().unwrap();
        for path in [
            "linux.go",
            "x_unix.go",
            "x_windows_amd64.go",
            "x_windows.go",
            "windows_amd64.go",
        ] {
            assert_eq!(windows.filename(path), Some(true), "{path}");
        }
        for path in [
            "x_windows_arm64.go",
            "x_linux_amd64.go",
            "x_linux.go",
            "x_linux.v1.go",
            "x_windows_test.go",
            "dir/_a.go",
            "dir/.demo.go",
            "demo.rs",
        ] {
            assert_eq!(windows.filename(path), Some(false), "{path}");
        }
        let linux = "linux".parse::<GoTarget>().unwrap();
        assert_eq!(linux.filename("x_windows_amd64.go"), Some(false));
        assert_eq!(linux.filename("x_amd64.go"), None);
        for (system, alias) in [
            ("android", "linux"),
            ("ios", "darwin"),
            ("illumos", "solaris"),
        ] {
            let target: GoTarget = system.parse().unwrap();
            assert_eq!(target.tag(alias), Some(true));
            assert_eq!(target.filename(&format!("x_{alias}.go")), Some(true));
            assert_eq!(alias.parse::<GoTarget>().unwrap().tag(system), Some(false));
        }
        for invalid in ["", "unix", "linux/", "windows/missing", "linux/amd64/extra"] {
            assert!(invalid.parse::<GoTarget>().is_err());
        }
    }

    #[test]
    fn directives_use_go_precedence_and_propagate_unknowns() {
        let linux = "linux/amd64".parse::<GoTarget>().unwrap();
        for (expr, expected) in [
            ("unix || (js && wasm) || wasip1", Some(true)),
            ("linux || windows && arm64", Some(true)),
            ("(linux || windows) && arm64", Some(false)),
            ("linux && !(windows || !amd64)", Some(true)),
            ("windows && cgo", Some(false)),
            ("!custom || linux", Some(true)),
            ("linux && cgo", None),
            ("go1.22", None),
            ("linux || !", None),
            ("!(!linux", None),
            ("!!linux", None),
            ("linux || go1.2 xyz", None),
        ] {
            assert_eq!(
                linux.header(&format!("// license\n\n//go:build {expr}\n\npackage p")),
                expected,
                "{expr}"
            );
        }
        assert_eq!(linux.expression(&"(".repeat(4100)), None);
        assert_eq!(linux.expression(&"(".repeat(70)), None);
        assert_eq!(
            linux.header("//go:build unix\n//go:build linux\npackage p"),
            None
        );
        assert_eq!(
            linux.header("// +build linux,amd64 darwin\n// +build !windows\n\npackage p"),
            Some(true)
        );
        assert_eq!(
            linux.header("// +build darwin windows\n\npackage p"),
            Some(false)
        );
        assert_eq!(linux.header("// +build windows\npackage p"), Some(true));
        assert_eq!(
            linux.header("//go:build linux\n// +build windows\n\npackage p"),
            Some(true)
        );
        assert_eq!(
            linux.header("/*\n//go:build windows\n*/\npackage p\n//go:build darwin"),
            Some(true)
        );
    }

    #[test]
    fn implicit_cgo_and_missing_arch_are_reported_only_when_relevant() {
        let target = "linux".parse::<GoTarget>().unwrap();
        let mut report = ScanReport::new(true);
        assert!(!target.accepts("a.go", "package p\nimport \"C\"\n", &mut report));
        assert!(!target.accepts("b_amd64.go", "package p", &mut report));
        assert!(!target.accepts("c_amd64.go", "//go:build windows\npackage p", &mut report));
        assert!(target.accepts("d.go", "package p\nconst foo = \"C\"", &mut report));
        let coverage = report.coverage(false, 0);
        assert!(!coverage.complete);
        assert_eq!(coverage.unknown_build, 2);
        assert_eq!(coverage.skipped_paths[1].path, "b_amd64.go");
    }
}
