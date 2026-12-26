//! The Postgres database that holds every machine's records.

use crate::spool::Batch;
use postgres::{Client, Config, NoTls, types::ToSql};
use std::{error::Error as _, fmt, str::FromStr, time::Duration};

#[derive(Debug)]
pub struct Error {
    message: String,
    permanent: bool,
}

impl Error {
    /// Whether the database refuses the data itself, so trying again cannot help.
    pub fn is_permanent(&self) -> bool {
        self.permanent
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "database: {}", self.message)
    }
}

impl std::error::Error for Error {}

impl From<postgres::Error> for Error {
    fn from(error: postgres::Error) -> Self {
        // The error alone reads "db error"; its source says what happened.
        Self {
            message: match error.source() {
                Some(source) => format!("{error}: {source}"),
                None => error.to_string(),
            },
            // Classes 21 to 23: cardinality, data and constraint violations.
            permanent: error
                .code()
                .is_some_and(|state| ["21", "22", "23"].contains(&&state.code()[..2])),
        }
    }
}

pub struct Store(Client);

/// What to add up in a cost report.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Group {
    Project,
    Command,
    Target,
}

#[derive(Clone, Debug, Default)]
pub struct Filter {
    pub project: Option<String>,
    pub name: Option<String>,
    pub since_seconds: f64,
    pub limit: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Cost {
    pub key: String,
    pub runs: i64,
    pub failed: i64,
    pub median_seconds: f64,
    pub p95_seconds: f64,
    /// Elapsed time of all runs together.
    pub seconds: f64,
    pub cpu_seconds: f64,
    pub peak_rss_bytes: i64,
    pub written_bytes: i64,
}

/// How to group directories in a disk report.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Space {
    Area,
    Project,
    Path,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Use {
    pub host: String,
    pub key: String,
    pub bytes: i64,
    pub rebuildable_bytes: i64,
    /// Change since the oldest measurement in the period, when there is an older one.
    pub grown_bytes: Option<i64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    pub started_at: String,
    pub host: String,
    pub project: String,
    pub name: String,
    pub target: Option<String>,
    pub seconds: f64,
    pub cpu_seconds: f64,
    pub peak_rss_bytes: i64,
    pub exit_code: Option<i32>,
    pub running: bool,
}

const ADD_JOBS: &str = "
INSERT INTO jobs (id, parent, host, name, kind, target, project, directory, branch, workspace,
    agent, session, thread, started_at, seconds, cpu_seconds, peak_rss_bytes, read_bytes,
    written_bytes, processes, running, exit_code, complete)
SELECT id, parent, host, name, kind, target, project, directory, branch, workspace,
    agent, session, thread, to_timestamp(started_at), seconds, cpu_seconds, peak_rss_bytes,
    read_bytes, written_bytes, processes, running, exit_code, complete
FROM jsonb_to_recordset($1::text::jsonb) AS new(id text, parent text, host text, name text,
    kind text, target text, project text, directory text, branch text, workspace text,
    agent text, session text, thread text, started_at double precision,
    seconds double precision, cpu_seconds double precision, peak_rss_bytes bigint,
    read_bytes bigint, written_bytes bigint, processes integer, running boolean,
    exit_code integer, complete boolean)
ON CONFLICT (id) DO UPDATE SET seconds = excluded.seconds, cpu_seconds = excluded.cpu_seconds,
    peak_rss_bytes = excluded.peak_rss_bytes, read_bytes = excluded.read_bytes,
    written_bytes = excluded.written_bytes, processes = excluded.processes,
    running = excluded.running, exit_code = excluded.exit_code, complete = excluded.complete,
    reported_at = now()
WHERE jobs.running";

const ADD_RELAY_JOBS: &str = "
INSERT INTO relay_jobs (id, worker, workspace, project, name, kind, state, exit_code, created_at,
    updated_at, queue_seconds, sync_seconds, execution_seconds, from_worker)
SELECT id, worker, workspace, project, name, kind, state, exit_code, created_at, updated_at,
    queue_seconds, sync_seconds,
    -- A worker keeps no timings, only when its part began and when it ended.
    CASE WHEN from_worker AND exit_code IS NOT NULL
        THEN extract(epoch FROM updated_at - created_at) ELSE execution_seconds END,
    from_worker
FROM jsonb_to_recordset($1::text::jsonb) AS new(id text, worker text, workspace text,
    project text, name text, kind text, state text, exit_code integer, created_at timestamptz,
    updated_at timestamptz, queue_seconds double precision, sync_seconds double precision,
    execution_seconds double precision, from_worker boolean)
ON CONFLICT (id) DO UPDATE SET worker = excluded.worker, workspace = excluded.workspace,
    project = CASE WHEN relay_jobs.from_worker AND NOT excluded.from_worker
        THEN coalesce(excluded.project, relay_jobs.project)
        ELSE coalesce(relay_jobs.project, excluded.project) END,
    state = excluded.state, exit_code = excluded.exit_code, created_at = excluded.created_at,
    updated_at = excluded.updated_at, queue_seconds = excluded.queue_seconds,
    sync_seconds = excluded.sync_seconds, execution_seconds = excluded.execution_seconds,
    from_worker = excluded.from_worker
WHERE relay_jobs.from_worker OR NOT excluded.from_worker";

const ADD_FILESYSTEMS: &str = "
INSERT INTO filesystems
SELECT host, mount, to_timestamp(at), size_bytes, available_bytes
FROM jsonb_to_recordset($1::text::jsonb) AS new(host text, mount text, at double precision,
    size_bytes bigint, available_bytes bigint)
ON CONFLICT DO NOTHING";

const ADD_DIRECTORIES: &str = "
INSERT INTO directories
SELECT host, to_timestamp(at), area, path, project, workspace, bytes, rebuildable_bytes
FROM jsonb_to_recordset($1::text::jsonb) AS new(host text, at double precision, area text,
    path text, project text, workspace text, bytes bigint, rebuildable_bytes bigint)
ON CONFLICT DO NOTHING";

fn json(rows: &impl serde::Serialize) -> Result<String, Error> {
    serde_json::to_string(rows).map_err(|error| Error {
        message: error.to_string(),
        permanent: true,
    })
}

impl Store {
    pub fn connect(url: &str) -> Result<Self, Error> {
        let mut config = Config::from_str(url)?;
        config
            .application_name("job-ledger")
            .connect_timeout(Duration::from_secs(5))
            .tcp_user_timeout(Duration::from_secs(20))
            .keepalives_idle(Duration::from_secs(30));
        Ok(Self(config.connect(NoTls)?))
    }

    /// Creates what is missing and removes records older than `retention_days`.
    pub fn prepare(&mut self, retention_days: u32) -> Result<(), Error> {
        self.0
            .batch_execute(&format!("BEGIN;{}COMMIT;", include_str!("schema.sql")))?;
        for (table, column) in [
            ("jobs", "started_at"),
            ("relay_jobs", "created_at"),
            ("filesystems", "at"),
            ("directories", "at"),
        ] {
            let query =
                format!("DELETE FROM {table} WHERE {column} < now() - make_interval(days => $1)");
            self.0.execute(&query, &[&(retention_days as i32)])?;
        }
        Ok(())
    }

    /// Writes a batch whole or not at all. Writing it again changes nothing.
    pub fn write(&mut self, batch: &Batch) -> Result<(), Error> {
        let mut transaction = self.0.transaction()?;
        transaction.execute(ADD_JOBS, &[&json(&batch.jobs)?])?;
        transaction.execute(ADD_RELAY_JOBS, &[&json(&batch.relay_jobs)?])?;
        transaction.execute(ADD_FILESYSTEMS, &[&json(&batch.filesystems)?])?;
        transaction.execute(ADD_DIRECTORIES, &[&json(&batch.directories)?])?;
        Ok(transaction.commit()?)
    }

    pub fn costs(&mut self, group: Group, filter: &Filter) -> Result<Vec<Cost>, Error> {
        // Jobs nest, so adding up a project counts only the outermost ones.
        let (key, which) = match group {
            Group::Project => ("project", "outermost"),
            Group::Command => ("name", "true"),
            Group::Target => ("target", "target IS NOT NULL"),
        };
        let query = format!(
            "SELECT {key}, count(*), count(*) FILTER (WHERE failed),
                percentile_cont(0.5) WITHIN GROUP (ORDER BY seconds),
                percentile_cont(0.95) WITHIN GROUP (ORDER BY seconds),
                sum(seconds), sum(cpu_seconds), max(peak_rss_bytes), sum(written_bytes)::bigint
             FROM runs
             WHERE {which} AND ($1::text IS NULL OR project = $1) AND ($2::text IS NULL OR name = $2)
                AND started_at > now() - make_interval(secs => $3)
             GROUP BY 1 ORDER BY sum(cpu_seconds) DESC LIMIT $4"
        );
        let rows = self.0.query(&query, &filter.parameters())?;
        Ok(rows
            .iter()
            .map(|row| Cost {
                key: row.get(0),
                runs: row.get(1),
                failed: row.get(2),
                median_seconds: row.get(3),
                p95_seconds: row.get(4),
                seconds: row.get(5),
                cpu_seconds: row.get(6),
                peak_rss_bytes: row.get(7),
                written_bytes: row.get(8),
            })
            .collect())
    }

    /// What the latest measurement of each machine found, largest first.
    pub fn space(
        &mut self,
        group: Space,
        project: Option<&str>,
        since_seconds: f64,
        limit: i64,
    ) -> Result<Vec<Use>, Error> {
        let key = match group {
            Space::Area => "area",
            Space::Project => "coalesce(project, 'none')",
            Space::Path => "path",
        };
        let query = format!(
            "SELECT host, {key},
                coalesce(sum(bytes) FILTER (WHERE at = latest), 0)::bigint AS now,
                coalesce(sum(rebuildable_bytes) FILTER (WHERE at = latest), 0)::bigint,
                CASE WHEN bool_or(earliest < latest) THEN
                    (coalesce(sum(bytes) FILTER (WHERE at = latest), 0)
                        - coalesce(sum(bytes) FILTER (WHERE at = earliest), 0))::bigint END
             FROM (SELECT host, max(at) AS latest, min(at) AS earliest FROM directories
                WHERE at > now() - make_interval(secs => $2) GROUP BY host) AS measured
             JOIN disk_use USING (host)
             WHERE at IN (latest, earliest) AND ($1::text IS NULL OR project = $1)
             GROUP BY 1, 2 ORDER BY now DESC, 1, 2 LIMIT $3"
        );
        let rows = self.0.query(&query, &[&project, &since_seconds, &limit])?;
        Ok(rows
            .iter()
            .map(|row| Use {
                host: row.get(0),
                key: row.get(1),
                bytes: row.get(2),
                rebuildable_bytes: row.get(3),
                grown_bytes: row.get(4),
            })
            .collect())
    }

    pub fn runs(&mut self, filter: &Filter) -> Result<Vec<Run>, Error> {
        let rows = self.0.query(
            "SELECT to_char(started_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'), host,
                project, name, target, seconds, cpu_seconds, peak_rss_bytes, exit_code, running
             FROM runs
             WHERE ($1::text IS NULL OR project = $1) AND ($2::text IS NULL OR name = $2)
                AND started_at > now() - make_interval(secs => $3)
             ORDER BY started_at DESC LIMIT $4",
            &filter.parameters(),
        )?;
        Ok(rows
            .iter()
            .map(|row| Run {
                started_at: row.get(0),
                host: row.get(1),
                project: row.get(2),
                name: row.get(3),
                target: row.get(4),
                seconds: row.get(5),
                cpu_seconds: row.get(6),
                peak_rss_bytes: row.get(7),
                exit_code: row.get(8),
                running: row.get(9),
            })
            .collect())
    }
}

impl Filter {
    fn parameters(&self) -> [&(dyn ToSql + Sync); 4] {
        [&self.project, &self.name, &self.since_seconds, &self.limit]
    }
}
