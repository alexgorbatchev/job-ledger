//! Records a real job. On Linux this needs passwordless sudo, as on CI.
#![cfg(any(target_os = "linux", target_os = "macos"))]

mod common;

use common::Database;
use job_ledger::store::{Filter, Run, Store};
use postgres::{Client, NoTls};
use std::{
    fs,
    io::Read,
    path::Path,
    process::{Child, Command, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

fn can_sudo() -> bool {
    if cfg!(target_os = "macos") {
        return true;
    }
    let allowed = Command::new("sudo")
        .args(["-n", "true"])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    if !allowed {
        eprintln!("skipped: recording needs passwordless sudo");
    }
    allowed
}

/// A command with the rights the recorder has: root's on Linux, the user's on macOS.
fn sudo(arguments: &[&str]) -> Command {
    if cfg!(target_os = "macos") {
        let mut command = Command::new(arguments[0]);
        command.args(&arguments[1..]);
        return command;
    }
    let mut command = Command::new("sudo");
    command
        .args(["-n", "--preserve-env=LLVM_PROFILE_FILE"])
        .args(arguments);
    command
}

struct Recorder(Child);

impl Recorder {
    fn start(config: &Path) -> Self {
        Self(
            sudo(&[
                env!("CARGO_BIN_EXE_job-ledger"),
                "recorder",
                "serve",
                "--config",
                config.to_str().unwrap(),
            ])
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
        )
    }

    /// Stops the service the way systemd does and returns what it logged.
    fn stop(mut self) -> String {
        // sudo passes the signal on to the command it runs.
        sudo(&["kill", "-TERM", &self.0.id().to_string()])
            .status()
            .unwrap();
        let mut log = String::new();
        self.0
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut log)
            .unwrap();
        assert!(self.0.wait().unwrap().success(), "{log}");
        log
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = sudo(&["kill", "-TERM", &self.0.id().to_string()]).status();
            let _ = self.0.wait();
        }
    }
}

/// A script named like a tool, so no toolchain is needed: it burns CPU, writes a file
/// and fails. It outlasts the second below which a job nested in another, here in
/// `cargo test`, is dropped.
fn burn(project: &Path) {
    let tool = project.join("vitest");
    fs::write(
        &tool,
        "sleep 1; i=0; while [ $i -lt 1500000 ]; do i=$((i+1)); done\n(head -c 8000000 /dev/zero > out; sync out)\nexit 3\n",
    )
    .unwrap();
    // The name a process was started with is what counts.
    let status = Command::new("bash")
        .args(["-c", "exec -a vitest sh -s src/slow.test.ts < \"$0\""])
        .arg(&tool)
        .current_dir(project)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(3));
}

fn find(url: &str, project: &str) -> Option<Run> {
    let filter = Filter {
        project: Some(project.into()),
        since_seconds: 600.0,
        limit: 5,
        name: None,
    };
    Store::connect(url)
        .ok()?
        .runs(&filter)
        .ok()?
        .into_iter()
        .next()
}

#[test]
fn records_a_real_job() {
    let Some(database) = Database::new("recorder") else {
        return;
    };
    if !can_sudo() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("repos/ledger-probe");
    fs::create_dir_all(&project).unwrap();
    fs::write(project.join("large"), vec![1; 12_000_000]).unwrap();
    let relay = temp.path().join("relay");
    fs::create_dir_all(relay.join("jobs/r1")).unwrap();
    fs::write(
        relay.join("jobs/r1/record.json"),
        r#"{"id":"r1","spec":{"command":["just","check"]},"state":"succeeded","created":"2026-12-26T08:04:08Z","updated":"2026-12-26T08:05:08Z","exit_code":0}"#,
    )
    .unwrap();
    let config = temp.path().join("config.toml");
    let write = |url: &str| {
        fs::write(
            &config,
            format!(
                "database = {url:?}\nhost = \"probe\"\nspool = {:?}\nrelay_jobs = {relay:?}\nfilesystems = [{:?}, \"/nonexistent\"]\n[areas]\ncheckouts = [{:?}]\n",
                temp.path().join("spool"),
                temp.path(),
                temp.path().join("repos/*"),
            ),
        )
        .unwrap();
    };

    // Without a database the job waits on disk.
    write("postgres://nobody@127.0.0.1:1/none");
    let earlier = temp.path().join("repos/ledger-earlier");
    fs::create_dir_all(&earlier).unwrap();
    let mut running = Command::new("bash")
        .args(["-c", "exec -a vitest sleep 3"])
        .current_dir(&earlier)
        .spawn()
        .unwrap();
    // Reading this record takes until something is written to it, longer than the job.
    let slow = relay.join("jobs/slow");
    fs::create_dir_all(&slow).unwrap();
    let slow = slow.join("record.json");
    assert!(
        Command::new("mkfifo")
            .arg(&slow)
            .status()
            .unwrap()
            .success()
    );
    let recorder = Recorder::start(&config);
    sleep(Duration::from_secs(2));
    burn(&project);
    fs::write(&slow, "{").unwrap();
    fs::remove_file(&slow).unwrap();
    running.wait().unwrap();
    sleep(Duration::from_secs(4));
    let log = recorder.stop();
    assert!(
        log.contains("recording jobs on probe") && log.contains("records wait on disk"),
        "{log}"
    );

    // The next start delivers it.
    write(&database.url);
    let recorder = Recorder::start(&config);
    let deadline = Instant::now() + Duration::from_secs(25);
    let run = loop {
        if let Some(run) = find(&database.url, "ledger-probe") {
            break run;
        }
        if Instant::now() >= deadline {
            let listing = sudo(&["ls", "-la", temp.path().join("spool").to_str().unwrap()])
                .output()
                .unwrap();
            panic!(
                "the job never reached the database\nfirst: {log}\nsecond: {}\n{}",
                recorder.stop(),
                String::from_utf8_lossy(&listing.stdout)
            );
        }
        sleep(Duration::from_millis(250));
    };
    recorder.stop();
    sudo(&["rm", "-rf", temp.path().join("spool").to_str().unwrap()])
        .status()
        .unwrap();

    assert_eq!(
        (run.host.as_str(), run.name.as_str(), run.exit_code),
        ("probe", "vitest", Some(3))
    );
    assert_eq!(run.target.as_deref(), Some("src/slow.test.ts"));
    assert!(
        run.cpu_seconds > 0.05 && run.cpu_seconds <= run.seconds * 4.0,
        "{run:?}"
    );
    assert!(run.peak_rss_bytes > 500_000, "{run:?}");
    let mut client = Client::connect(&database.url, NoTls).unwrap();
    let written: i64 = client
        .query_one(
            "SELECT written_bytes FROM jobs WHERE host = 'probe' AND exit_code = 3",
            &[],
        )
        .unwrap()
        .get(0);
    // The process that writes is gone before macOS is asked about it.
    assert!(
        cfg!(target_os = "macos") || (8_000_000..20_000_000).contains(&written),
        "{written}"
    );
    let adopted = client
        .query_one(
            "SELECT complete, seconds FROM jobs WHERE project = 'ledger-earlier'",
            &[],
        )
        .unwrap();
    let (complete, seconds): (bool, f64) = (adopted.get(0), adopted.get(1));
    assert!(!complete && (2.5..4.5).contains(&seconds), "{seconds}");
    let large: i64 = client
        .query_one(
            "SELECT bytes FROM disk_use WHERE project = 'ledger-probe' AND area = 'checkouts'",
            &[],
        )
        .unwrap()
        .get(0);
    assert!((12_000_000..12_200_000).contains(&large), "{large}");
    let other: i64 = client
        .query_one("SELECT (SELECT count(*) FROM relay_jobs) + (SELECT count(DISTINCT mount) FROM filesystems)", &[])
        .unwrap()
        .get(0);
    assert_eq!(other, 2);
}
