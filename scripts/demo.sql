-- Invented records of one week, ending now. Every name in here is made up.
SELECT setseed(0.42);

-- growth: how much longer a run takes at the end of the week than at its start.
CREATE TEMP TABLE habits (project text, name text, target text, kind text, host text, per_day int,
    seconds float, cores float, failing float, growth float, written bigint, processes int);
INSERT INTO habits VALUES
    ('web-shop',      'just check',            NULL,                       'check', 'build-1',     16, 340, 9.5, 0.22, 1.9, 900e6, 420),
    ('web-shop',      'bun test',              'src/cart/checkout.test.ts','test',  'workstation', 34,  45, 3.8, 0.31, 1.2,  40e6,  12),
    ('web-shop',      'playwright test',       NULL,                       'test',  'build-1',      9, 610, 7.2, 0.18, 0.3, 700e6, 260),
    ('payments-api',  'go test',               NULL,                       'test',  'workstation', 26, 130, 6.1, 0.12, 0.0, 300e6,  95),
    ('payments-api',  'just check',            NULL,                       'check', 'build-1',     10, 260, 8.0, 0.15, 0.1, 500e6, 180),
    ('data-pipeline', 'cargo test',            NULL,                       'test',  'build-1',     12, 390, 11., 0.17, 0.0, 6e9,   310),
    ('data-pipeline', 'cargo clippy',          NULL,                       'check', 'workstation', 18,  75, 7.5, 0.25, 0.0, 1e9,    88),
    ('mobile-app',    'xcodebuild',            NULL,                       'build', 'laptop',       8, 480, 5.5, 0.14, 0.0, 4e9,   520),
    ('mobile-app',    'swift test',            NULL,                       'test',  'laptop',      14, 120, 3.2, 0.20, 0.0, 200e6,  40),
    ('ui-kit', 'bun test',              NULL,                       'test',  'workstation', 22,  38, 4.4, 0.08, 0.0,  30e6,  25),
    ('ui-kit', 'bun build-storybook',   NULL,                       'build', 'workstation',  5, 150, 3.6, 0.05, 0.2, 800e6,  60),
    ('auth-service',  'pytest',                NULL,                       'test',  'workstation', 20,  62, 2.1, 0.10, 0.0,  20e6,  18),
    ('docs-site',     'just build',            NULL,                       'build', 'laptop',       6,  55, 2.4, 0.04, 0.0, 250e6,  30);

-- Little happens before 8, and some days are busier than others.
CREATE TEMP TABLE planned AS
SELECT habits.*, row_number() OVER () AS number, day,
    now() - make_interval(days => day) - make_interval(secs => 86400 * random()) AS started_at,
    random() AS luck, exp(0.35 * (random() + random() + random() - 1.5)) AS noise
FROM habits, generate_series(0, 6) AS day, LATERAL generate_series(1, round(per_day * (0.7 + 0.6 * random()))::int);
UPDATE planned SET started_at = started_at + interval '9 hours'
WHERE extract(hour FROM started_at) < 8 AND started_at + interval '9 hours' < now() - interval '1 hour';

INSERT INTO jobs (id, host, name, kind, target, project, directory, branch, agent, session, started_at,
    seconds, cpu_seconds, peak_rss_bytes, read_bytes, written_bytes, processes, running, exit_code, complete, reported_at)
SELECT 'job-' || number, host, name, kind, target, project, '/home/me/repos/' || project, 'main',
    CASE WHEN number % 10 < 6 THEN 'claude' WHEN number % 10 < 9 THEN 'codex' END, NULL, started_at,
    took, took * cores * (0.85 + 0.3 * random()), (0.4 + cores / 4) * noise * 1e9, written / 3, written * noise,
    processes, false, CASE WHEN luck < failing THEN 1 ELSE 0 END, true, started_at + make_interval(secs => took)
FROM (
    SELECT *, seconds * noise * (1 + growth * greatest(0, 1 - extract(epoch FROM now() - started_at) / 604800))
        * CASE WHEN luck < failing THEN 0.3 + random() ELSE 1 END AS took
    FROM planned
) AS timed
WHERE started_at + make_interval(secs => took) < now();

-- The tests and compilers that `just check` starts are jobs of their own.
INSERT INTO jobs (id, parent, host, name, kind, project, directory, branch, agent, started_at,
    seconds, cpu_seconds, peak_rss_bytes, read_bytes, written_bytes, processes, running, exit_code, complete, reported_at)
SELECT id || '-' || step.name, id, host, step.name, step.kind, project, directory, branch, agent,
    started_at + make_interval(secs => seconds * step.start), seconds * step.part, cpu_seconds * step.work,
    peak_rss_bytes * step.work, read_bytes / 3, written_bytes / 4, processes / 4, false,
    CASE WHEN step.kind = 'test' THEN exit_code ELSE 0 END, true, reported_at
FROM jobs JOIN (VALUES
    ('web-shop', 'tsc', 'check', 0.02, 0.15, 0.08), ('web-shop', 'bun test', 'test', 0.2, 0.75, 0.82),
    ('payments-api', 'golangci-lint', 'check', 0.02, 0.3, 0.3), ('payments-api', 'go test', 'test', 0.35, 0.6, 0.65)
) AS step (project, name, kind, start, part, work) USING (project)
WHERE jobs.name = 'just check';

-- Running now. They count as running for a day, so that the page can stay open.
INSERT INTO jobs (id, host, name, kind, target, project, directory, branch, agent, started_at,
    seconds, cpu_seconds, peak_rss_bytes, read_bytes, written_bytes, processes, running, complete, reported_at)
SELECT 'running-' || row_number() OVER (), host, name, kind, target, project, '/home/me/repos/' || project, 'main', agent,
    now() - make_interval(secs => seconds), seconds, seconds * cores, 2e9, 1e8, 1e8, processes, true, true, now() + interval '1 day'
FROM (VALUES
    ('build-1', 'just check', 'check', NULL, 'web-shop', 'claude', 412, 10.8, 397),
    ('workstation', 'go test', 'test', './internal/ledger', 'payments-api', 'codex', 96, 6.4, 71),
    ('build-1', 'cargo test', 'test', NULL, 'data-pipeline', 'claude', 233, 5.9, 204),
    ('laptop', 'xcodebuild', 'build', NULL, 'mobile-app', NULL, 305, 5.2, 486),
    ('workstation', 'bun test', 'test', 'src/cart/checkout.test.ts', 'web-shop', 'claude', 71, 3.6, 12),
    ('workstation', 'bun storybook', 'service', NULL, 'ui-kit', 'claude', 15120, 0.2, 38),
    ('workstation', 'vite', 'service', NULL, 'web-shop', NULL, 27900, 0.1, 9)
) AS live (host, name, kind, target, project, agent, seconds, cores, processes);

INSERT INTO relay_jobs (id, worker, project, name, kind, state, exit_code, created_at, updated_at, queue_seconds, sync_seconds, execution_seconds)
SELECT 'relay-' || id, host, project, name, kind, CASE WHEN failed THEN 'failed' ELSE 'succeeded' END, exit_code,
    started_at, started_at + make_interval(secs => seconds), 40 * random() ^ 3, 3 + 4 * random(), seconds
FROM runs WHERE host = 'build-1' AND outermost AND NOT running;

-- Disks fill up and are cleaned now and then.
INSERT INTO filesystems
SELECT host, mount, at, size, size * (1 - least(0.97, used + rise * extract(epoch FROM at - now()) / 604800 + swing * abs(sin(extract(epoch FROM now() - at) / 90000)) ))
FROM (VALUES ('workstation', '/', 2e12, 0.58, 0.10, 0.04), ('build-1', '/', 1e12, 0.88, 0.24, -0.05),
    ('workstation', '/data', 4e12, 0.41, 0.03, 0.01), ('laptop', '/', 1e12, 0.66, 0.05, 0.03)) AS disks (host, mount, size, used, rise, swing),
    generate_series(now() - interval '7 days', now(), interval '20 minutes') AS at;
INSERT INTO filesystems SELECT host, mount, now() + interval '1 day', size_bytes, available_bytes
FROM filesystems WHERE at = (SELECT max(at) FROM filesystems);

INSERT INTO directories
SELECT host, now() - make_interval(hours => ago), area, path, project, NULL,
    size * 1e9 * (1 - grown * ago / 168.0), size * 1e9 * (1 - grown * ago / 168.0) * rebuildable
FROM generate_series(1, 163, 6) AS ago, (VALUES
    ('workstation', 'checkouts', '/home/me/repos/web-shop', 'web-shop', 46, 0.1, 0.8),
    ('workstation', 'checkouts', '/home/me/repos/data-pipeline', 'data-pipeline', 121, 0.35, 0.96),
    ('workstation', 'checkouts', '/home/me/repos/payments-api', 'payments-api', 14, 0.05, 0.4),
    ('workstation', 'checkouts', '/home/me/repos/ui-kit', 'ui-kit', 22, 0.1, 0.85),
    ('workstation', 'checkouts', '/home/me/repos/auth-service', 'auth-service', 6, 0, 0.5),
    ('workstation', 'worktrees', '/home/me/worktrees/web-shop-checkout', 'web-shop', 41, 0.9, 0.9),
    ('workstation', 'worktrees', '/home/me/worktrees/data-pipeline-parquet', 'data-pipeline', 88, 0.7, 0.97),
    ('workstation', 'caches', '/home/me/.cache', NULL, 63, 0.15, 0),
    ('workstation', 'docker', '/var/lib/docker', NULL, 174, 0.2, 0),
    ('workstation', 'other', '/', NULL, 585, 0.01, 0),
    ('build-1', 'relay workspaces', '/home/me/workspaces/web-shop', 'web-shop', 212, 0.45, 0.88),
    ('build-1', 'relay workspaces', '/home/me/workspaces/data-pipeline', 'data-pipeline', 305, 0.5, 0.95),
    ('build-1', 'relay workspaces', '/home/me/workspaces/payments-api', 'payments-api', 58, 0.2, 0.5),
    ('build-1', 'docker', '/var/lib/docker', NULL, 196, 0.3, 0),
    ('build-1', 'other', '/', NULL, 109, 0.02, 0),
    ('laptop', 'checkouts', '/Users/me/repos/mobile-app', 'mobile-app', 94, 0.25, 0.9),
    ('laptop', 'checkouts', '/Users/me/repos/docs-site', 'docs-site', 5, 0, 0.6),
    ('laptop', 'other', '/', NULL, 561, 0.02, 0)
) AS sizes (host, area, path, project, size, grown, rebuildable);
