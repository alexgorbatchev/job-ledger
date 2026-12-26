mod common;

use common::Database;
use job_ledger::{
    command::Kind,
    disk::Directory,
    relay::RelayJob,
    spool::{Batch, FileSystem},
    store::{Filter, Group, Space, Store},
    tracker::{Job, Session},
};
use postgres::{Client, NoTls};
use std::time::{SystemTime, UNIX_EPOCH};

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

fn job(id: &str, name: &str, seconds: f64) -> Job {
    Job {
        id: id.into(),
        parent: None,
        host: "server".into(),
        name: name.into(),
        kind: Kind::Test,
        target: Some("src/a.test.ts".into()),
        project: Some("studio".into()),
        directory: String::new(),
        branch: Some("main".into()),
        workspace: None,
        session: Session::default(),
        started_at: now() - 60.0,
        seconds,
        cpu_seconds: seconds * 2.0,
        peak_rss_bytes: 1_000_000,
        read_bytes: 1,
        written_bytes: 5,
        processes: 1,
        running: false,
        exit_code: Some(0),
        complete: true,
    }
}

fn directory(at: f64, path: &str, bytes: u64) -> Directory {
    Directory {
        host: "server".into(),
        at,
        area: "checkouts".into(),
        path: path.into(),
        project: None,
        workspace: None,
        bytes,
        rebuildable_bytes: bytes / 2,
    }
}

fn week() -> Filter {
    Filter {
        since_seconds: 604_800.0,
        limit: 20,
        ..Filter::default()
    }
}

fn jobs(jobs: Vec<Job>) -> Batch {
    Batch {
        jobs,
        ..Batch::default()
    }
}

#[test]
fn replaces_a_running_job_once_and_never_reopens_it() {
    let Some(database) = Database::new("running") else {
        return;
    };
    let mut store = Store::connect(&database.url).unwrap();
    store.prepare(400).unwrap();
    store.prepare(400).unwrap();
    let running = Job {
        running: true,
        exit_code: None,
        ..job("1", "bun test", 5.0)
    };
    store.write(&jobs(vec![running.clone()])).unwrap();
    assert!(store.runs(&week()).unwrap()[0].running);
    let mut batch = jobs(vec![running.clone()]);
    batch.add_jobs(vec![Job {
        exit_code: Some(1),
        ..job("1", "bun test", 9.0)
    }]);
    store.write(&batch).unwrap();
    store.write(&jobs(vec![running])).unwrap();
    let runs = store.runs(&week()).unwrap();
    assert_eq!(
        (
            runs.len(),
            runs[0].seconds,
            runs[0].exit_code,
            runs[0].running
        ),
        (1, 9.0, Some(1), false)
    );
    // A recorder that died cannot keep its jobs running.
    Client::connect(&database.url, NoTls)
        .unwrap()
        .batch_execute("UPDATE jobs SET running = true, reported_at = now() - interval '6 minutes'")
        .unwrap();
    assert!(!store.runs(&week()).unwrap()[0].running);
}

#[test]
fn adds_up_costs_without_counting_nested_jobs_twice() {
    let Some(database) = Database::new("costs") else {
        return;
    };
    let mut store = Store::connect(&database.url).unwrap();
    store.prepare(400).unwrap();
    store
        .write(&jobs(vec![
            job("1", "just check", 12.0),
            Job {
                parent: Some("1".into()),
                ..job("2", "bun test", 4.0)
            },
            Job {
                parent: Some("1".into()),
                exit_code: Some(1),
                target: None,
                ..job("3", "bun test", 6.0)
            },
            Job {
                project: Some("other".into()),
                started_at: now() - 700_000.0,
                ..job("4", "bun test", 99.0)
            },
        ]))
        .unwrap();
    let projects = store.costs(Group::Project, &week()).unwrap();
    assert_eq!(
        (
            projects.len(),
            projects[0].key.as_str(),
            projects[0].cpu_seconds
        ),
        (1, "studio", 24.0)
    );
    let commands = store.costs(Group::Command, &week()).unwrap();
    assert_eq!(commands[1].key, "bun test");
    assert_eq!(
        (
            commands[1].runs,
            commands[1].failed,
            commands[1].median_seconds
        ),
        (2, 1, 5.0)
    );
    let targets = store
        .costs(
            Group::Target,
            &Filter {
                name: Some("bun test".into()),
                ..week()
            },
        )
        .unwrap();
    assert_eq!((targets.len(), targets[0].runs), (1, 1));
    assert!(
        store
            .costs(
                Group::Project,
                &Filter {
                    project: Some("none".into()),
                    ..week()
                }
            )
            .unwrap()
            .is_empty()
    );
}

#[test]
fn names_the_project_of_a_relay_workspace_and_forgets_old_records() {
    let Some(database) = Database::new("relay") else {
        return;
    };
    let mut store = Store::connect(&database.url).unwrap();
    store.prepare(400).unwrap();
    let relay = RelayJob {
        id: "r".into(),
        worker: Some("w".into()),
        workspace: Some("abc".into()),
        project: Some("studio".into()),
        name: "bun gate.ts".into(),
        kind: Kind::Check,
        state: "running".into(),
        exit_code: None,
        created_at: "2026-01-01T08:04:08.208307655Z".into(),
        updated_at: "2026-01-01T08:04:09-08:00".into(),
        queue_seconds: None,
        sync_seconds: None,
        execution_seconds: Some(1.5),
        from_worker: false,
    };
    let batch = Batch {
        jobs: vec![Job {
            project: None,
            workspace: Some("abc".into()),
            ..job("1", "bun test", 1.0)
        }],
        relay_jobs: vec![relay.clone()],
        filesystems: vec![FileSystem {
            host: "h".into(),
            mount: "/".into(),
            at: 0.0,
            size_bytes: 2,
            available_bytes: 1,
        }],
        directories: vec![directory(0.0, "/w/abc", 5)],
    };
    store.write(&batch).unwrap();
    store
        .write(&Batch {
            relay_jobs: vec![RelayJob {
                project: None,
                state: "failed".into(),
                ..relay
            }],
            ..batch
        })
        .unwrap();
    assert_eq!(store.runs(&week()).unwrap()[0].project, "studio");
    let state: String = Client::connect(&database.url, NoTls)
        .unwrap()
        .query_one("SELECT state FROM relay_jobs", &[])
        .unwrap()
        .get(0);
    assert_eq!(state, "failed");
    store.prepare(30).unwrap();
    let left: i64 = Client::connect(&database.url, NoTls)
        .unwrap()
        .query_one(
            "SELECT (SELECT count(*) FROM relay_jobs) + (SELECT count(*) FROM filesystems)
                + (SELECT count(*) FROM directories)",
            &[],
        )
        .unwrap()
        .get(0);
    assert_eq!(left, 0);
}

#[test]
fn prefers_the_record_of_the_coordinator_over_the_workers() {
    let Some(database) = Database::new("worker") else {
        return;
    };
    let mut store = Store::connect(&database.url).unwrap();
    store.prepare(400).unwrap();
    let theirs = RelayJob {
        id: "r1".into(),
        worker: Some("builder".into()),
        workspace: Some("abc".into()),
        project: Some("cli-go".into()),
        name: "bun test".into(),
        kind: Kind::Test,
        state: "succeeded".into(),
        exit_code: Some(0),
        created_at: "2026-12-26T08:00:00Z".into(),
        updated_at: "2026-12-26T08:00:30Z".into(),
        queue_seconds: None,
        sync_seconds: None,
        execution_seconds: None,
        from_worker: true,
    };
    let ours = RelayJob {
        project: Some("cli".into()),
        execution_seconds: Some(20.0),
        from_worker: false,
        ..theirs.clone()
    };
    let mut client = Client::connect(&database.url, NoTls).unwrap();
    for (relay, project, seconds) in [
        (&theirs, "cli-go", 30.0),
        (&ours, "cli", 20.0),
        (&theirs, "cli", 20.0),
    ] {
        store
            .write(&Batch {
                relay_jobs: vec![relay.clone()],
                ..Batch::default()
            })
            .unwrap();
        let row = client
            .query_one("SELECT project, execution_seconds FROM relay_jobs", &[])
            .unwrap();
        assert_eq!((row.get(0), row.get(1)), (project, seconds));
    }
}

#[test]
fn compares_disk_use_with_the_start_of_the_period() {
    let Some(database) = Database::new("space") else {
        return;
    };
    let mut store = Store::connect(&database.url).unwrap();
    store.prepare(400).unwrap();
    let (before, latest) = (now() - 90_000.0, now() - 60.0);
    let studio = |at, path, bytes| Directory {
        project: Some("studio".into()),
        ..directory(at, path, bytes)
    };
    let batch = Batch {
        directories: vec![
            studio(now() - 700_000.0, "/w/a", 1),
            studio(before, "/w/a", 100),
            studio(before, "/w/gone", 30),
            studio(before + 5_000.0, "/w/a", 900),
            studio(latest, "/w/a", 150),
            studio(latest, "/w/new", 60),
            Directory {
                host: "worker".into(),
                area: "caches".into(),
                ..directory(latest - 7.0, "/c", 80)
            },
        ],
        ..Batch::default()
    };
    store.write(&batch).unwrap();
    store.write(&batch).unwrap();
    let mut space = |group, project| -> Vec<(String, i64, i64, Option<i64>)> {
        store
            .space(group, project, 604_800.0, 20)
            .unwrap()
            .into_iter()
            .map(|found| {
                let key = format!("{} {}", found.host, found.key);
                (key, found.bytes, found.rebuildable_bytes, found.grown_bytes)
            })
            .collect()
    };
    let caches = ("worker caches".to_owned(), 80, 40, None);
    assert_eq!(
        space(Space::Area, None),
        [("server checkouts".into(), 210, 105, Some(80)), caches]
    );
    assert_eq!(space(Space::Project, None)[1].0, "worker none");
    assert_eq!(
        space(Space::Path, Some("studio")),
        [
            ("server /w/a".into(), 150, 75, Some(50)),
            ("server /w/new".into(), 60, 30, Some(60)),
            ("server /w/gone".into(), 0, 0, Some(-30))
        ]
    );
}

#[test]
fn tells_rejected_data_from_an_unavailable_database() {
    let Some(database) = Database::new("errors") else {
        return;
    };
    let mut store = Store::connect(&database.url).unwrap();
    store.prepare(400).unwrap();
    let error = store
        .write(&jobs(vec![job("nul\0", "bun test", 1.0)]))
        .unwrap_err();
    assert!(error.is_permanent(), "{error}");
    store.write(&jobs(vec![job("1", "bun test", 1.0)])).unwrap();
    let error = Store::connect("postgres://nobody@127.0.0.1:1/none")
        .err()
        .unwrap();
    assert!(
        !error.is_permanent() && error.to_string().contains("refused"),
        "{error}"
    );
}
