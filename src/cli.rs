//! The command line.

use crate::{
    config::Config,
    store::{Cost, Filter, Group, Run, Space, Store, Use},
};
use cli_command_kit::{
    HelpOptions, Mode, SkillSource, Spec, TechCatalog, TechInfo,
    clap::{Arg, ArgMatches, Command, builder::PossibleValuesParser, value_parser},
    setup, write_completion, write_skill,
};
use comfy_table::{CellAlignment, ContentArrangement, Table, presets::UTF8_FULL_CONDENSED};
use std::{error::Error, ffi::OsString, io::Write, path::PathBuf};

const NAME: &str = "job-ledger";
type Outcome = Result<(), Box<dyn Error>>;

pub fn definition() -> Command {
    let config = Arg::new("config")
        .long("config")
        .global(true)
        .value_parser(value_parser!(PathBuf))
        .help("Configuration file; default ~/.config/job-ledger/job-ledger.toml when it exists, else /etc/job-ledger.toml");
    let project = || {
        Arg::new("project")
            .long("project")
            .help("Only this project")
    };
    let period = |help: &'static str| {
        Arg::new("since")
            .long("since")
            .default_value("7d")
            .value_parser(since)
            .help(help)
    };
    let limit = |most: &'static str| {
        Arg::new("limit")
            .long("limit")
            .default_value(most)
            .value_parser(value_parser!(i64).range(1..=1_000))
            .help("Most rows to print")
    };
    let filters = |command: Command, most: &'static str| {
        command
            .arg(project())
            .arg(
                Arg::new("command")
                    .long("command")
                    .help("Only this command, such as \"just check\""),
            )
            .arg(period("How far back to look: a number and m, h, d or w"))
            .arg(limit(most))
    };
    Command::new(NAME)
        .version(env!("CARGO_PKG_VERSION"))
        .about("Show what tests, checks and builds cost in time, CPU, memory and disk")
        .subcommand_required(true)
        .arg(config)
        .subcommand(
            Command::new("job")
                .about("Look at recorded jobs")
                .subcommand_required(true)
                .subcommand(filters(
                    Command::new("cost")
                        .about("Add up jobs, those that kept the most cores busy for longest first")
                        .arg(
                            Arg::new("by")
                                .long("by")
                                .default_value("command")
                                .value_parser(PossibleValuesParser::new([
                                    "command", "project", "target",
                                ]))
                                .help("What to add up"),
                        ),
                    "20",
                ))
                .subcommand(filters(
                    Command::new("list").about("List jobs, newest first"),
                    "20",
                )),
        )
        .subcommand(
            Command::new("disk")
                .about("Look at what uses the disks")
                .subcommand_required(true)
                .subcommand(
                    Command::new("usage")
                        .about("Show the latest directory sizes, largest first")
                        .arg(
                            Arg::new("by")
                                .long("by")
                                .default_value("area")
                                .value_parser(PossibleValuesParser::new([
                                    "area", "project", "path",
                                ]))
                                .help("What to add up"),
                        )
                        .arg(project())
                        .arg(period(
                            "Period the growth is measured over: a number and m, h, d or w",
                        ))
                        .arg(limit("20")),
                ),
        )
        .subcommand(
            Command::new("recorder")
                .about("Record jobs on this machine")
                .subcommand_required(true)
                .subcommand(
                    Command::new("serve").about("Record until stopped; needs root on Linux"),
                ),
        )
}

pub fn help_options() -> Result<HelpOptions, Box<dyn Error>> {
    Ok(HelpOptions {
        skill: Some(SkillSource::new("alexgorbatchev/job-ledger", "main")?),
        catalog: TechCatalog::from([(
            NAME.to_owned(),
            TechInfo {
                env: vec![Spec {
                    name: "AGENT".into(),
                    description: "1, true or yes selects compact tab-separated output".into(),
                }],
                ..TechInfo::default()
            },
        )]),
        ..HelpOptions::default()
    })
}

fn since(text: &str) -> Result<f64, String> {
    let wrong = || format!("{text:?} is not a number followed by m, h, d or w");
    let unit = text.chars().last().ok_or_else(wrong)?;
    let seconds = match unit {
        'm' => 60.0,
        'h' => 3_600.0,
        'd' => 86_400.0,
        'w' => 604_800.0,
        _ => return Err(wrong()),
    };
    let count: u32 = text[..text.len() - 1].parse().map_err(|_| wrong())?;
    Ok(f64::from(count) * seconds)
}

/// Runs a command line and returns its exit status.
pub fn run(
    arguments: impl IntoIterator<Item = OsString>,
    mode: Mode,
    mut output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let failure = |error: &dyn std::fmt::Display, errors: &mut dyn Write| {
        let tag = if mode == Mode::Agent {
            "ERR:"
        } else {
            "[ERROR]"
        };
        let _ = writeln!(
            errors,
            "{tag} {}",
            cli_command_kit::display_message(&error.to_string())
        );
        1
    };
    let options = match help_options() {
        Ok(options) => options,
        Err(error) => return failure(&error, errors),
    };
    let mut root = match setup(definition(), mode, &options) {
        Ok(root) => root,
        Err(error) => return failure(&error, errors),
    };
    let matches = match root.try_get_matches_from_mut(arguments) {
        Ok(matches) => matches,
        Err(error) if !error.use_stderr() => {
            return i32::from(write!(output, "{error}").is_err());
        }
        Err(error) => {
            let _ = write!(errors, "{error}");
            return 2;
        }
    };
    let result = (|| -> Outcome {
        if write_completion(&root, &matches, &mut output)?
            || write_skill(&root, &matches, &options, &mut output)?
        {
            return Ok(());
        }
        dispatch(&matches, mode, output)
    })();
    match result {
        Ok(()) => 0,
        Err(error) => failure(&error, errors),
    }
}

fn dispatch(matches: &ArgMatches, mode: Mode, output: &mut dyn Write) -> Outcome {
    let path = matches
        .get_one::<PathBuf>("config")
        .cloned()
        .unwrap_or_else(|| Config::default_path(std::env::home_dir().as_deref()));
    match matches.subcommand() {
        Some(("recorder", _)) => serve(&Config::load(&path)?),
        Some(("disk", disk)) => {
            let Some((_, flags)) = disk.subcommand() else {
                return Ok(());
            };
            let by = flags.get_one::<String>("by").map_or("area", String::as_str);
            let group = match by {
                "project" => Space::Project,
                "path" => Space::Path,
                _ => Space::Area,
            };
            let mut store = Store::connect(&Config::load(&path)?.database)?;
            let found = store.space(
                group,
                flags.get_one::<String>("project").map(String::as_str),
                flags.get_one::<f64>("since").copied().unwrap_or_default(),
                flags.get_one::<i64>("limit").copied().unwrap_or_default(),
            )?;
            print(&use_rows(by, &found), mode, output)
        }
        Some(("job", job)) => {
            let Some((verb, flags)) = job.subcommand() else {
                return Ok(());
            };
            let filter = Filter {
                project: flags.get_one::<String>("project").cloned(),
                name: flags.get_one::<String>("command").cloned(),
                since_seconds: flags.get_one::<f64>("since").copied().unwrap_or_default(),
                limit: flags.get_one::<i64>("limit").copied().unwrap_or_default(),
            };
            let mut store = Store::connect(&Config::load(&path)?.database)?;
            let rows = if verb == "list" {
                run_rows(&store.runs(&filter)?)
            } else {
                let by = flags
                    .get_one::<String>("by")
                    .map_or("command", String::as_str);
                let group = match by {
                    "project" => Group::Project,
                    "target" => Group::Target,
                    _ => Group::Command,
                };
                cost_rows(by, &store.costs(group, &filter)?)
            };
            print(&rows, mode, output)
        }
        _ => Ok(()),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn serve(config: &Config) -> Outcome {
    use signal_hook::consts::{SIGINT, SIGTERM};
    use std::sync::{Arc, atomic::AtomicBool};
    let stop = Arc::new(AtomicBool::new(false));
    for signal in [SIGINT, SIGTERM] {
        signal_hook::flag::register(signal, Arc::clone(&stop))?;
    }
    Ok(crate::recorder::serve(config, &stop)?)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn serve(_: &Config) -> Outcome {
    Err("recording needs Linux; jobs on this machine are recorded when relay-jobs runs them".into())
}

/// A header and its rows. The first `text` columns are words, the rest numbers.
struct Rows {
    header: Vec<String>,
    text: usize,
    rows: Vec<Vec<String>>,
}

fn use_rows(by: &str, found: &[Use]) -> Rows {
    Rows {
        header: ["host", by, "size", "rebuildable", "grown"]
            .map(str::to_owned)
            .to_vec(),
        text: 2,
        rows: found
            .iter()
            .map(|space| {
                let grown = space.grown_bytes.map(|grown| {
                    let sign = if grown < 0 { "-" } else { "+" };
                    format!("{sign}{}", size(grown.abs()))
                });
                vec![
                    space.host.clone(),
                    space.key.clone(),
                    size(space.bytes),
                    size(space.rebuildable_bytes),
                    grown.unwrap_or_else(|| "unknown".into()),
                ]
            })
            .collect(),
    }
}

fn cost_rows(by: &str, costs: &[Cost]) -> Rows {
    Rows {
        header: [
            by,
            "runs",
            "failed",
            "median",
            "p95",
            "total",
            "cores",
            "peak_memory",
            "written",
        ]
        .map(str::to_owned)
        .to_vec(),
        text: 1,
        rows: costs
            .iter()
            .map(|cost| {
                vec![
                    cost.key.clone(),
                    cost.runs.to_string(),
                    cost.failed.to_string(),
                    span(cost.median_seconds),
                    span(cost.p95_seconds),
                    span(cost.seconds),
                    cores(cost.cpu_seconds, cost.seconds),
                    size(cost.peak_rss_bytes),
                    size(cost.written_bytes),
                ]
            })
            .collect(),
    }
}

fn run_rows(runs: &[Run]) -> Rows {
    Rows {
        header: [
            "started",
            "host",
            "project",
            "command",
            "target",
            "result",
            "time",
            "cores",
            "peak_memory",
        ]
        .map(str::to_owned)
        .to_vec(),
        text: 6,
        rows: runs
            .iter()
            .map(|run| {
                vec![
                    run.started_at.clone(),
                    run.host.clone(),
                    run.project.clone(),
                    run.name.clone(),
                    run.target.clone().unwrap_or_default(),
                    match run.exit_code {
                        _ if run.running => "running".into(),
                        Some(0) => "ok".into(),
                        Some(-1) | None => "unknown".into(),
                        Some(code) => format!("exit {code}"),
                    },
                    span(run.seconds),
                    cores(run.cpu_seconds, run.seconds),
                    size(run.peak_rss_bytes),
                ]
            })
            .collect(),
    }
}

fn print(rows: &Rows, mode: Mode, output: &mut dyn Write) -> Outcome {
    if mode == Mode::Agent {
        writeln!(output, "{}", rows.header.join("\t"))?;
        for row in &rows.rows {
            writeln!(output, "{}", row.join("\t"))?;
        }
        return Ok(());
    }
    if rows.rows.is_empty() {
        return Ok(writeln!(output, "Nothing recorded.")?);
    }
    let mut table = Table::new();
    table
        .load_style(UTF8_FULL_CONDENSED)
        .set_content_arrangement(ContentArrangement::Dynamic)
        .set_header(rows.header.iter().map(|name| name.replace('_', " ")))
        .add_rows(&rows.rows);
    for column in table.column_iter_mut().skip(rows.text) {
        column.set_cell_alignment(CellAlignment::Right);
    }
    Ok(writeln!(output, "{table}")?)
}

/// How many cores were busy on average.
fn cores(cpu_seconds: f64, seconds: f64) -> String {
    format!("{:.1}", cpu_seconds / seconds.max(0.001))
}

fn span(seconds: f64) -> String {
    match seconds {
        ..10.0 => format!("{seconds:.1}s"),
        ..120.0 => format!("{seconds:.0}s"),
        ..7_200.0 => format!("{:.0}m", seconds / 60.0),
        _ => format!("{:.1}h", seconds / 3_600.0),
    }
}

fn size(bytes: i64) -> String {
    let bytes = bytes as f64;
    match bytes {
        ..1e6 => format!("{:.0}KB", bytes / 1e3),
        ..1e9 => format!("{:.0}MB", bytes / 1e6),
        _ => format!("{:.1}GB", bytes / 1e9),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_and_rejects_spans() {
        assert_eq!(since("90m"), Ok(5_400.0));
        assert_eq!(since("2w"), Ok(1_209_600.0));
        for wrong in ["", "7", "d", "-1d", "7é"] {
            assert!(since(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn prints_numbers_people_can_compare() {
        assert_eq!(
            [1.25, 61.0, 600.0, 9_000.0].map(span),
            ["1.2s", "61s", "10m", "2.5h"]
        );
        assert_eq!(
            [5_000, 5_000_000, 5_000_000_000].map(size),
            ["5KB", "5MB", "5.0GB"]
        );
    }
}
