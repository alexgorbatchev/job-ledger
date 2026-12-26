# job-ledger

Rust CLI and Linux and macOS service that records what development jobs cost. The usage skill is `skills/job-ledger/SKILL.md`.

Load the `programming` skill before changing code, tests, recipes or CI, and `docs-writer` before changing README.md or this file.

This repository is public. Never commit private domains, network addresses, machine names or the names of private projects, in tests and examples either.

## Commands

- `just setup`: prepare the toolchain. `just run <args>` and `just run-ai <args>`: run from source.
- `just test [cargo test arguments]`: tests against a throwaway Postgres container. `just test --lib` needs no database, but the recipe starts one anyway; use `cargo test --lib` while editing.
- `just check`: formatting, strict Clippy, every test, 90% line and function coverage.
- `just build`: write `bin/job-ledger`.
- `just demo`: serve the Grafana dashboard with the invented records of `scripts/demo.sql`. `just screenshots` rewrites the README's pictures in `docs/` from it; it needs `agent-browser` and `agent-snip`. Run it after changing the dashboard, and look at the pictures before committing them.
- `just package`: write the release archive for the machine it runs on to `dist/`. The Linux one needs the `x86_64-unknown-linux-musl` Rust target.

`tests/recorder.rs` records a real job. On Linux it needs passwordless sudo and skips without it. It sees the whole machine, so never run two copies at once. After changing `src/macos.rs` or `src/sample.rs`, run the tests on a Mac too; Clippy with `--target aarch64-apple-darwin` works on Linux.

## Architecture

- `src/kernel.rs` owns the netlink sockets; `src/events.rs` decodes their datagrams and is pure.
- `src/macos.rs` lists processes and receives their exits on macOS; `src/sample.rs` turns those looks into the same events and is pure.
- `src/tracker.rs` turns events into jobs. It reads processes only through the `Processes` trait, which `src/procfs.rs` and `src/macos.rs` implement.
- `src/command.rs` decides which command lines are jobs. `src/project.rs` names the project of a directory.
- `src/recorder.rs` runs the loop on one thread and writes batches to `src/spool.rs`; other threads move them to `src/store.rs`, import relay-jobs records and measure disks. Never block the loop: macOS does not queue what it misses.
- `src/relay.rs` imports the records of relay-jobs coordinators and workers. A coordinator's record always wins, because a worker's has no timings.
- `src/disk.rs` measures directories on a low-priority thread of its own.

## Contracts

- The recorder only observes. It never signals, wraps, or changes a job.
- Store the recognized command name and file arguments only. Never store or log other arguments, environment values, or the configuration's database URL: they can hold secrets.
- Usage reports can arrive after the exit they belong to, on another socket. Finish a job only after the settling delay.
- Show elapsed time and busy cores to people, not CPU hours. The database keeps CPU seconds.
- On macOS, stay without root and read only the user's own processes. Never enter a home directory's folders that `areas` does not name: macOS would ask the user for permission.
- Count per-task reports only. The per-process totals taskstats also sends repeat them.
- A job's use counts toward every job around it. Reports that add up projects use outermost jobs only.
- Writing a batch twice changes nothing, and a finished job never becomes running again. Data the database rejects is set aside so it cannot block the spool.
- `src/schema.sql` runs at every start on a live database. Keep it repeatable.
- Update the usage skill and README in the same change as any command, flag, default, configuration field or output. A test compares the skill with the command tree.

## Deployment

`deploy/` holds the systemd unit, the Postgres Compose file and their installers, and ships in the release archives. The private dotfiles repository installs the latest release on each machine with its settings; the homelab repository documents the machines.

`deploy/grafana/dashboard.json` is the public dashboard. The homelab repository deploys a copy that differs only in machine names, disk names and colors; make other changes in both. Keep its queries working when `src/schema.sql` changes: `just screenshots` fails when a panel does.

To release: set the version in `Cargo.toml`, run `just check` on Linux and the tests on a Mac, push `main`, run `just package` on both, and create the GitHub release `v<version>` with the two archives and their `checksums.txt`.
