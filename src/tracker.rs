//! Turns process events into jobs with everything their processes used.
//!
//! A job is a recognized command and every process below it. Jobs nest: the tests that
//! `just check` starts are jobs of their own, and their use counts toward it as well.

use crate::{
    command::{Command, Kind, recognize},
    events::{Event, Usage},
    project::{Location, relative_target, session_project},
};
use rustix::time::{ClockId, Timespec, clock_gettime};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::Duration,
};

/// A usage report can arrive after the exit it belongs to, on a socket of its own.
const SETTLE: Duration = Duration::from_secs(2);
const UNKNOWN_EXIT: i32 = -1;
/// Tests start commands by the hundred to look at their output. Below this many seconds
/// only the job around them is kept, which counts what they used.
const SHORTEST_NESTED: f64 = 1.0;

/// The agent session that started a job.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct Session {
    pub agent: Option<String>,
    pub session: Option<String>,
    pub thread: Option<String>,
}

impl Session {
    /// Reads the variables coding agents set, from entries separated by null characters.
    pub fn from_environment(text: &str) -> Self {
        let value = |name: &str| {
            text.split('\0')
                .find_map(|entry| entry.strip_prefix(name)?.strip_prefix('='))
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
        };
        let thread = value("T3CODE_THREAD_ID");
        if let Some(session) = value("CODEX_SESSION_ID").or_else(|| value("CODEX_THREAD_ID")) {
            Session {
                agent: Some("codex".into()),
                session: Some(session),
                thread,
            }
        } else if value("CLAUDECODE").is_some() {
            Session {
                agent: Some("claude".into()),
                session: value("CLAUDE_CODE_SESSION_ID"),
                thread,
            }
        } else if let Some(session) = value("ANTIGRAVITY_CONVERSATION_ID") {
            Session {
                agent: Some("antigravity".into()),
                session: Some(session),
                thread,
            }
        } else if let Some(origin) = value("RELAY_JOBS_ORIGIN") {
            // relay-jobs starts work without the environment of whoever submitted it.
            let part = |name: &str| {
                origin
                    .split(';')
                    .find_map(|part| part.strip_prefix(name)?.strip_prefix('='))
                    .map(str::to_owned)
            };
            Session {
                agent: part("agent"),
                session: part("session"),
                thread: part("thread"),
            }
        } else {
            Session {
                agent: value("AI_AGENT"),
                session: None,
                thread,
            }
        }
    }
}

/// What a process says about itself while it runs.
#[derive(Clone, Debug, Default)]
pub struct Process {
    pub arguments: Vec<String>,
    pub location: Location,
    pub session: Session,
}

/// Access to running processes; the tests replace it.
pub trait Processes {
    fn arguments(&self, process: u32) -> Vec<String>;
    /// Where the process runs and for whom. Read only for recognized commands.
    fn context(&self, process: u32) -> (Location, Session);
    /// CPU time a running process has used so far, its finished threads included.
    fn cpu_micros(&self, process: u32) -> Option<u64>;
    /// When the process started, in a unit that only has to be the same at every call.
    fn started(&self, process: u32) -> Option<u64>;
    /// Whether the process runs in a container on this machine.
    fn contained(&self, _process: u32) -> bool {
        false
    }
}

/// A process that was there before the recorder.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Running {
    pub process: u32,
    pub parent: u32,
    pub age: Duration,
    /// CPU time of the processes below it that have already ended.
    pub ended_micros: u64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Job {
    pub id: String,
    pub parent: Option<String>,
    pub host: String,
    pub name: String,
    pub kind: Kind,
    pub target: Option<String>,
    pub project: Option<String>,
    pub directory: String,
    pub branch: Option<String>,
    pub workspace: Option<String>,
    #[serde(flatten)]
    pub session: Session,
    /// Seconds since the Unix epoch.
    pub started_at: f64,
    pub seconds: f64,
    pub cpu_seconds: f64,
    pub peak_rss_bytes: u64,
    pub read_bytes: u64,
    pub written_bytes: u64,
    pub processes: u32,
    pub running: bool,
    /// Exit code, or 128 plus the signal that ended it. `None` while it runs.
    pub exit_code: Option<i32>,
    /// False when the kernel dropped reports while the job ran, so its use is a minimum.
    pub complete: bool,
}

struct Tracked {
    job: Job,
    /// The checkout the job runs in, as this machine sees it.
    root: PathBuf,
    parent: Option<u32>,
    started_nanos: u64,
    ended: Option<u64>,
    cpu_micros: u64,
}

#[derive(Default)]
struct Member {
    job: u32,
    /// CPU time already reported for finished threads of a process that still runs.
    reported_micros: u64,
}

/// A point in time on both clocks: the wall, and the one that stands still while the machine
/// sleeps. The kernel's event timestamps are on the second.
#[derive(Clone, Copy, Debug)]
pub struct Now {
    pub wall_seconds: f64,
    pub nanos: u64,
}

impl Now {
    pub fn read() -> Self {
        let seconds = |time: Timespec| time.tv_sec as f64 + time.tv_nsec as f64 / 1e9;
        #[cfg(target_os = "macos")]
        let nanos = crate::macos::awake_nanos();
        #[cfg(not(target_os = "macos"))]
        let nanos = {
            let monotonic = clock_gettime(ClockId::Monotonic);
            monotonic.tv_sec as u64 * 1_000_000_000 + monotonic.tv_nsec as u64
        };
        Self {
            wall_seconds: seconds(clock_gettime(ClockId::Realtime)),
            nanos,
        }
    }
}

pub struct Tracker<P> {
    host: String,
    boot: String,
    processes: P,
    /// Jobs by the process that started them.
    jobs: HashMap<u32, Tracked>,
    /// The nearest job of every process below one.
    members: HashMap<u32, Member>,
    exited: Vec<(u32, u64)>,
}

impl<P: Processes> Tracker<P> {
    pub fn new(host: String, boot: String, processes: P) -> Self {
        Self {
            host,
            boot,
            processes,
            jobs: HashMap::new(),
            members: HashMap::new(),
            exited: Vec::new(),
        }
    }

    pub fn apply(&mut self, event: Event, now: Now) {
        match event {
            Event::Fork { parent, child } => {
                // An adopted job's own fork can still be waiting in the socket.
                if !self.jobs.contains_key(&child)
                    && let Some(job) = self.members.get(&parent).map(|member| member.job)
                {
                    self.join(child, job);
                }
            }
            Event::Exec { process, at_nanos } => self.start(process, at_nanos, now),
            Event::Exit {
                process,
                status,
                at_nanos,
            } => self.exit(process, exit_code(status), at_nanos),
            Event::Vanish { process, at_nanos } => self.vanish(process, at_nanos),
            Event::Usage(usage) => self.charge(usage),
        }
    }

    /// Takes over jobs that were running before the recorder. Part of their use is
    /// unknown, so they are marked incomplete.
    pub fn adopt(&mut self, mut running: Vec<Running>, now: Now) {
        running.sort_by_key(|found| (std::cmp::Reverse(found.age), found.process));
        for found in running {
            let process = found.process;
            if self.members.contains_key(&process) {
                continue;
            }
            if let Some(job) = self.members.get(&found.parent).map(|member| member.job) {
                self.join(process, job);
            }
            let started = now.nanos.saturating_sub(found.age.as_nanos() as u64);
            self.start(process, started, now);
            if let Some(tracked) = self.jobs.get_mut(&process) {
                tracked.job.complete = false;
            }
            let Some(job) = self.members.get(&process).map(|member| member.job) else {
                continue;
            };
            for job in self.lineage(job) {
                if let Some(tracked) = self.jobs.get_mut(&job) {
                    tracked.cpu_micros += found.ended_micros;
                }
            }
        }
    }

    fn join(&mut self, process: u32, job: u32) {
        self.members.insert(
            process,
            Member {
                job,
                reported_micros: 0,
            },
        );
        for tracked in self.lineage(job) {
            if let Some(tracked) = self.jobs.get_mut(&tracked) {
                tracked.job.processes += 1;
            }
        }
    }

    /// A job and the jobs around it, innermost first.
    fn lineage(&self, job: u32) -> Vec<u32> {
        let mut lineage = Vec::new();
        let mut next = Some(job);
        while let Some(process) = next
            && !lineage.contains(&process)
        {
            lineage.push(process);
            next = self.jobs.get(&process).and_then(|tracked| tracked.parent);
        }
        lineage
    }

    fn start(&mut self, process: u32, at_nanos: u64, now: Now) {
        // A launcher that replaces itself with the real tool stays one job.
        if self.jobs.contains_key(&process) {
            return;
        }
        let Some(Command { name, kind, target }) = recognize(&self.processes.arguments(process))
        else {
            return;
        };
        let mut parent = self.members.get(&process).map(|member| member.job);
        let mut context = None;
        if parent.is_none() && self.processes.contained(process) {
            let (location, _) = context.insert(self.processes.context(process));
            parent = self.container_client(&location.root);
            if let Some(job) = parent {
                self.join(process, job);
            }
        }
        let around = parent.and_then(|parent| self.jobs.get(&parent));
        // `npx tsc` and the `tsc` it starts are one job, and so are `bun test` and its workers.
        if around.is_some_and(|around| around.job.name == name) {
            return;
        }
        let parent_id = around.map(|around| around.job.id.clone());
        let (mut location, mut session) =
            context.unwrap_or_else(|| self.processes.context(process));
        // Containers and cleaned environments do not say for whom they run.
        if session == Session::default()
            && let Some(around) = around
        {
            session.clone_from(&around.job.session);
        }
        let target = target.and_then(|target| relative_target(&target, &location.root));
        // Tests that work in a temporary directory belong to the project testing there.
        if location.project.is_none()
            && location.workspace.is_none()
            && let Some(around) = around
        {
            location.project.clone_from(&around.job.project);
            location.workspace.clone_from(&around.job.workspace);
            location.branch.clone_from(&around.job.branch);
        }
        if location.project.is_none() && location.workspace.is_none() {
            location.project = session_project(&location.root);
        }
        // The same after a restart of the recorder, so an adopted job keeps its record.
        let started = self.processes.started(process).unwrap_or(at_nanos);
        let age = now.nanos.saturating_sub(at_nanos) as f64 / 1e9;
        self.jobs.insert(
            process,
            Tracked {
                job: Job {
                    id: format!("{}-{}-{process}-{started}", self.host, self.boot),
                    parent: parent_id,
                    host: self.host.clone(),
                    name,
                    kind,
                    target,
                    project: location.project,
                    directory: location.directory,
                    branch: location.branch,
                    workspace: location.workspace,
                    session,
                    started_at: now.wall_seconds - age,
                    seconds: 0.0,
                    cpu_seconds: 0.0,
                    peak_rss_bytes: 0,
                    read_bytes: 0,
                    written_bytes: 0,
                    processes: 1,
                    running: true,
                    exit_code: None,
                    complete: true,
                },
                root: location.root,
                parent,
                started_nanos: at_nanos,
                ended: None,
                cpu_micros: 0,
            },
        );
        self.members.entry(process).or_default().job = process;
    }

    /// The job that runs a container in this checkout. The container's processes belong to
    /// the container service, so only the client that waits for them tells whose they are.
    fn container_client(&self, root: &Path) -> Option<u32> {
        if root.as_os_str().is_empty() {
            return None;
        }
        self.members
            .iter()
            .filter(|(_, member)| {
                self.lineage(member.job)
                    .iter()
                    .any(|job| self.jobs.get(job).is_some_and(|job| job.root == root))
            })
            .filter(|(process, _)| {
                let arguments = self.processes.arguments(**process);
                arguments.first().is_some_and(|program| {
                    let name = program.rsplit('/').next().unwrap_or_default();
                    ["docker", "docker-compose", "podman"].contains(&name)
                })
            })
            // The newest one, when several containers use the checkout.
            .max_by_key(|(process, _)| self.processes.started(**process))
            .map(|(_, member)| member.job)
    }

    fn exit(&mut self, process: u32, code: i32, at_nanos: u64) {
        if self.members.contains_key(&process) {
            self.exited.push((process, at_nanos));
        }
        if let Some(tracked) = self.jobs.get_mut(&process) {
            tracked.ended = Some(at_nanos);
            tracked.job.exit_code = Some(code);
        }
    }

    fn vanish(&mut self, process: u32, at_nanos: u64) {
        if let Some(tracked) = self.jobs.get_mut(&process) {
            tracked.job.complete = false;
        }
        self.exit(process, UNKNOWN_EXIT, at_nanos);
    }

    fn charge(&mut self, usage: Usage) {
        let Some(member) = self.members.get_mut(&usage.process) else {
            return;
        };
        member.reported_micros += usage.cpu_micros;
        let job = member.job;
        for process in self.lineage(job) {
            if let Some(tracked) = self.jobs.get_mut(&process) {
                tracked.cpu_micros += usage.cpu_micros;
                tracked.job.peak_rss_bytes = tracked.job.peak_rss_bytes.max(usage.peak_rss_bytes);
                tracked.job.read_bytes += usage.read_bytes;
                tracked.job.written_bytes += usage.written_bytes;
            }
        }
    }

    /// Jobs that ended long enough ago for every usage report to have arrived.
    pub fn finished(&mut self, now: Now) -> Vec<Job> {
        let settled = |at: u64| now.nanos.saturating_sub(at) >= SETTLE.as_nanos() as u64;
        let done: Vec<u32> = self
            .jobs
            .iter()
            .filter(|(_, tracked)| tracked.ended.is_some_and(settled))
            .map(|(process, _)| *process)
            .collect();
        let mut finished = Vec::with_capacity(done.len());
        for process in done {
            let Some(tracked) = self.jobs.remove(&process) else {
                continue;
            };
            // Processes that outlive their job keep counting toward the job around it.
            for member in self
                .members
                .values_mut()
                .filter(|member| member.job == process)
            {
                member.job = tracked.parent.unwrap_or_default();
            }
            for nested in self
                .jobs
                .values_mut()
                .filter(|nested| nested.parent == Some(process))
            {
                nested.parent = tracked.parent;
            }
            let job = tracked.finish();
            if job.parent.is_none() || job.seconds >= SHORTEST_NESTED {
                finished.push(job);
            }
        }
        self.exited.retain(|(process, at)| {
            let keep = !settled(*at);
            if !keep {
                self.members.remove(process);
            }
            keep
        });
        self.members.retain(|_, member| member.job != 0);
        finished
    }

    /// Running jobs older than `age` with their use so far.
    pub fn running(&self, now: Now, age: Duration) -> Vec<Job> {
        let mut live: HashMap<u32, u64> = HashMap::new();
        for (process, member) in &self.members {
            let used = self.processes.cpu_micros(*process).unwrap_or_default();
            let unreported = used.saturating_sub(member.reported_micros);
            for job in self.lineage(member.job) {
                *live.entry(job).or_default() += unreported;
            }
        }
        self.jobs
            .iter()
            .filter(|(_, tracked)| tracked.ended.is_none())
            .filter(|(_, tracked)| {
                now.nanos.saturating_sub(tracked.started_nanos) >= age.as_nanos() as u64
            })
            .map(|(process, tracked)| {
                let cpu = tracked.cpu_micros + live.get(process).copied().unwrap_or_default();
                Job {
                    seconds: now.nanos.saturating_sub(tracked.started_nanos) as f64 / 1e9,
                    cpu_seconds: cpu as f64 / 1e6,
                    ..tracked.job.clone()
                }
            })
            .collect()
    }

    /// Recovers after the kernel dropped events: whatever is no longer in `alive` has
    /// ended, and jobs that were running may be missing some of their use.
    pub fn reconcile(&mut self, alive: &HashSet<u32>, now: Now, lost: bool) {
        let gone: Vec<u32> = self
            .members
            .keys()
            .copied()
            .filter(|process| !alive.contains(process))
            .filter(|process| !self.exited.iter().any(|(exited, _)| exited == process))
            .collect();
        for process in gone {
            self.vanish(process, now.nanos);
        }
        if lost {
            for tracked in self.jobs.values_mut() {
                tracked.job.complete = false;
            }
        }
    }
}

impl Tracked {
    fn finish(self) -> Job {
        let ended = self.ended.unwrap_or(self.started_nanos);
        Job {
            seconds: ended.saturating_sub(self.started_nanos) as f64 / 1e9,
            cpu_seconds: self.cpu_micros as f64 / 1e6,
            running: false,
            ..self.job
        }
    }
}

/// The shell's reading of a wait status.
fn exit_code(status: u32) -> i32 {
    let signal = (status & 0x7f) as i32;
    if signal == 0 {
        ((status >> 8) & 0xff) as i32
    } else {
        128 + signal
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Default)]
    struct Fake {
        arguments: HashMap<u32, &'static str>,
        cpu: RefCell<HashMap<u32, u64>>,
    }

    impl Processes for Fake {
        fn arguments(&self, process: u32) -> Vec<String> {
            self.arguments
                .get(&process)
                .map(|line| line.split(' ').map(str::to_owned).collect())
                .unwrap_or_default()
        }
        fn context(&self, process: u32) -> (Location, Session) {
            (
                Location {
                    project: (process < 90).then(|| "studio".into()),
                    root: "/w".into(),
                    ..Location::default()
                },
                Session {
                    agent: (process == 10).then(|| "claude".into()),
                    ..Session::default()
                },
            )
        }
        fn cpu_micros(&self, process: u32) -> Option<u64> {
            self.cpu.borrow().get(&process).copied()
        }
        fn started(&self, process: u32) -> Option<u64> {
            Some(u64::from(process) * 7)
        }
        fn contained(&self, process: u32) -> bool {
            (50..60).contains(&process)
        }
    }

    const SECOND: u64 = 1_000_000_000;

    fn at(seconds: u64) -> Now {
        Now {
            wall_seconds: 1_000.0 + seconds as f64,
            nanos: seconds * SECOND,
        }
    }

    fn tracker(lines: &[(u32, &'static str)]) -> Tracker<Fake> {
        let fake = Fake {
            arguments: lines.iter().copied().collect(),
            ..Fake::default()
        };
        Tracker::new("server".into(), "boot".into(), fake)
    }

    fn fork(parent: u32, child: u32) -> Event {
        Event::Fork { parent, child }
    }
    fn exec(process: u32, seconds: u64) -> Event {
        Event::Exec {
            process,
            at_nanos: seconds * SECOND,
        }
    }
    fn exit(process: u32, status: u32, seconds: u64) -> Event {
        Event::Exit {
            process,
            status,
            at_nanos: seconds * SECOND,
        }
    }
    fn used(process: u32, cpu_seconds: u64, rss: u64) -> Event {
        Event::Usage(Usage {
            process,
            cpu_micros: cpu_seconds * 1_000_000,
            peak_rss_bytes: rss,
            read_bytes: 1,
            written_bytes: 2,
        })
    }

    fn play(tracker: &mut Tracker<Fake>, events: &[Event], now: Now) {
        events.iter().for_each(|event| tracker.apply(*event, now));
    }

    fn named<'a>(jobs: &'a [Job], name: &str) -> &'a Job {
        jobs.iter().find(|job| job.name == name).unwrap()
    }

    #[test]
    fn adds_up_everything_below_a_job_at_every_level() {
        let mut tracker = tracker(&[(10, "just check"), (12, "bun test a.test.ts")]);
        play(
            &mut tracker,
            &[
                exec(10, 1),
                fork(10, 11),
                fork(11, 12),
                exec(12, 3),
                fork(12, 13),
                used(13, 4, 900),
                exit(13, 0, 6),
                used(12, 2, 500),
                exit(12, 256, 7),
                used(11, 1, 50),
                exit(11, 0, 8),
                exit(10, 256, 9),
                used(10, 1, 60), // after its exit
            ],
            at(9),
        );
        assert!(tracker.finished(at(8)).is_empty());
        let jobs = tracker.finished(at(20));
        assert_eq!(jobs.len(), 2);
        let check = named(&jobs, "just check");
        assert_eq!(
            (check.seconds, check.cpu_seconds, check.processes),
            (8.0, 8.0, 4)
        );
        assert_eq!((check.peak_rss_bytes, check.written_bytes), (900, 8));
        assert_eq!(
            (check.exit_code, check.running, check.complete),
            (Some(1), false, true)
        );
        assert_eq!(check.started_at, 1_001.0);
        assert_eq!(check.project.as_deref(), Some("studio"));
        let test = named(&jobs, "bun test");
        assert_eq!(
            (test.seconds, test.cpu_seconds, test.processes),
            (4.0, 6.0, 2)
        );
        assert_eq!(test.parent.as_ref(), Some(&check.id));
        assert!(tracker.members.is_empty() && tracker.exited.is_empty() && tracker.jobs.is_empty());
    }

    #[test]
    fn counts_a_command_that_starts_itself_once() {
        let mut tracker = tracker(&[(10, "bun test a.test.ts"), (11, "bun test --test-worker")]);
        play(
            &mut tracker,
            &[
                exec(10, 1),
                exec(10, 1),
                fork(10, 11),
                exec(11, 1),
                used(11, 3, 1),
                exit(11, 0, 2),
                exit(10, 0, 2),
            ],
            at(2),
        );
        let jobs = tracker.finished(at(9));
        assert_eq!(jobs.len(), 1);
        assert_eq!((jobs[0].cpu_seconds, jobs[0].processes), (3.0, 2));
    }

    #[test]
    fn counts_a_container_toward_the_job_whose_client_waits_for_it() {
        let mut tracker = tracker(&[
            (10, "just check"),
            (11, "bun scripts/gate.ts"),
            (12, "/usr/bin/docker run --rm image bun scripts/gate.ts"),
            (20, "bun lint"),
            (50, "bun scripts/gate.ts"),
            (52, "bun test"),
            (54, "cargo test"),
        ]);
        play(
            &mut tracker,
            &[
                exec(20, 0),
                exec(10, 1),
                fork(10, 11),
                exec(11, 1),
                fork(11, 12),
                exec(12, 1),
                exec(50, 2), // the same command inside is not another job
                fork(50, 51),
                fork(50, 52),
                exec(52, 3),
                used(51, 4, 1),
                used(52, 2, 1),
                exit(51, 0, 9),
                exit(52, 0, 9),
                exit(50, 0, 9),
                exit(12, 0, 9),
                exit(11, 0, 9),
                exit(10, 0, 9),
            ],
            at(9),
        );
        // The client is gone, so nobody waits for this one.
        let jobs = tracker.finished(at(20));
        play(&mut tracker, &[exec(54, 21), exit(54, 0, 25)], at(25));
        let alone = tracker.finished(at(30));
        assert_eq!((alone.len(), &alone[0].parent), (1, &None));

        assert_eq!(jobs.len(), 3);
        let (check, test) = (named(&jobs, "just check"), named(&jobs, "bun test"));
        let gate = jobs
            .iter()
            .find(|job| Some(&job.id) == test.parent.as_ref())
            .unwrap();
        assert_eq!((gate.cpu_seconds, test.cpu_seconds), (6.0, 2.0));
        assert_eq!((check.cpu_seconds, check.processes), (6.0, 6));
        assert_eq!(gate.parent.as_ref(), Some(&check.id));
        assert_eq!(test.session.agent.as_deref(), Some("claude"));
        assert_eq!(alone[0].session, Session::default());
    }

    #[test]
    fn takes_over_jobs_that_were_already_running() {
        let lines = [(10, "just check"), (12, "bun test"), (91, "tsc /w/x/a")];
        let found = |process, parent, seconds, ended_seconds: u64| Running {
            process,
            parent,
            age: Duration::from_secs(seconds),
            ended_micros: ended_seconds * 1_000_000,
        };
        let mut before = tracker(&lines);
        play(&mut before, &[exec(10, 40)], at(40));
        let known = before.running(at(100), Duration::ZERO);

        let mut tracker = tracker(&lines);
        tracker.adopt(
            vec![
                found(12, 11, 50, 7),
                found(11, 10, 55, 2),
                found(10, 1, 60, 1),
                found(5, 1, 90, 100),
            ],
            at(100),
        );
        play(
            &mut tracker,
            &[
                fork(10, 12), // read from the socket after it was adopted
                fork(12, 91),
                exec(91, 101),
                used(91, 1, 1),
                exit(91, 0, 102),
                used(12, 3, 1),
                exit(12, 0, 110),
                exit(11, 0, 110),
                exit(10, 0, 110),
            ],
            at(101),
        );
        let jobs = tracker.finished(at(120));
        assert_eq!(jobs.len(), 3);
        let check = named(&jobs, "just check");
        assert_eq!(check.id, known[0].id);
        assert_eq!(
            (check.started_at, check.seconds, check.cpu_seconds),
            (1_040.0, 70.0, 14.0)
        );
        assert!(!check.complete);
        let inner = jobs.iter().find(|job| job.target.is_some()).unwrap();
        assert_eq!(inner.target.as_deref(), Some("x/a"));
        assert_eq!(inner.project.as_deref(), Some("studio"));
        assert!(inner.complete);
        let test = jobs
            .iter()
            .find(|job| Some(&job.id) == inner.parent.as_ref())
            .unwrap();
        assert_eq!(
            (test.cpu_seconds, &test.parent),
            (11.0, &Some(check.id.clone()))
        );
    }

    #[test]
    fn leaves_very_short_jobs_to_the_one_around_them() {
        let mut tracker = tracker(&[(10, "bun test"), (11, "just check")]);
        play(
            &mut tracker,
            &[
                exec(10, 1),
                fork(10, 11),
                exec(11, 1),
                used(11, 3, 1),
                exit(11, 1, 1),
                exit(10, 0, 1),
            ],
            at(1),
        );
        let jobs = tracker.finished(at(9));
        assert_eq!(jobs.len(), 1);
        assert_eq!(
            (jobs[0].name.as_str(), jobs[0].cpu_seconds),
            ("bun test", 3.0)
        );
    }

    #[test]
    fn ignores_processes_outside_jobs() {
        let mut tracker = tracker(&[(10, "git status")]);
        play(
            &mut tracker,
            &[exec(10, 1), fork(10, 11), used(10, 1, 1), exit(10, 0, 2)],
            at(2),
        );
        assert!(tracker.finished(at(9)).is_empty());
    }

    #[test]
    fn hands_survivors_to_the_job_around_the_one_that_ended() {
        let mut tracker = tracker(&[(10, "just check"), (11, "bun test"), (12, "cargo test")]);
        play(
            &mut tracker,
            &[
                exec(10, 0),
                fork(10, 11),
                exec(11, 0),
                fork(11, 12),
                exec(12, 0),
                fork(11, 13),
                exit(11, 0, 1),
            ],
            at(1),
        );
        assert_eq!(tracker.finished(at(5)).len(), 1);
        play(
            &mut tracker,
            &[
                used(13, 5, 1),
                used(12, 2, 1),
                exit(13, 0, 6),
                exit(12, 0, 6),
                exit(10, 9, 6),
            ],
            at(6),
        );
        let jobs = tracker.finished(at(10));
        assert_eq!(named(&jobs, "just check").cpu_seconds, 7.0);
        assert_eq!(named(&jobs, "just check").exit_code, Some(137));
    }

    #[test]
    fn reports_running_jobs_without_counting_finished_threads_twice() {
        let mut tracker = tracker(&[(10, "just dev")]);
        play(
            &mut tracker,
            &[exec(10, 0), fork(10, 11), used(11, 3, 1)],
            at(1),
        );
        tracker
            .processes
            .cpu
            .borrow_mut()
            .extend([(10, 1_000_000), (11, 8_000_000)]);
        assert!(tracker.running(at(30), Duration::from_secs(60)).is_empty());
        let running = tracker.running(at(90), Duration::from_secs(60));
        assert_eq!((running[0].seconds, running[0].cpu_seconds), (90.0, 9.0));
        assert!(running[0].running && running[0].exit_code.is_none());
    }

    #[test]
    fn closes_jobs_whose_exit_was_lost() {
        let mut tracker = tracker(&[(10, "just check"), (20, "cargo test")]);
        play(&mut tracker, &[exec(10, 0), exec(20, 0)], at(0));
        tracker.reconcile(&HashSet::from([20]), at(5), false);
        let jobs = tracker.finished(at(10));
        assert_eq!(
            (jobs.len(), jobs[0].exit_code, jobs[0].complete),
            (1, Some(-1), false)
        );
        tracker.reconcile(&HashSet::from([20]), at(11), true);
        play(&mut tracker, &[exit(20, 0, 12)], at(12));
        assert!(!tracker.finished(at(20))[0].complete);
    }
}
