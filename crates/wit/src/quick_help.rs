//! First contact fits in a few lines. Clap still owns the full reference,
//! parse errors and any invocation with operands (including literal "-h").
use clap::Command;

const EXAMPLES: &[(&str, &str)] = &[
    (
        "",
        "wit rg --backend memory -n 'def get' psf/requests src/requests",
    ),
    (
        "dep",
        "wit dep crossterm openai/codex --from codex-rs/Cargo.lock -- rg -n enable_raw_mode src/terminal.rs",
    ),
    ("search", "wit search -p ratatui -l Rust --limit 5"),
    ("branches", "wit branches --backend memory pallets/flask"),
    ("cache", "wit cache --ref main ratatui/ratatui"),
    (
        "session",
        "printf '%s\\n' 'rg Flask src/flask/app.py' 'head src/flask/app.py' | wit session pallets/flask",
    ),
    (
        "tree",
        "wit tree --backend memory torvalds/linux rust/kernel/sync",
    ),
    ("ls", "wit ls --backend memory -l psf/requests src/requests"),
    (
        "cat",
        "wit cat --backend memory --ranges pallets/flask src/flask/app.py:228-229 tests/test_basic.py:1089-1097",
    ),
    (
        "rg",
        "wit rg --backend memory -W 'Did you mean this' spf13/cobra command.go",
    ),
    (
        "sed",
        "wit sed --backend memory -n '1,5p' octocat/Hello-World README",
    ),
    (
        "head",
        "wit head --backend memory -n 5 octocat/Hello-World README",
    ),
    (
        "tail",
        "wit tail --backend memory -n 5 octocat/Hello-World README",
    ),
    (
        "ast",
        "wit ast symbols --backend memory --name '^Flask$' pallets/flask src/flask/app.py",
    ),
    (
        "ast symbols",
        "wit ast symbols --backend memory --source --name '^should_strip_auth$' psf/requests src/requests/sessions.py",
    ),
    (
        "ast query",
        "wit ast query --backend memory '(function_definition name: (identifier) @name)' pallets/flask src/flask/app.py",
    ),
    ("skill", "wit skill load"),
    ("skill load", "wit skill load"),
    ("skill install", "wit skill install --path ./skills"),
    ("mcp", "wit mcp --transport stdio --mode direct"),
];

pub(super) fn brief(root: &Command, args: &[String]) -> Option<String> {
    let path = if args.is_empty() {
        args
    } else {
        let (flag, path) = args.split_last()?;
        if flag != "-h" {
            return None;
        }
        path
    };

    let mut cmd = root;
    let mut names = Vec::new();
    for part in path {
        cmd = cmd.find_subcommand(part)?;
        names.push(cmd.get_name());
    }
    let name = names.join(" ");
    let index = wit_contracts::navigation::example(&name, EXAMPLES)?;
    let about = if path.is_empty() {
        "Use --backend memory for public GitHub without cloning. Default is disk.\nTry wit COMMAND -h with rg, ast, tree, cat, session or search.".to_owned()
    } else {
        cmd.get_about()?.to_string()
    };
    let reference = if name.is_empty() {
        "wit".to_owned()
    } else {
        format!("wit {name}")
    };
    Some(format!(
        "{about}\n{}\nFull help: {reference} --help",
        EXAMPLES[index].1
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_example_parses_without_running_the_command() {
        for (name, example) in EXAMPLES {
            let cli = example.rsplit_once(" | ").map_or(*example, |(_, s)| s);
            let words = shell_words::split(cli).unwrap();
            super::super::cli_command()
                .try_get_matches_from(words)
                .unwrap_or_else(|error| panic!("bad {name} example: {error}"));
        }
    }
}
