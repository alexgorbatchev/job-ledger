---
name: job-ledger
description: Use when checking what tests, checks or builds cost in time, processor cores, memory or disk, finding the slowest or most expensive project, command or test file, finding what fills a disk, or operating the job-ledger recorder service.
author: alexgorbatchev
metadata:
  created_on: 2026-12-26 06:40
  last_modified: 2026-12-26 10:30
  status: current
---

`job-ledger` reads a database of development jobs: tests, checks, builds and `just` recipes with everything their processes used. A recorder service on each Linux or macOS machine fills it. Set `AGENT=1` for tab-separated rows with a header; without it, tables. Times print as `9.5s`, `90s`, `12m` or `2.5h`, sizes in decimal units.

## Find what is expensive

```sh
AGENT=1 job-ledger job cost --by project --since 1d
AGENT=1 job-ledger job cost --project my-app
AGENT=1 job-ledger job cost --project my-app --command "bun test" --by target
AGENT=1 job-ledger job list --project my-app --command "just check" --limit 5
```

When a command got slower, look at `cores` too. More time on fewer cores means a busy machine; more time on the same cores means more work.

## `job-ledger job cost`

Adds up jobs, those that kept the most cores busy for longest first. Columns: the `--by` key, `runs`, `failed`, `median` and `p95` elapsed time, `total` (elapsed time of all runs), `cores` (busy on average while it ran), `peak_memory` (largest single process), `written` (to disk).

| Flag | Type | Default | Purpose |
| --- | --- | --- | --- |
| `--by` | string | command | `command`, `project` or `target`: what to add up. `project` counts only outermost jobs. `command` and `target` count nested ones, so `just check` includes the `bun test` it ran and the rows overlap. |
| `--project` | string | all | Repository name from the Git origin, the same for every worktree. |
| `--command` | string | all | Exact command name, such as `just check`, `cargo test` or `bun gate.ts`. |
| `--since` | string, parsed as float64 seconds | 7d | A number followed by `m`, `h`, `d` or `w`. |
| `--limit` | int64 | 20 | Most rows, 1 to 1000. |

## `job-ledger job list`

Lists jobs, newest first, with `started` (UTC), `host`, `project`, `command`, `target`, `result` (`ok`, `exit N`, `running`, or `unknown` when the exit was missed), `time`, `cores` and `peak_memory`. Takes `--project`, `--command`, `--since` and `--limit` as above.

A signal shows as 128 plus its number: `exit 137` was killed. Running jobs appear after one minute and update every minute.

## `job-ledger disk usage`

Shows the latest directory sizes, largest first: `host`, the `--by` key, `size`, `rebuildable` (dependencies and build output) and `grown` (change since the oldest measurement in the period, `unknown` when there is only one). Measured four times a day, so a cleanup shows up hours later. Copies that share storage count in full.

| Flag | Type | Default | Purpose |
| --- | --- | --- | --- |
| `--by` | string | area | `area` (such as checkouts or caches, named in the configuration), `project` or `path`. |
| `--project` | string | all | Only directories of this project. |
| `--since` | string, parsed as float64 seconds | 7d | Period for `grown`. |
| `--limit` | int64 | 20 | Most rows, 1 to 1000. |

```sh
AGENT=1 job-ledger disk usage --by project
AGENT=1 job-ledger disk usage --by path --project my-app
```

## `job-ledger recorder serve`

Records until SIGINT or SIGTERM. Needs root on Linux and the user's own account on macOS, and one instance per machine. It changes nothing about the jobs. On macOS it looks at processes once a second, so shorter ones are missed and `written` is a lower bound. Records wait in the spool while the database is unavailable. Creates and upgrades the database tables at start and deletes expired records daily.

CPU and memory use of work handed to a daemon, such as `docker build`, is not included.

## Configuration

`--config` (path) names the file; the default is `~/.config/job-ledger/job-ledger.toml` when it exists, else `/etc/job-ledger.toml`.

```toml
database = "postgres://user:password@host/job_ledger"  # required
host = "build-1"                        # name of this machine; default: its host name
spool = "/var/lib/job-ledger/spool"     # default; on macOS, name a directory of the user
relay_jobs = "/home/me/.local/state/relay-jobs"  # import a coordinator's job records; default: none
relay_worker = "/home/me/.local/state/relay-jobs-worker"  # name jobs other coordinators sent here; default: none
filesystems = ["/"]                     # mount points whose free space is recorded; default
retention_days = 400                    # default

[areas]                                 # directories to measure on those mounts; default: none
checkouts = ["/home/me/repos/*"]        # `*` stands for any one name; the deepest match wins
```

Reading needs only `database`.

## Everything else

- `AGENT`: `1`, `true` or `yes` selects agent output.
- `job-ledger help`, `-h`, `--help` (bool) and `-V`, `--version` (bool).
- `job-ledger completion <shell>` prints a completion script.
- `job-ledger skill` prints how to install this skill; `job-ledger skill install <dir>` installs it.

Exit status is 0 on success, 1 on failure and 2 for a wrong command line. Errors start with `ERR:`.
