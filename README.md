`job-ledger` records what tests, checks and builds cost in time, CPU, memory and disk, on every machine you develop on. It is for people who run many projects at once, often through coding agents, and need to see which job is eating the machine.

![The dashboard's table of the most expensive commands, with every run of the selected one charted below it](docs/command.png)

# What It Does

- **Records without wrappers:** Reads the usage the kernel reports for each process, so jobs are measured however they were started; on Linux, in containers too.
- **Adds up whole jobs:** Counts everything a command started toward it. `just check` includes the tests, compilers and browsers below it, and each of those is recorded as well.
- **Names the source:** Stores the project, branch, test files and coding-agent session behind each job, also when relay-jobs moved it to another machine.
- **Covers other machines:** Runs on Linux and macOS, and names the jobs that [relay-jobs](https://github.com/alexgorbatchev/relay-jobs-cli) moved between them.
- **Answers questions:** Ranks projects, commands or test files by CPU time, for people and for agents.

# How It Works

- Run the recorder as a service on each machine, with one Postgres database for all of them.
- Work as usual. Tests, checks, builds and `just` recipes are recognized by their command line.
- Finished jobs reach the database within seconds. Jobs that keep running, such as development servers, are updated every minute.
- Ask `job-ledger job cost` what is expensive, or open the [Grafana dashboard](#dashboard).

# How it Really Works

- **Source on Linux:** The recorder listens to the kernel's process connector and taskstats sockets, which needs root. It reads `/proc` to learn a job's command, directory and session. It never touches the jobs.
- **Source on macOS:** The recorder looks at your own processes once a second, without root, and the kernel tells it when each one exits. Processes that come and go between two looks are missed; their CPU time still counts toward the job that waited for them, their disk writes do not.
- **Nesting:** The tests that `just check` starts are a job of their own, and count toward `just check` too. One that lasts less than a second only counts toward the job around it, because tests start commands by the hundred.
- **Privacy:** Only the command's name and its file arguments are stored. Other arguments and the environment are read but never written, because they can hold secrets.
- **Disk use:** Four times a day a low-priority pass over `filesystems` measures the directories in `areas`; everything else counts as `other`. Dependencies in `node_modules` and marked build output are reported as rebuildable. A hard-linked file is divided between its links. Copies that share storage on XFS or Btrfs count in full, so the sum can exceed what the disk holds. On macOS only the directories in `areas` are entered, so that no privacy prompt appears, and `other` is the rest of the used space.
- **Outages:** Records wait in the `spool` directory while the database is out of reach, for example while a laptop travels, and are sent when it is back. There is room for eleven days of constant activity; after that the oldest go first.
- **Sleep:** Time the machine spends asleep does not count toward a job.
- **Gaps:** Jobs already running when the recorder starts are marked incomplete, because part of what they used is unknown. Work handed to a daemon, such as `docker build`, is not counted. On Linux a container counts toward the job whose `docker run` waits for it, when it mounts the same checkout; a detached one is a job of its own.
- **Output:** Results go to stdout, errors to stderr. `AGENT=1` prints tab-separated rows. The exit status is 0, 1 for a failure or 2 for a wrong command line.

# Setup

- [Postgres](https://www.postgresql.org/) 16 or newer holds the records. The recorder creates its tables.
- `/etc/job-ledger.toml` configures the recorder. `~/.config/job-ledger/job-ledger.toml` can give your own account a read-only connection; it needs only `database`.

```toml
database = "postgres://user:password@host/job_ledger"
host = "build-1"                                  # default: the host name
spool = "/var/lib/job-ledger/spool"               # default; on macOS, name a directory of your own
relay_jobs = "/home/me/.local/state/relay-jobs"   # default: no import of a coordinator's records
relay_worker = "/home/me/.local/state/relay-jobs-worker"  # default: no import of a worker's records
filesystems = ["/"]                               # default; free space is recorded
retention_days = 400                              # default

[areas]                                           # default: none; directories to measure
checkouts = ["/home/me/repos/*"]                  # `*` stands for any one name
docker = ["/var/lib/docker", "/var/lib/containerd"]
```

To install from a checkout:

```sh
just build
sudo deploy/postgres/install.sh 192.0.2.10 10.0.0.2   # optional: Postgres in Docker on port 5433
sudo deploy/install-recorder.sh                       # after writing /etc/job-ledger.toml
```

`install-recorder.sh` also takes the paths of a binary and of a configuration file to install. On macOS, start `job-ledger recorder serve` from a LaunchAgent of your own account.

The database's passwords are in `/etc/job-ledger/postgres/.env`: `job_ledger` writes, `job_ledger_reader` only reads.

# Quick Start

```sh
sudo job-ledger recorder serve   # without sudo on macOS
job-ledger job cost --by project --since 1d
job-ledger job cost --project my-app --command "bun test" --by target
job-ledger job list --project my-app --limit 5
job-ledger disk usage --by project
```

Sample Output (`AGENT=1 job-ledger job cost`):

```text
command	runs	failed	median	p95	total	cores	peak_memory	written
bun test	4	2	90s	90s	6m	2.0	2.0GB	20MB
```

# Options & Flags

| Flag | Short | Default | Description |
| :--- | :--- | :--- | :--- |
| `--config <path>` | | `~/.config/job-ledger/job-ledger.toml`, else `/etc/job-ledger.toml` | Configuration file |
| `--help` | `-h` | | Print help |
| `--version` | `-V` | | Print the version |

`job-ledger job cost` and `job-ledger job list`:

| Flag | Short | Default | Description |
| :--- | :--- | :--- | :--- |
| `--by <key>` | | `command` | `job cost` only: add up by `command`, `project` or `target` |
| `--project <name>` | | all | Only this project |
| `--command <name>` | | all | Only this command, such as `"just check"` |
| `--since <span>` | | `7d` | How far back to look: a number and `m`, `h`, `d` or `w` |
| `--limit <n>` | | `20` | Most rows to print, up to 1000 |

`job-ledger disk usage` takes `--project`, `--limit`, and:

| Flag | Short | Default | Description |
| :--- | :--- | :--- | :--- |
| `--by <key>` | | `area` | Add up by `area`, `project` or `path` |
| `--since <span>` | | `7d` | Period that `grown` compares with |

# Dashboard

[`deploy/grafana/dashboard.json`](deploy/grafana/dashboard.json) is a dashboard for [Grafana](https://grafana.com/) 12. It shows what runs now, which projects keep the machines busy, how long every run of a command took, and what fills the disks. The records in these pictures are invented.

![Totals, jobs running now, share of the work by project and busy cores by machine](docs/overview.png)

![Disk use over time, by kind, by project and by directory](docs/disks.png)

- **Data source:** Add the database to Grafana as a PostgreSQL data source with the UID `job-ledger`, reading as `job_ledger_reader`. [`deploy/grafana/datasource.yaml`](deploy/grafana/datasource.yaml) does this when you provision Grafana from files.
- **Dashboard:** Import `dashboard.json`, or put it in a provisioned dashboard directory.

# License

[MIT](LICENSE)
