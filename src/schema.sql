-- Recorders on several machines may start together.
SELECT pg_advisory_xact_lock(7302914);

CREATE TABLE IF NOT EXISTS jobs (
    id text PRIMARY KEY,
    parent text,
    host text NOT NULL,
    name text NOT NULL,
    kind text NOT NULL,
    target text,
    project text,
    directory text NOT NULL,
    branch text,
    workspace text,
    agent text,
    session text,
    thread text,
    started_at timestamptz NOT NULL,
    seconds double precision NOT NULL,
    cpu_seconds double precision NOT NULL,
    peak_rss_bytes bigint NOT NULL,
    read_bytes bigint NOT NULL,
    written_bytes bigint NOT NULL,
    processes integer NOT NULL,
    running boolean NOT NULL,
    exit_code integer,
    complete boolean NOT NULL,
    reported_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS jobs_started_at ON jobs (started_at);
CREATE INDEX IF NOT EXISTS jobs_name ON jobs (name, started_at);

CREATE TABLE IF NOT EXISTS relay_jobs (
    id text PRIMARY KEY,
    worker text,
    workspace text,
    project text,
    name text NOT NULL,
    kind text NOT NULL,
    state text NOT NULL,
    exit_code integer,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    queue_seconds double precision,
    sync_seconds double precision,
    execution_seconds double precision
);
-- True for the worker's copy of a record, which the coordinator's replaces.
ALTER TABLE relay_jobs ADD COLUMN IF NOT EXISTS from_worker boolean NOT NULL DEFAULT false;
CREATE INDEX IF NOT EXISTS relay_jobs_created_at ON relay_jobs (created_at);
CREATE INDEX IF NOT EXISTS relay_jobs_workspace ON relay_jobs (workspace, created_at);

CREATE TABLE IF NOT EXISTS filesystems (
    host text NOT NULL,
    mount text NOT NULL,
    at timestamptz NOT NULL,
    size_bytes bigint NOT NULL,
    available_bytes bigint NOT NULL,
    PRIMARY KEY (host, mount, at)
);

CREATE TABLE IF NOT EXISTS directories (
    host text NOT NULL,
    at timestamptz NOT NULL,
    area text NOT NULL,
    path text NOT NULL,
    project text,
    workspace text,
    bytes bigint NOT NULL,
    rebuildable_bytes bigint NOT NULL,
    PRIMARY KEY (host, at, path)
);

-- Jobs with their project resolved. A job is still running only while its recorder says so.
CREATE OR REPLACE VIEW runs AS
SELECT
    jobs.id, jobs.parent, jobs.host, jobs.name, jobs.kind, jobs.target,
    coalesce(jobs.project, relay.project, 'unknown') AS project,
    jobs.directory, jobs.branch, jobs.agent, jobs.session, jobs.thread,
    jobs.started_at, jobs.seconds, jobs.cpu_seconds, jobs.peak_rss_bytes,
    jobs.read_bytes, jobs.written_bytes, jobs.processes, jobs.exit_code, jobs.complete,
    jobs.running AND jobs.reported_at > now() - interval '5 minutes' AS running,
    NOT jobs.running AND jobs.exit_code <> 0 AS failed,
    jobs.parent IS NULL AS outermost
FROM jobs
LEFT JOIN LATERAL (
    SELECT relay_jobs.project FROM relay_jobs
    WHERE jobs.workspace IS NOT NULL
      AND relay_jobs.workspace = jobs.workspace
      AND relay_jobs.project IS NOT NULL
    ORDER BY relay_jobs.created_at DESC
    LIMIT 1
) AS relay ON true;

-- Directory sizes with their project resolved.
CREATE OR REPLACE VIEW disk_use AS
SELECT
    directories.host, directories.at, directories.area, directories.path,
    coalesce(directories.project, relay.project) AS project,
    directories.bytes, directories.rebuildable_bytes
FROM directories
LEFT JOIN LATERAL (
    SELECT relay_jobs.project FROM relay_jobs
    WHERE directories.workspace IS NOT NULL
      AND relay_jobs.workspace = directories.workspace
      AND relay_jobs.project IS NOT NULL
    ORDER BY relay_jobs.created_at DESC
    LIMIT 1
) AS relay ON true;
