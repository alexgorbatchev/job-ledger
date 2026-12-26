//! Job records of a relay-jobs coordinator. They cover machines the recorder does not
//! run on, and name the project behind every worker workspace.

use crate::{
    command::{Kind, recognize},
    project::{locate, name_from_path, session_project},
};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct RelayJob {
    pub id: String,
    pub worker: Option<String>,
    pub workspace: Option<String>,
    pub project: Option<String>,
    pub name: String,
    pub kind: Kind,
    pub state: String,
    pub exit_code: Option<i32>,
    pub created_at: String,
    pub updated_at: String,
    pub queue_seconds: Option<f64>,
    pub sync_seconds: Option<f64>,
    pub execution_seconds: Option<f64>,
}

#[derive(Deserialize)]
struct Record {
    id: String,
    #[serde(default)]
    source: PathBuf,
    spec: Spec,
    state: String,
    worker: Option<String>,
    workspace: Option<PathBuf>,
    exit_code: Option<i32>,
    created: String,
    updated: String,
    #[serde(default)]
    timings: Timings,
}

#[derive(Deserialize)]
struct Spec {
    #[serde(default)]
    command: Vec<String>,
}

#[derive(Default, Deserialize)]
struct Timings {
    queue_ms: Option<f64>,
    sync_ms: Option<f64>,
    execution_ms: Option<f64>,
}

impl From<Record> for RelayJob {
    fn from(record: Record) -> Self {
        let seconds = |millis: Option<f64>| millis.map(|millis| millis / 1e3);
        let command = recognize(&record.spec.command);
        let finished = !matches!(record.state.as_str(), "queued" | "pending" | "running");
        let program = record
            .spec
            .command
            .first()
            .map(String::as_str)
            .unwrap_or_default();
        Self {
            id: record.id,
            worker: record.worker.filter(|worker| !worker.is_empty()),
            workspace: record
                .workspace
                .and_then(|path| Some(path.file_name()?.to_str()?.to_owned())),
            project: if record.source.is_dir() {
                locate(&record.source).project
            } else {
                name_from_path(&record.source)
            }
            .or_else(|| session_project(&record.source)),
            kind: command.as_ref().map_or(Kind::Other, |command| command.kind),
            name: command.map_or_else(
                || program.rsplit('/').next().unwrap_or_default().to_owned(),
                |command| command.name,
            ),
            state: record.state,
            exit_code: record.exit_code.filter(|_| finished),
            created_at: record.created,
            updated_at: record.updated,
            queue_seconds: seconds(record.timings.queue_ms),
            sync_seconds: seconds(record.timings.sync_ms),
            execution_seconds: seconds(record.timings.execution_ms),
        }
    }
}

pub struct Importer {
    jobs: PathBuf,
    /// Records changed before this moment were already returned.
    seen: SystemTime,
}

impl Importer {
    pub fn new(state: &Path) -> Self {
        Self {
            jobs: state.join("jobs"),
            seen: SystemTime::UNIX_EPOCH,
        }
    }

    /// Records changed since the last call. Unreadable ones are skipped: the coordinator
    /// replaces them whole, so the next change brings them back.
    pub fn changed(&mut self) -> io::Result<Vec<RelayJob>> {
        let mut newest = self.seen;
        let mut jobs = Vec::new();
        for entry in fs::read_dir(&self.jobs)? {
            let path = entry?.path().join("record.json");
            let Ok(modified) = fs::metadata(&path).and_then(|metadata| metadata.modified()) else {
                continue;
            };
            if modified <= self.seen {
                continue;
            }
            newest = newest.max(modified);
            if let Ok(bytes) = fs::read(&path)
                && let Ok(record) = serde_json::from_slice::<Record>(&bytes)
            {
                jobs.push(record.into());
            }
        }
        // Another record may still be written with the same timestamp.
        if newest > self.seen {
            self.seen = newest - Duration::from_millis(1);
        }
        Ok(jobs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(state: &Path, id: &str, text: &str) {
        let directory = state.join("jobs").join(id);
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join("record.json"), text).unwrap();
    }

    fn json(id: &str, state: &str) -> String {
        format!(
            r#"{{"id":"{id}","source":"/gone/repos/studio","spec":{{"command":["bun","scripts/gate.ts","--token","s3cret"]}},
            "state":"{state}","worker":"w","workspace":"/h/workspaces/abc","exit_code":-1,
            "created":"2026-12-26T08:04:08.208307655Z","updated":"2026-12-26T08:05:10Z",
            "timings":{{"queue_ms":1500}}}}"#
        )
    }

    #[test]
    fn imports_each_record_when_it_changes() {
        let temp = tempfile::tempdir().unwrap();
        record(temp.path(), "a", &json("a", "running"));
        record(temp.path(), "broken", "{");
        fs::create_dir_all(temp.path().join("jobs/empty")).unwrap();
        let mut importer = Importer::new(temp.path());
        let jobs = importer.changed().unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(
            (jobs[0].name.as_str(), jobs[0].kind),
            ("bun gate.ts", Kind::Check)
        );
        assert_eq!(jobs[0].project.as_deref(), Some("studio"));
        assert_eq!(jobs[0].workspace.as_deref(), Some("abc"));
        assert_eq!(
            (jobs[0].exit_code, jobs[0].queue_seconds),
            (None, Some(1.5))
        );
        assert!(!serde_json::to_string(&jobs).unwrap().contains("s3cret"));

        std::thread::sleep(Duration::from_millis(20));
        record(temp.path(), "a", &json("a", "failed"));
        let again = importer.changed().unwrap();
        assert_eq!((again.len(), again[0].exit_code), (1, Some(-1)));
    }

    #[test]
    fn names_unrecognized_commands_by_their_program() {
        let temp = tempfile::tempdir().unwrap();
        record(
            temp.path(),
            "a",
            r#"{"id":"a","spec":{"command":["/bin/bash","-c","x"]},"state":"succeeded","worker":"","created":"c","updated":"u"}"#,
        );
        let jobs = Importer::new(temp.path()).changed().unwrap();
        assert_eq!((jobs[0].name.as_str(), jobs[0].kind), ("bash", Kind::Other));
        assert_eq!((&jobs[0].worker, &jobs[0].project), (&None, &None));
        assert!(Importer::new(Path::new("/nonexistent")).changed().is_err());
    }
}
