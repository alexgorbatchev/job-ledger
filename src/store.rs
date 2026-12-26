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
    pub cpu_seconds: f64,
    pub peak_rss_bytes: i64,
    pub written_bytes: i64,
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
INSERT INTO relay_jobs
SELECT * FROM jsonb_to_recordset($1::text::jsonb) AS new(id text, worker text, workspace text,
    project text, name text, kind text, state text, exit_code integer, created_at timestamptz,
    updated_at timestamptz, queue_seconds double precision, sync_seconds double precision,
    execution_seconds double precision)
ON CONFLICT (id) DO UPDATE SET worker = excluded.worker, workspace = excluded.workspace,
    project = coalesce(relay_jobs.project, excluded.project), state = excluded.state,
    exit_code = excluded.exit_code, updated_at = excluded.updated_at,
    queue_seconds = excluded.queue_seconds, sync_seconds = excluded.sync_seconds,
    execution_seconds = excluded.execution_seconds";

const ADD_FILESYSTEMS: &str = "
INSERT INTO filesystems
SELECT host, mount, to_timestamp(at), size_bytes, available_bytes
FROM jsonb_to_recordset($1::text::jsonb) AS new(host text, mount text, at double precision,
    size_bytes bigint, available_bytes bigint)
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
                sum(cpu_seconds), max(peak_rss_bytes), sum(written_bytes)::bigint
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
                cpu_seconds: row.get(5),
                peak_rss_bytes: row.get(6),
                written_bytes: row.get(7),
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
