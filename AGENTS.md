# job-ledger

Rust CLI and Linux service that records what development jobs cost. The usage skill is `skills/job-ledger/SKILL.md`.

Load the `programming` skill before changing code, tests, recipes or CI, and `docs-writer` before changing README.md or this file.

## Commands

- `just setup`: prepare the toolchain. `just run <args>` and `just run-ai <args>`: run from source.
- `just test [cargo test arguments]`: tests against a throwaway Postgres container. `just test --lib` needs no database, but the recipe starts one anyway; use `cargo test --lib` while editing.
- `just check`: formatting, strict Clippy, every test, 90% line and function coverage.
- `just build`: write `bin/job-ledger`.

`tests/recorder.rs` records a real job through the kernel. It needs passwordless sudo and skips without it.

## Architecture

- `src/kernel.rs` owns the netlink sockets; `src/events.rs` decodes their datagrams and is pure.
- `src/tracker.rs` turns events into jobs. It reads processes only through the `Processes` trait, which `src/procfs.rs` implements.
- `src/command.rs` decides which command lines are jobs. `src/project.rs` names the project of a directory.
- `src/recorder.rs` runs the loop on one thread and writes batches to `src/spool.rs`; a second thread moves them to `src/store.rs`.
- `src/relay.rs` imports relay-jobs records.
- `src/disk.rs` measures directories on a low-priority thread of its own.

## Contracts

- The recorder only observes. It never signals, wraps, or changes a job.
- Store the recognized command name and file arguments only. Never store or log other arguments, environment values, or the configuration's database URL: they can hold secrets.
- Usage reports can arrive after the exit they belong to, on another socket. Finish a job only after the settling delay.
- Show elapsed time and busy cores to people, not CPU hours. The database keeps CPU seconds.
- Count per-task reports only. The per-process totals taskstats also sends repeat them.
- A job's use counts toward every job around it. Reports that add up projects use outermost jobs only.
- Writing a batch twice changes nothing, and a finished job never becomes running again. Data the database rejects is set aside so it cannot block the spool.
- `src/schema.sql` runs at every start on a live database. Keep it repeatable.
- Update the usage skill and README in the same change as any command, flag, default, configuration field or output. A test compares the skill with the command tree.

## Deployment

`deploy/` holds the systemd unit and the Postgres Compose file. The homelab repository documents the machines they run on.
