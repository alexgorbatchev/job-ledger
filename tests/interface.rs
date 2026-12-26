mod common;

use cli_command_kit::{Mode, skill_omissions};
use common::Database;
use job_ledger::{cli, spool::Batch, store::Store};
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    fs,
    time::{SystemTime, UNIX_EPOCH},
};

fn run(arguments: &[&str], mode: Mode) -> (i32, String, String) {
    let (mut output, mut errors) = (Vec::new(), Vec::new());
    let arguments = std::iter::once("job-ledger")
        .chain(arguments.iter().copied())
        .map(OsString::from);
    let status = cli::run(arguments, mode, &mut output, &mut errors);
    (
        status,
        String::from_utf8(output).unwrap(),
        String::from_utf8(errors).unwrap(),
    )
}

#[test]
fn the_skill_covers_the_whole_interface() {
    let skill = fs::read_to_string("skills/job-ledger/SKILL.md").unwrap();
    let missing = skill_omissions(&cli::definition(), &cli::help_options().unwrap(), &skill);
    assert!(missing.is_empty(), "{missing:?}");
    assert!(skill.contains("\nname: job-ledger\n"));
}

#[test]
fn prints_help_version_skill_and_completion() {
    let (status, output, _) = run(&["--help"], Mode::Agent);
    assert_eq!(status, 0);
    assert!(
        output.starts_with("ALERT: Agents must read `AGENT=1 job-ledger skill`"),
        "{output}"
    );
    assert!(
        run(&["job", "cost", "--help"], Mode::Human)
            .1
            .contains("--since")
    );
    assert_eq!(
        run(&["--version"], Mode::Human).1.trim(),
        concat!("job-ledger ", env!("CARGO_PKG_VERSION"))
    );
    assert_eq!(
        run(&["skill"], Mode::Human).1,
        run(&["skill"], Mode::Agent).1
    );
    assert!(
        run(&["completion", "zsh"], Mode::Human)
            .1
            .contains("#compdef job-ledger")
    );
}

#[test]
fn explains_mistakes() {
    let (status, _, errors) = run(&["job", "list", "--since", "soon"], Mode::Human);
    assert!(status == 2 && errors.contains("m, h, d or w"), "{errors}");
    for (mode, tag) in [(Mode::Agent, "ERR: "), (Mode::Human, "[ERROR] ")] {
        let (status, output, errors) = run(&["job", "list", "--config", "/nonexistent.toml"], mode);
        assert_eq!((status, output.as_str()), (1, ""));
        assert!(
            errors.starts_with(tag) && errors.contains("/nonexistent.toml"),
            "{errors}"
        );
    }
    assert_eq!(
        run(
            &["recorder", "serve", "--config", "/nonexistent.toml"],
            Mode::Agent
        )
        .0,
        1
    );
}

#[test]
fn reports_costs_and_runs() {
    let Some(database) = Database::new("interface") else {
        return;
    };
    let temp = tempfile::tempdir().unwrap();
    let config = temp.path().join("c.toml");
    fs::write(&config, format!("database = {:?}\n", database.url)).unwrap();
    let config = config.to_str().unwrap();
    let mut store = Store::connect(&database.url).unwrap();
    store.prepare(400).unwrap();
    assert_eq!(
        run(&["job", "list", "--config", config], Mode::Human).1,
        "Nothing recorded.\n"
    );
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    let jobs: Vec<Value> = [(0, 0, false), (1, 2, false), (2, -1, false), (3, 0, true)]
        .into_iter()
        .map(|(id, code, running)| {
            json!({
                "id": id.to_string(), "host": "server", "name": "bun test", "kind": "test",
                "target": "src/a.test.ts", "project": "studio", "directory": "", "seconds": 90.0,
                "started_at": now - f64::from(id), "cpu_seconds": 180.0,
                "peak_rss_bytes": 2_000_000_000u64, "read_bytes": 0, "written_bytes": 5_000_000,
                "processes": 3, "running": running, "exit_code": (!running).then_some(code),
                "complete": true,
            })
        })
        .collect();
    let batch: Batch =
        serde_json::from_value(json!({"jobs": jobs, "relay_jobs": [], "filesystems": []})).unwrap();
    store.write(&batch).unwrap();
    let costs = run(&["job", "cost", "--config", config], Mode::Agent).1;
    assert_eq!(
        costs,
        "command\truns\tfailed\tmedian\tp95\ttotal\tcores\tpeak_memory\twritten\nbun test\t4\t2\t90s\t90s\t6m\t2.0\t2.0GB\t20MB\n"
    );
    for (by, key) in [("project", "studio"), ("target", "src/a.test.ts")] {
        assert!(
            run(
                &["job", "cost", "--by", by, "--config", config],
                Mode::Agent
            )
            .1
            .contains(key)
        );
    }
    let list = run(&["job", "list", "--config", config], Mode::Agent).1;
    let results: Vec<&str> = list
        .lines()
        .skip(1)
        .map(|line| line.split('\t').nth(5).unwrap())
        .collect();
    assert_eq!(results, ["ok", "exit 2", "unknown", "running"]);
    assert!(
        run(&["job", "list", "--config", config], Mode::Human)
            .1
            .contains("peak memory")
    );
    let since = ["disk", "usage", "--since", "1h", "--config", config];
    let directories: Vec<Value> = [(90_000.0, 9_000_000_000u64), (60.0, 5_000_000_000)]
        .into_iter()
        .map(|(age, bytes)| {
            json!({
                "host": "server", "at": now - age, "area": "checkouts", "path": "/w/studio",
                "project": "studio", "workspace": null, "bytes": bytes,
                "rebuildable_bytes": 1_000_000_000,
            })
        })
        .collect();
    let batch = json!({
        "jobs": [], "relay_jobs": [], "filesystems": [], "directories": directories,
    });
    store
        .write(&serde_json::from_value(batch).unwrap())
        .unwrap();
    assert!(run(&since, Mode::Agent).1.ends_with("\tunknown\n"));
    for (by, key) in [
        ("area", "checkouts"),
        ("project", "studio"),
        ("path", "/w/studio"),
    ] {
        assert_eq!(
            run(
                &["disk", "usage", "--by", by, "--config", config],
                Mode::Agent
            )
            .1,
            format!("host\t{by}\tsize\trebuildable\tgrown\nserver\t{key}\t5.0GB\t1.0GB\t-4.0GB\n")
        );
    }
}
