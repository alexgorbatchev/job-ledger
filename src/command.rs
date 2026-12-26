//! Which command lines are development jobs, and what to call them.
//!
//! Only the recognized name and file arguments are kept. Other arguments can hold
//! secrets, so they never leave this module.

use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Test,
    Check,
    Build,
    /// Runs until it is stopped, so its duration says nothing about its cost.
    Service,
    Other,
}

impl fmt::Display for Kind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Test => "test",
            Self::Check => "check",
            Self::Build => "build",
            Self::Service => "service",
            Self::Other => "other",
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Command {
    pub name: String,
    pub kind: Kind,
    /// The files or directories the command was pointed at.
    pub target: Option<String>,
}

const MOST_TARGETS: usize = 3;
const LONGEST_TARGET: usize = 160;

/// Tools recognized by their own name, however they were started.
const TOOLS: [(&str, Kind); 17] = [
    ("biome", Kind::Check),
    ("eslint", Kind::Check),
    ("golangci-lint", Kind::Check),
    ("gradle", Kind::Build),
    ("gradlew", Kind::Build),
    ("jest", Kind::Test),
    ("mypy", Kind::Check),
    ("oxfmt", Kind::Check),
    ("oxlint", Kind::Check),
    ("playwright", Kind::Test),
    ("pytest", Kind::Test),
    ("ruff", Kind::Check),
    ("ts-unused", Kind::Check),
    ("tsc", Kind::Check),
    ("tsgo", Kind::Check),
    ("vitest", Kind::Test),
    ("xcodebuild", Kind::Build),
];

const INTERPRETERS: [&str; 5] = ["bun", "node", "python", "python3", "java"];

/// Recognizes a command line; `None` means it is not a development job.
pub fn recognize(arguments: &[String]) -> Option<Command> {
    let program = file_name(arguments.first()?);
    let rest = &arguments[1..];
    if let Some(command) = tool(program, rest) {
        return Some(command);
    }
    if INTERPRETERS.contains(&program) {
        // `node …/bin/vitest`, `python -m pytest`
        let script = rest.iter().position(|argument| !argument.starts_with('-'));
        if let Some(at) = script
            && let Some(command) = tool(file_name(&rest[at]), &rest[at + 1..])
        {
            return Some(command);
        }
    }
    let words: Vec<&str> = rest
        .iter()
        .map(String::as_str)
        .filter(|argument| !argument.starts_with('-') && !argument.starts_with('+'))
        .collect();
    let first = words.first().copied();
    // A script is what runs, not what it was pointed at.
    let itself = match (program, first) {
        ("bun" | "npm" | "pnpm", Some("run")) => words.get(1).copied(),
        ("bun", first) => first,
        _ => None,
    };
    // Cargo is given folders to work in, never the test files to run.
    let files = if program == "cargo" { &[] } else { rest };
    let (name, kind) = match (program, first) {
        ("just" | "make", None) => (program.to_owned(), Kind::Other),
        ("just" | "make", Some(first)) => recipe(program, first, words.get(1).copied())?,
        ("cargo", Some(verb)) => (format!("cargo {verb}"), cargo(verb)?),
        ("go", Some(verb @ "test")) => (format!("go {verb}"), Kind::Test),
        ("go", Some(verb @ "vet")) => (format!("go {verb}"), Kind::Check),
        ("go", Some(verb @ ("build" | "install"))) => (format!("go {verb}"), Kind::Build),
        ("bun", Some("test")) => ("bun test".into(), Kind::Test),
        ("bun", Some("build")) => ("bun build".into(), Kind::Build),
        ("bun" | "npm" | "pnpm", Some("run")) => script(program, words.get(1)?)?,
        ("npm" | "pnpm", Some("test")) => (format!("{program} test"), Kind::Test),
        ("bun", Some(first)) => script(program, first)?,
        _ => return None,
    };
    Some(Command {
        name,
        kind: if watches(rest) { Kind::Service } else { kind },
        target: target(files.iter().filter(|word| Some(word.as_str()) != itself)),
    })
}

fn tool(name: &str, rest: &[String]) -> Option<Command> {
    let name = name
        .trim_end_matches(".js")
        .trim_end_matches(".mjs")
        .trim_end_matches(".cjs");
    let (name, kind) = TOOLS.iter().find(|(tool, _)| *tool == name)?;
    Some(Command {
        name: (*name).to_owned(),
        kind: if watches(rest) { Kind::Service } else { *kind },
        target: target(rest.iter()),
    })
}

fn recipe(program: &str, first: &str, second: Option<&str>) -> Option<(String, Kind)> {
    if !plain(first) {
        return None;
    }
    let kind = kind_of(first);
    // `just <module> <recipe>`: the module alone says nothing about the work.
    if kind == Kind::Other
        && let Some(second) = second.filter(|second| plain(second))
        && kind_of(second) != Kind::Other
    {
        return Some((format!("{program} {first} {second}"), kind_of(second)));
    }
    Some((format!("{program} {first}"), kind))
}

fn script(program: &str, argument: &str) -> Option<(String, Kind)> {
    let name = file_name(argument);
    let kind = kind_of(name);
    (plain(name) && kind != Kind::Other).then(|| (format!("{program} {name}"), kind))
}

fn cargo(verb: &str) -> Option<Kind> {
    Some(match verb {
        "test" | "nextest" | "llvm-cov" | "bench" => Kind::Test,
        "check" | "clippy" | "fmt" | "doc" => Kind::Check,
        "build" | "install" | "package" => Kind::Build,
        "run" => Kind::Other,
        _ => return None,
    })
}

fn kind_of(name: &str) -> Kind {
    let name = name.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|word| name.contains(word));
    let part = |words: &[&str]| {
        name.split(|c: char| !c.is_ascii_alphanumeric())
            .any(|part| words.contains(&part))
    };
    if part(&["dev", "serve", "server", "watch", "start", "storybook"]) {
        Kind::Service
    } else if has(&["test", "e2e", "coverage", "spec"]) {
        Kind::Test
    } else if has(&["check", "verify", "lint", "gate", "clippy"]) || part(&["ci", "fmt", "format"])
    {
        Kind::Check
    } else if has(&["build", "compile", "bundle", "release"]) || part(&["package"]) {
        Kind::Build
    } else {
        Kind::Other
    }
}

fn watches(arguments: &[String]) -> bool {
    arguments
        .iter()
        .any(|argument| matches!(argument.as_str(), "--watch" | "--hot"))
}

fn plain(word: &str) -> bool {
    !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_:.".contains(c))
}

/// Arguments that name files. Values such as `KEY=…` and URLs are never kept.
fn target<'a>(arguments: impl Iterator<Item = &'a String>) -> Option<String> {
    let files: Vec<&str> = arguments
        .map(String::as_str)
        .filter(|argument| {
            !argument.starts_with('-')
                && argument.len() <= LONGEST_TARGET
                && (argument.contains('/')
                    || argument.contains(".test.")
                    || argument.contains(".spec."))
                && argument
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_./[]()*@".contains(c))
        })
        .collect();
    let named = files
        .iter()
        .take(MOST_TARGETS)
        .map(|file| file.trim_start_matches("./"))
        .collect::<Vec<_>>()
        .join(" ");
    match files.len() {
        0 => None,
        count if count > MOST_TARGETS => Some(format!("{named} +{}", count - MOST_TARGETS)),
        _ => Some(named),
    }
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recognized(line: &str) -> Option<(String, Kind, Option<String>)> {
        let arguments: Vec<String> = line.split(' ').map(str::to_owned).collect();
        recognize(&arguments).map(|command| (command.name, command.kind, command.target))
    }

    #[test]
    fn names_the_jobs_people_wait_for() {
        for (line, name, kind) in [
            ("/x/bin/just check", "just check", Kind::Check),
            ("just --quiet test-browser", "just test-browser", Kind::Test),
            ("just web check", "just web check", Kind::Check),
            ("just", "just", Kind::Other),
            ("just glossary", "just glossary", Kind::Other),
            ("just dev", "just dev", Kind::Service),
            ("make build", "make build", Kind::Build),
            (
                "cargo +nightly clippy --all-targets",
                "cargo clippy",
                Kind::Check,
            ),
            ("cargo llvm-cov", "cargo llvm-cov", Kind::Test),
            ("cargo run", "cargo run", Kind::Other),
            ("go test ./...", "go test", Kind::Test),
            ("go vet", "go vet", Kind::Check),
            ("go build", "go build", Kind::Build),
            ("bun test --timeout=5", "bun test", Kind::Test),
            ("bun build", "bun build", Kind::Build),
            ("bun run typecheck", "bun typecheck", Kind::Check),
            (
                "bun scripts/lib/remoteGate.ts --jobs 2",
                "bun remoteGate.ts",
                Kind::Check,
            ),
            ("npm test", "npm test", Kind::Test),
            ("node /p/node_modules/.bin/vitest run", "vitest", Kind::Test),
            ("node /p/typescript/bin/tsc -p .", "tsc", Kind::Check),
            ("python3 -m pytest", "pytest", Kind::Test),
            ("bun server.ts --port 1", "bun server.ts", Kind::Service),
            ("bun test --watch", "bun test", Kind::Service),
            ("vitest --watch", "vitest", Kind::Service),
        ] {
            let found = recognized(line).unwrap_or_else(|| panic!("{line} is not recognized"));
            assert_eq!((found.0.as_str(), found.1), (name, kind), "{line}");
        }
    }

    #[test]
    fn tells_a_script_from_the_files_it_is_given() {
        let target = |line| recognized(line).unwrap().2;
        assert_eq!(target("bun scripts/gate.ts --jobs 2"), None);
        assert_eq!(target("bun run scripts/gate.ts"), None);
        assert_eq!(target("cargo test --manifest-path native/Cargo.toml"), None);
        assert_eq!(
            target("bun scripts/check.ts src/a.ts").as_deref(),
            Some("src/a.ts")
        );
    }

    #[test]
    fn ignores_everything_else() {
        for line in [
            "",
            "bash -c test",
            "node server.js",
            "cargo metadata",
            "go env",
            "bun notes.ts",
            "npm install",
            "git status",
            "bun run $(x)",
            "just a=b",
        ] {
            assert_eq!(recognized(line), None, "{line}");
        }
        assert_eq!(recognize(&[]), None);
    }

    #[test]
    fn keeps_file_arguments_and_nothing_that_could_be_secret() {
        assert_eq!(
            recognized("bun test ./src/a.test.ts --token abc/def=1 API=x/y https://u:p@h/x")
                .unwrap()
                .2,
            Some("src/a.test.ts".into())
        );
        assert_eq!(
            recognized("bun test a/1 a/2 a/3 a/4 a/5").unwrap().2,
            Some("a/1 a/2 a/3 +2".into())
        );
        assert_eq!(recognized("bun test name").unwrap().2, None);
    }

    #[test]
    fn prints_each_kind_in_lowercase() {
        let names = [
            Kind::Test,
            Kind::Check,
            Kind::Build,
            Kind::Service,
            Kind::Other,
        ]
        .map(|kind| kind.to_string());
        assert_eq!(names, ["test", "check", "build", "service", "other"]);
    }
}
