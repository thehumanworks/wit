//! Map Python traceback locations to immutable repository files. The pasted
//! text is used locally for selection and comparison only. Never open a local
//! filename from it or return a line contradicted by the quoted source.
use crate::evidence::Snippet;
use std::collections::HashMap;
use wit_contracts::navigation::frame;

pub const MAX_INPUT: usize = 64 * 1024;
const MAX_FRAMES: usize = 128;

pub struct Traceback {
    pub reference: String,
    frames: Vec<Frame>,
    override_version: Option<String>,
}

struct Frame {
    group: usize,
    file: String,
    installed: bool,
    line: usize,
    source: Option<String>,
    location: Option<Location>,
}

impl Frame {
    // Installed packages and src/ layouts expose a package name, while
    // two arbitrary absolute paths may only share a local directory.
    fn package(&self) -> Option<&str> {
        let file = self
            .file
            .rsplit_once("/src/")
            .map(|(_, s)| s)
            .or_else(|| self.file.strip_prefix("src/"))
            .unwrap_or(&self.file);
        let (name, _) = file.split_once('/')?;
        (!name.is_empty() && !name.contains(':')).then_some(name)
    }
}

struct Location {
    path: String,
    oid: String,
    matches: usize,
    priority: u8,
}

fn version(s: &str) -> bool {
    let digits = s.strip_prefix('v').unwrap_or(s);
    s.len() <= 64
        && (2..=4).contains(&digits.split('.').count())
        && digits
            .split('.')
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

impl Traceback {
    /// Accept a tag inferred only from an unambiguous exact package version.
    /// A generic Python or unrelated dependency version is never a fallback.
    pub fn parse(input: &str, repo: &str, requested: Option<&str>) -> Result<Self, String> {
        if input.len() > MAX_INPUT {
            return Err("traceback exceeds 64 KiB".into());
        }
        let package = repo.rsplit('/').next().unwrap_or(repo);
        let mut frames = Vec::new();
        let mut group = 0;
        let mut reported = None;
        let mut lines = input.lines().peekable();
        while let Some(raw) = lines.next() {
            let line = raw.trim();
            if line.starts_with("Traceback (most recent call last)") {
                group += 1;
                continue;
            }
            if let Some((key, value)) = line.split_once(':').or_else(|| line.split_once("=="))
                && key.trim().eq_ignore_ascii_case(package)
                && version(value.trim())
            {
                let value = value.trim();
                if reported.is_some_and(|v| v != value) && requested.is_none() {
                    return Err(
                        "multiple reported versions, specify a release tag or commit".into(),
                    );
                }
                reported = Some(value);
            }
            let Some((file, tail)) = line
                .strip_prefix("File \"")
                .and_then(|s| s.rsplit_once("\", line "))
            else {
                continue;
            };
            if !file.ends_with(".py") {
                continue;
            }
            if frames.len() >= MAX_FRAMES {
                return Err("traceback exceeds 128 Python frames".into());
            }
            let number = tail
                .split(',')
                .next()
                .unwrap_or_default()
                .trim()
                .parse::<usize>()
                .map_err(|_| "invalid traceback line number")?;
            let file = file.replace('\\', "/");
            let mut relative = file.trim_start_matches("./");
            let mut installed = false;
            for prefix in ["site-packages/", "dist-packages/"] {
                if let Some((base, path)) = file.rsplit_once(prefix)
                    && (base.is_empty() || base.ends_with('/'))
                {
                    relative = path;
                    installed = true;
                    break;
                }
            }
            let indent = raw.len() - raw.trim_start().len();
            let source = lines
                .peek()
                .filter(|s| s.len() - s.trim_start().len() > indent)
                .map(|s| s.trim())
                .filter(|s| !s.is_empty() && !s.starts_with("File \"") && !s.starts_with('^'))
                .map(str::to_owned);
            frames.push(Frame {
                group,
                file: relative.into(),
                installed,
                line: number,
                source,
                location: None,
            });
        }
        if frames.is_empty() {
            return Err("no Python traceback frames found".into());
        }
        let name = requested.map(str::trim).or(reported)
            .filter(|s| !s.is_empty() && *s != "HEAD")
            .ok_or("specify a release tag or commit (--ref or owner/repo@ref), or include the package version")?;
        let reference = if version(name) {
            format!("refs/tags/{name}")
        } else {
            name.to_owned()
        };
        let tag = name.strip_prefix("refs/tags/").unwrap_or(name);
        let override_version = reported
            .filter(|v| v.trim_start_matches('v') != tag.trim_start_matches('v'))
            .map(str::to_owned);
        Ok(Self {
            reference,
            frames,
            override_version,
        })
    }

    /// Prefer an exact source path over a shorter suffix. Installed packages
    /// can live under src/ or any monorepo root. Equal candidates stay ambiguous.
    pub fn consider(&mut self, path: &str, oid: &str) {
        if !path.ends_with(".py") {
            return;
        }
        for frame in &mut self.frames {
            let ends_with = |s: &str, suffix: &str| {
                s == suffix
                    || s.strip_suffix(suffix)
                        .is_some_and(|base| base.ends_with('/'))
            };
            let priority = if frame.installed {
                if !ends_with(path, &frame.file) {
                    continue;
                }
                1
            } else if frame.file == path {
                3
            } else if path.contains('/') && ends_with(&frame.file, path) {
                2
            } else if let Some(pkg) = path.strip_prefix("src/")
                && (pkg.contains('/') || frame.file == pkg)
                && ends_with(&frame.file, pkg)
            {
                1
            } else {
                continue;
            };
            if let Some(site) = &mut frame.location
                && site.priority >= priority
            {
                site.matches += usize::from(site.priority == priority);
                continue;
            }
            frame.location = Some(Location {
                path: path.into(),
                oid: oid.into(),
                matches: 1,
                priority,
            });
        }
    }

    pub async fn resolve<F, Fut>(self, mut read: F) -> Result<Vec<Snippet>, String>
    where
        F: FnMut(String, String) -> Fut,
        Fut: Future<Output = Result<String, String>>,
    {
        let mut matched = self
            .frames
            .iter()
            .enumerate()
            .rev()
            .filter_map(|(i, f)| Some((i, f, f.location.as_ref()?)));
        let site = matched
            .next()
            .ok_or("no repository file matches the traceback at this revision")?;
        if let Some(package) = site.1.package()
            && self.frames[site.0 + 1..]
                .iter()
                .any(|later| later.group == site.1.group && later.package() == Some(package))
        {
            return Err("uncertain last repo frame, a later file in the same package is missing at this revision".into());
        }
        let caller = matched.next().filter(|(_, f, _)| f.group == site.1.group);
        let mut files = HashMap::new();
        let mut items: Vec<Snippet> = Vec::new();
        for (i, f, loc) in std::iter::once(site).chain(caller) {
            let role = if i == site.0 {
                "last repo frame"
            } else if i + 1 == site.0 {
                "caller"
            } else {
                "previous repo frame"
            };
            if loc.matches != 1 {
                let msg = format!("uncertain {role}, {} paths match", loc.matches);
                if let Some(first) = items.first_mut() {
                    first.label.push_str(&format!(", {msg}"));
                    break;
                }
                return Err(msg);
            }
            if !files.contains_key(&loc.path) {
                files.insert(
                    loc.path.clone(),
                    read(loc.path.clone(), loc.oid.clone()).await?,
                );
            }
            let lines = files[&loc.path].lines().collect::<Vec<_>>();
            let agrees = f
                .line
                .checked_sub(1)
                .and_then(|i| lines.get(i))
                .is_some_and(|line| {
                    !line.trim().is_empty() && f.source.as_ref().is_none_or(|s| s == line.trim())
                });
            let Some(range) = frame(loc.matches, agrees, f.line, lines.len(), 2) else {
                let msg =
                    format!("uncertain {role}, line absent, blank or different at this revision");
                if let Some(first) = items.first_mut() {
                    first.label.push_str(&format!(", {msg}"));
                    break;
                }
                return Err(msg);
            };
            let mut label = format!("{role}, line {}", f.line);
            if f.source.is_none() {
                label.push_str(", unverified (no quoted source)");
            }
            if i == site.0 && caller.is_none() {
                label.push_str(", no repo caller matched");
            }
            if let Some(version) = &self.override_version {
                label.push_str(&format!(", explicit ref overrides reported {version}"));
            }
            items.push(Snippet::new(&loc.path, &loc.oid, &lines, range, label));
        }
        Ok(items)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::ready;

    const REPORT: &str = r#"click: 8.1.7
  File "C:\env\Lib\site-packages\click\types.py", line 2, in caller
    return invoke()
  File "/env/lib/dist-packages/click/types.py", line 4, in invoke
    call()
  File "/python/pathlib.py", line 34, in call
    resolve(path)
Traceback (most recent call last):
  File "unrelated.py", line 1, in run
    test()
"#;

    #[tokio::test]
    async fn installed_frames_use_the_reported_tag_and_read_one_file_once() {
        let mut trace = Traceback::parse(REPORT, "pallets/click", None).unwrap();
        assert_eq!(trace.reference, "refs/tags/8.1.7");
        for path in [
            "src/click/types.py",
            "fakeclick/types.py",
            "pathlib.py",
            "src/other/types.py",
        ] {
            trace.consider(path, "oid");
        }
        let mut reads = 0;
        let items = trace
            .resolve(|path, _| {
                assert_eq!(path, "src/click/types.py");
                reads += 1;
                ready(Ok(
                    "def caller():\n    return invoke()\ndef invoke():\n    call()\n".into(),
                ))
            })
            .await
            .unwrap();
        assert_eq!(reads, 1);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].label, "last repo frame, line 4");
        assert_eq!(items[1].label, "caller, line 2");
        assert_eq!((items[0].start, items[0].end()), (2, 4));
    }

    #[tokio::test]
    async fn wrong_or_ambiguous_revisions_cannot_create_citations() {
        for source in ["one\n", "one\ntwo\nthree\n\n", "one\ntwo\nthree\nwrong()"] {
            let mut trace = Traceback::parse(REPORT, "pallets/click", Some("main")).unwrap();
            trace.consider("src/click/types.py", "");
            let err = trace
                .resolve(|_, _| ready(Ok(source.to_owned())))
                .await
                .unwrap_err();
            assert!(err.contains("uncertain") && !err.contains("site-packages"));
        }
        let mut trace = Traceback::parse(REPORT, "pallets/click", None).unwrap();
        trace.consider("src/click/types.py", "");
        trace.consider("old/click/types.py", "");
        let err = trace
            .resolve(|_, _| ready(Err("unexpected read".into())))
            .await
            .unwrap_err();
        assert!(err.contains("2 paths match"));
    }

    #[tokio::test]
    async fn distinct_tracebacks_cannot_supply_each_others_callers() {
        let mut trace = Traceback::parse(
            "File \"a.py\", line 1\nTraceback (most recent call last):\nFile \"b.py\", line 1",
            "x/y",
            Some("v1"),
        )
        .unwrap();
        trace.consider("a.py", "a");
        trace.consider("b.py", "b");
        let items = trace.resolve(|path, _| ready(Ok(path))).await.unwrap();
        assert_eq!(items.len(), 1);
        assert!(items[0].label.contains("unverified"));
        assert!(items[0].label.contains("no repo caller"));
    }

    #[tokio::test]
    async fn a_missing_package_file_must_not_promote_the_caller_to_crash_site() {
        let mut trace = Traceback::parse(
            &REPORT.replace("click/types.py", "click/moved.py"),
            "pallets/click",
            None,
        )
        .unwrap();
        trace.consider("src/click/types.py", "");
        let err = trace
            .resolve(|_, _| ready(Err("unexpected read".into())))
            .await
            .unwrap_err();
        assert!(err.contains("later file"));
    }

    #[tokio::test]
    async fn contradictory_caller_is_not_cited_or_substituted() {
        let mut trace = Traceback::parse(REPORT, "pallets/click", None).unwrap();
        trace.consider("src/click/types.py", "");
        let items = trace
            .resolve(|_, _| ready(Ok("def new():\n    return 99\n\ncall()\n".to_owned())))
            .await
            .unwrap();
        assert_eq!(items.len(), 1);
        assert!(items[0].label.contains("uncertain caller"));
    }

    #[test]
    fn no_silent_fallback_or_unbounded_input() {
        let frame = "File \"src/pkg/file.py\", line 1";
        for input in [
            "Python: 3.12",
            "pkg: abc",
            "pkg: 1.2.3/other",
            "pkg: 1.0\npkg: 2.0",
            &"x".repeat(MAX_INPUT),
        ] {
            assert!(Traceback::parse(&format!("{input}\n{frame}"), "x/pkg", None).is_err());
        }
        assert!(Traceback::parse(&format!("{frame}\n").repeat(129), "x/pkg", Some("tag")).is_err());
        assert_eq!(
            Traceback::parse(&format!("pkg==1.2\n{frame}"), "x/pkg", None)
                .unwrap()
                .reference,
            "refs/tags/1.2"
        );
    }
}
