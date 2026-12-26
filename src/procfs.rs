//! What running processes say about themselves in `/proc`.

use crate::{
    project::{Location, locate},
    tracker::{Processes, Running, Session},
};
use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

/// Positions in `/proc/<process>/stat`, counted from the field after the name.
const PARENT: usize = 1;
const USER_TIME: usize = 11;
const ENDED_USER_TIME: usize = 13;
const STARTED: usize = 19;

pub struct ProcFs {
    root: PathBuf,
    micros_per_tick: u64,
}

impl ProcFs {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            micros_per_tick: 1_000_000 / rustix::param::clock_ticks_per_second().max(1),
        }
    }

    fn file(&self, process: u32, name: &str) -> PathBuf {
        self.root.join(process.to_string()).join(name)
    }

    /// An identifier that changes at every boot, so process numbers never repeat in it.
    pub fn boot(&self) -> io::Result<String> {
        let text = fs::read_to_string(self.root.join("sys/kernel/random/boot_id"))?;
        Ok(text.chars().take(8).collect())
    }

    pub fn alive(&self) -> io::Result<HashSet<u32>> {
        Ok(fs::read_dir(&self.root)?
            .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
            .collect())
    }

    /// Every process there is now.
    pub fn running(&self) -> io::Result<Vec<Running>> {
        let uptime = fs::read_to_string(self.root.join("uptime"))?;
        let uptime: f64 = uptime
            .split(' ')
            .next()
            .and_then(|seconds| seconds.parse().ok())
            .ok_or_else(|| io::Error::other("read the time since boot"))?;
        let uptime = Duration::from_secs_f64(uptime);
        Ok(self
            .alive()?
            .into_iter()
            .filter_map(|process| {
                let stat = self.stat(process)?;
                let started = stat.get(STARTED)? * self.micros_per_tick;
                Some(Running {
                    process,
                    parent: u32::try_from(*stat.get(PARENT)?).ok()?,
                    age: uptime.saturating_sub(Duration::from_micros(started)),
                    ended_micros: self.time(&stat, ENDED_USER_TIME)?,
                })
            })
            .collect())
    }

    /// The numbers in a process's `stat` after its name; those that are not counts are 0.
    fn stat(&self, process: u32) -> Option<Vec<u64>> {
        let text = fs::read_to_string(self.file(process, "stat")).ok()?;
        // The program name is in parentheses and can contain spaces.
        let fields = text.rsplit_once(')')?.1.split_whitespace();
        Some(fields.map(|field| field.parse().unwrap_or(0)).collect())
    }

    /// User and system time, which are next to each other, in microseconds.
    fn time(&self, stat: &[u64], user: usize) -> Option<u64> {
        Some((stat.get(user)? + stat.get(user + 1)?) * self.micros_per_tick)
    }

    /// The working directory as this machine sees it, also for processes in containers.
    fn directory(&self, process: u32) -> Option<PathBuf> {
        let directory = fs::read_link(self.file(process, "cwd")).ok()?;
        let namespace = |of: PathBuf| fs::read_link(of).ok();
        if namespace(self.file(process, "ns/mnt")) == namespace(self.root.join("self/ns/mnt")) {
            return Some(directory);
        }
        let theirs = fs::read_to_string(self.file(process, "mountinfo")).ok()?;
        let ours = fs::read_to_string(self.root.join("self/mountinfo")).ok()?;
        host_path(&directory, &mounts(&theirs), &mounts(&ours))
    }

    fn session(&self, process: u32) -> Session {
        let bytes = fs::read(self.file(process, "environ")).unwrap_or_default();
        let text = String::from_utf8_lossy(&bytes);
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
        } else {
            Session {
                agent: value("AI_AGENT"),
                session: None,
                thread,
            }
        }
    }
}

impl Processes for ProcFs {
    fn arguments(&self, process: u32) -> Vec<String> {
        let bytes = fs::read(self.file(process, "cmdline")).unwrap_or_default();
        String::from_utf8_lossy(&bytes)
            .split('\0')
            .filter(|argument| !argument.is_empty())
            .map(str::to_owned)
            .collect()
    }

    fn context(&self, process: u32) -> (Location, Session) {
        let location = self
            .directory(process)
            .map(|directory| locate(&directory))
            .unwrap_or_default();
        (location, self.session(process))
    }

    fn cpu_micros(&self, process: u32) -> Option<u64> {
        self.time(&self.stat(process)?, USER_TIME)
    }

    fn started(&self, process: u32) -> Option<u64> {
        self.stat(process)?.get(STARTED).copied()
    }
}

struct Mount {
    device: String,
    /// The directory of the file system that is mounted.
    root: PathBuf,
    point: PathBuf,
}

fn mounts(text: &str) -> Vec<Mount> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split(' ').skip(2);
            Some(Mount {
                device: fields.next()?.to_owned(),
                root: unescape(fields.next()?),
                point: unescape(fields.next()?),
            })
        })
        .collect()
}

fn unescape(text: &str) -> PathBuf {
    text.replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\134", "\\")
        .into()
}

/// Translates a path between mount namespaces through the file system that holds it.
fn host_path(path: &Path, theirs: &[Mount], ours: &[Mount]) -> Option<PathBuf> {
    let mount = theirs
        .iter()
        .filter(|mount| path.starts_with(&mount.point))
        .max_by_key(|mount| mount.point.as_os_str().len())?;
    let stored = mount.root.join(path.strip_prefix(&mount.point).ok()?);
    ours.iter()
        .filter(|candidate| candidate.device == mount.device && stored.starts_with(&candidate.root))
        .min_by_key(|candidate| candidate.root.as_os_str().len())
        .and_then(|found| Some(found.point.join(stored.strip_prefix(&found.root).ok()?)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    struct Fake(tempfile::TempDir);

    impl Fake {
        fn new() -> Self {
            let fake = Self(tempfile::tempdir().unwrap());
            fake.write("sys/kernel/random/boot_id", "0123456789-ab\n");
            fake.write(
                "self/mountinfo",
                "1 0 8:1 / / rw - ext4 a rw\n2 1 8:2 / /mnt/a\\040b rw - xfs b rw\n",
            );
            fake.link("self/ns/mnt", "mnt:[1]");
            fake
        }
        fn write(&self, path: &str, text: &str) {
            let path = self.0.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        fn link(&self, path: &str, target: &str) {
            let path = self.0.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            symlink(target, path).unwrap();
        }
        fn proc(&self) -> ProcFs {
            ProcFs::new(self.0.path())
        }
    }

    #[test]
    fn reads_a_process() {
        let fake = Fake::new();
        fake.write("7/cmdline", "bun\0test\0\0");
        fake.write(
            "7/stat",
            "7 (a) b) S 3 1 1 0 -1 0 0 0 0 0 150 50 9 1 20 0 1 0 9000 8",
        );
        fake.write("uptime", "100.50 7.0\n");
        fake.write("9x/cmdline", "");
        let proc = fake.proc();
        assert_eq!(proc.arguments(7), ["bun", "test"]);
        assert_eq!(proc.cpu_micros(7), Some(2_000_000));
        assert_eq!(proc.alive().unwrap(), HashSet::from([7]));
        assert_eq!(proc.started(7), Some(9000));
        assert_eq!(
            proc.running().unwrap(),
            [Running {
                process: 7,
                parent: 3,
                age: Duration::from_millis(10_500),
                ended_micros: 100_000,
            }]
        );
        assert_eq!(proc.boot().unwrap(), "01234567");
        assert!(proc.arguments(8).is_empty() && proc.cpu_micros(8).is_none());
        assert_eq!(proc.context(8), (Location::default(), Session::default()));
    }

    #[test]
    fn finds_the_project_of_a_containerized_process() {
        let fake = Fake::new();
        fake.link("7/cwd", "/workspace/src");
        fake.link("7/ns/mnt", "mnt:[2]");
        let mounted = "1 0 0:9 / / rw - overlay o rw\n2 1 8:1 /h/.cache/relay-jobs-worker/workspaces/abc /workspace rw - ext4 a rw\n";
        fake.write("7/mountinfo", mounted);
        let (location, _) = fake.proc().context(7);
        assert_eq!(location.workspace.as_deref(), Some("abc"));
        assert_eq!(location.directory, "src");

        fake.link("8/cwd", "/app");
        fake.link("8/ns/mnt", "mnt:[2]");
        fake.write("8/mountinfo", mounted);
        assert_eq!(fake.proc().context(8).0, Location::default());
    }

    #[test]
    fn follows_a_directory_on_another_file_system() {
        let theirs = mounts("1 0 0:9 / / rw\n2 1 8:2 /dev/repos/x /src rw\n");
        let ours = mounts("1 0 8:1 / / rw\n2 1 8:2 / /mnt/a\\040b rw\n3 1 8:2 /dev /home/dev rw\n");
        assert_eq!(
            host_path(Path::new("/src/ui"), &theirs, &ours),
            Some("/mnt/a b/dev/repos/x/ui".into())
        );
    }

    #[test]
    fn names_the_agent_session() {
        let fake = Fake::new();
        for (process, environment, agent, session) in [
            (
                1,
                "CODEX_SESSION_ID=c1\0CLAUDECODE=1\0T3CODE_THREAD_ID=t",
                Some("codex"),
                Some("c1"),
            ),
            (
                2,
                "CLAUDECODE=1\0CLAUDE_CODE_SESSION_ID=s1",
                Some("claude"),
                Some("s1"),
            ),
            (3, "AI_AGENT=other\0CODEX_SESSION_ID=", Some("other"), None),
            (4, "PATH=/bin", None, None),
        ] {
            fake.link(&format!("{process}/cwd"), "/nonexistent");
            fake.link(&format!("{process}/ns/mnt"), "mnt:[1]");
            fake.write(&format!("{process}/environ"), environment);
            let found = fake.proc().context(process).1;
            assert_eq!(
                (found.agent.as_deref(), found.session.as_deref()),
                (agent, session)
            );
        }
        assert_eq!(fake.proc().context(1).1.thread.as_deref(), Some("t"));
    }
}
