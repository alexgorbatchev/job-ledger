---
name: job-ledger
description: Use when checking what tests, checks or builds cost in time, CPU, memory or disk, finding the slowest or most expensive project, command or test file, or operating the job-ledger recorder service.
author: alexgorbatchev
metadata:
  created_on: 2026-12-26 06:40
  last_modified: 2026-12-26 06:40
  status: current
---

`job-ledger` reads a database of development jobs: tests, checks, builds and `just` recipes with everything their processes used. A recorder service on each Linux machine fills it. Set `AGENT=1` for tab-separated rows with a header; without it, tables. Times print as `9.5s`, `90s`, `12m` or `2.5h`, sizes in decimal units.

## Find what is expensive

```sh
AGENT=1 job-ledger job cost --by project --since 1d
AGENT=1 job-ledger job cost --project my-app
AGENT=1 job-ledger job cost --project my-app --command "bun test" --by target
AGENT=1 job-ledger job list --project my-app --command "just check" --limit 5
```

Compare `cpu` before `median`: elapsed time also grows when the machine is busy, CPU time does not.

## `job-ledger job cost`

Adds up jobs, most CPU time first. Columns: the `--by` key, `runs`, `failed`, `median`, `p95`, `cpu` (total), `peak_memory` (largest single process), `written` (to disk).

| Flag | Type | Default | Purpose |
| --- | --- | --- | --- |
| `--by` | string | command | `command`, `project` or `target`: what to add up. `project` counts only outermost jobs. `command` and `target` count nested ones, so `just check` includes the `bun test` it ran and the rows overlap. |
| `--project` | string | all | Repository name from the Git origin, the same for every worktree. |
| `--command` | string | all | Exact command name, such as `just check`, `cargo test` or `bun gate.ts`. |
| `--since` | string, parsed as float64 seconds | 7d | A number followed by `m`, `h`, `d` or `w`. |
| `--limit` | int64 | 20 | Most rows, 1 to 1000. |

## `job-ledger job list`

Lists jobs, newest first, with `started` (UTC), `host`, `project`, `command`, `target`, `result` (`ok`, `exit N`, `running`, or `unknown` when the exit was missed), `time`, `cpu` and `peak_memory`. Takes `--project`, `--command`, `--since` and `--limit` as above.

A signal shows as 128 plus its number: `exit 137` was killed. Running jobs appear after one minute and update every minute.

## `job-ledger recorder serve`

Records until SIGINT or SIGTERM. Needs Linux and root, and one instance per machine. It reads process events from the kernel and changes nothing about the jobs. Records wait in the spool while the database is unavailable. Creates and upgrades the database tables at start and deletes expired records daily.

CPU and memory use of work handed to a daemon, such as `docker build`, is not included.

## Configuration

`--config` (path) names the file; the default is `~/.config/job-ledger/job-ledger.toml` when it exists, else `/etc/job-ledger.toml`.

```toml
database = "postgres://user:password@host/job_ledger"  # required
host = "build-1"                        # name of this machine; default: its host name
spool = "/var/lib/job-ledger/spool"     # default
relay_jobs = "/home/me/.local/state/relay-jobs"  # import a coordinator's job records; default: none
filesystems = ["/"]                     # mount points whose free space is recorded; default
retention_days = 400                    # default
```

Reading needs only `database`.

## Everything else

- `AGENT`: `1`, `true` or `yes` selects agent output.
- `job-ledger help`, `-h`, `--help` (bool) and `-V`, `--version` (bool).
- `job-ledger completion <shell>` prints a completion script.
- `job-ledger skill` prints how to install this skill; `job-ledger skill install <dir>` installs it.

Exit status is 0 on success, 1 on failure and 2 for a wrong command line. Errors start with `ERR:`.
