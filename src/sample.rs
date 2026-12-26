//! Process events worked out by looking at every process again and again, for systems
//! that do not announce them.
//!
//! The system adds what an ended process used, and everything below it, to its parent's
//! total for ended children. That total covers processes too short to be seen, so only
//! the part of it that was not already counted is new.

use crate::events::{Event, Usage};
use std::collections::{HashMap, HashSet};

/// One process at one moment.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Look {
    pub process: u32,
    pub parent: u32,
    /// The process group, which outlives the parent.
    pub group: u32,
    /// Microseconds since the Unix epoch.
    pub started: u64,
    /// The program; it changes when the process replaces itself with another one.
    pub program: String,
    pub cpu_micros: u64,
    /// CPU time of ended children and everything that was below them.
    pub ended_micros: u64,
    pub peak_rss_bytes: u64,
    pub read_bytes: u64,
    pub written_bytes: u64,
}

struct Known {
    look: Look,
    /// Time of ended children that was counted and is not in `ended_micros` yet.
    owed_micros: u64,
}

#[derive(Default)]
pub struct Sampler {
    known: HashMap<u32, Known>,
    /// Reported as ended, with their start, until a look no longer finds them.
    ended: HashMap<u32, u64>,
    /// When the last look was, on the clock of events.
    looked: u64,
}

impl Sampler {
    /// `looks` are the processes the tracker adopts, which already count what their
    /// ended children used.
    pub fn new(looks: Vec<Look>) -> Self {
        let known = looks.into_iter().map(|look| {
            let adopted = Look {
                cpu_micros: 0,
                read_bytes: 0,
                written_bytes: 0,
                peak_rss_bytes: 0,
                ..look
            };
            (
                adopted.process,
                Known {
                    look: adopted,
                    owed_micros: 0,
                },
            )
        });
        Self {
            known: known.collect(),
            ended: HashMap::new(),
            looked: 0,
        }
    }

    /// What happened since the last look. `epoch_micros` and `nanos` are this moment on
    /// the wall clock and on the clock of events.
    pub fn look(&mut self, mut looks: Vec<Look>, epoch_micros: u64, nanos: u64) -> Vec<Event> {
        let mut events = Vec::new();
        self.ended.retain(|process, started| {
            looks
                .iter()
                .any(|look| look.process == *process && look.started == *started)
        });
        looks.retain(|look| self.ended.get(&look.process) != Some(&look.started));
        let present: HashSet<(u32, u64)> = looks
            .iter()
            .map(|look| (look.process, look.started))
            .collect();
        let gone: Vec<u32> = self
            .known
            .iter()
            .filter(|(process, known)| !present.contains(&(**process, known.look.started)))
            .map(|(process, _)| *process)
            .collect();
        for process in gone {
            self.settle(process);
            events.push(Event::Vanish {
                process,
                at_nanos: nanos,
            });
        }
        // Parents come before the processes they start.
        looks.sort_by_key(|look| (look.started, look.process));
        for look in looks {
            self.compare(look, epoch_micros, nanos, &mut events);
        }
        self.looked = nanos;
        events
    }

    fn compare(&mut self, look: Look, epoch_micros: u64, nanos: u64, events: &mut Vec<Event>) {
        let process = look.process;
        let (before, owed) = match self.known.remove(&process) {
            Some(known) => {
                if known.look.program != look.program {
                    events.push(Event::Exec {
                        process,
                        at_nanos: nanos,
                    });
                }
                (known.look, known.owed_micros)
            }
            None => {
                // A process whose parent ended first belongs to launchd, but keeps its group.
                let parent = if self.known.contains_key(&look.parent) {
                    look.parent
                } else {
                    look.group
                };
                let age = epoch_micros.saturating_sub(look.started);
                events.push(Event::Fork {
                    parent,
                    child: process,
                });
                events.push(Event::Exec {
                    process,
                    // The wall clock runs on while the machine sleeps between two looks.
                    at_nanos: nanos.saturating_sub(age * 1_000).max(self.looked),
                });
                (Look::default(), 0)
            }
        };
        let ended = look.ended_micros.saturating_sub(before.ended_micros);
        let counted = ended.min(owed);
        let usage = Usage {
            process,
            cpu_micros: look.cpu_micros.saturating_sub(before.cpu_micros) + ended - counted,
            peak_rss_bytes: look.peak_rss_bytes,
            read_bytes: look.read_bytes.saturating_sub(before.read_bytes),
            written_bytes: look.written_bytes.saturating_sub(before.written_bytes),
        };
        let grown = look.peak_rss_bytes > before.peak_rss_bytes;
        if grown || usage.cpu_micros + usage.read_bytes + usage.written_bytes > 0 {
            events.push(Event::Usage(usage));
        }
        self.known.insert(
            process,
            Known {
                look,
                owed_micros: owed - counted,
            },
        );
    }

    /// Notes that a process ended. False when it was not known, or already ended.
    pub fn end(&mut self, process: u32) -> bool {
        let Some(started) = self.settle(process) else {
            return false;
        };
        self.ended.insert(process, started);
        true
    }

    fn settle(&mut self, process: u32) -> Option<u64> {
        let Known { look, .. } = self.known.remove(&process)?;
        if let Some(parent) = self.known.get_mut(&look.parent) {
            parent.owed_micros += look.cpu_micros + look.ended_micros;
        }
        Some(look.started)
    }

    pub fn knows(&self, process: u32) -> bool {
        self.known.contains_key(&process)
    }
}

/// Splits what the system keeps of a process's start, `KERN_PROCARGS2`, into its
/// arguments and its environment: a count, the program's path, padding, then both lists.
pub fn arguments_and_environment(bytes: &[u8]) -> Option<(Vec<String>, String)> {
    let (count, rest) = bytes.split_at_checked(4)?;
    let count = usize::try_from(i32::from_ne_bytes(count.try_into().ok()?)).ok()?;
    let path = rest.iter().position(|byte| *byte == 0)?;
    let start = path + rest[path..].iter().position(|byte| *byte != 0)?;
    let mut parts = rest[start..].split(|byte| *byte == 0);
    let arguments = parts
        .by_ref()
        .take(count)
        .filter(|argument| !argument.is_empty())
        .map(|argument| String::from_utf8_lossy(argument).into_owned())
        .collect();
    let environment: Vec<_> = parts.map(String::from_utf8_lossy).collect();
    Some((arguments, environment.join("\0")))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: u64 = 1_000_000;

    fn look(process: u32, parent: u32, started: u64, cpu: u64, ended: u64) -> Look {
        Look {
            process,
            parent,
            group: process,
            started,
            program: "bun".into(),
            cpu_micros: cpu,
            ended_micros: ended,
            ..Look::default()
        }
    }

    fn cpu(events: &[Event]) -> u64 {
        events
            .iter()
            .map(|event| match event {
                Event::Usage(usage) => usage.cpu_micros,
                _ => 0,
            })
            .sum()
    }

    #[test]
    fn leaves_out_the_time_the_machine_slept_after_a_process_started() {
        let mut sampler = Sampler::new(vec![look(1, 0, 0, 0, 0)]);
        sampler.look(vec![look(1, 0, 0, 0, 0)], 10 * SECOND, 50_000_000_000);
        // It started within a second of the last look, and then the lid was closed for an hour.
        let events = sampler.look(
            vec![look(1, 0, 0, 0, 0), look(7, 1, 10 * SECOND, 0, 0)],
            3610 * SECOND,
            51_000_000_000,
        );
        assert!(events.contains(&Event::Exec {
            process: 7,
            at_nanos: 50_000_000_000
        }));
    }

    #[test]
    fn announces_what_appeared_with_the_time_it_started() {
        let mut sampler = Sampler::new(vec![look(1, 0, 0, 5, 5)]);
        let events = sampler.look(
            vec![
                look(9, 7, 12 * SECOND, 0, 0),
                look(7, 1, 10 * SECOND, 0, 0),
                look(1, 0, 0, 5, 5),
            ],
            13 * SECOND,
            100_000_000_000,
        );
        assert_eq!(
            events[1..],
            [
                Event::Fork {
                    parent: 1,
                    child: 7
                },
                Event::Exec {
                    process: 7,
                    at_nanos: 97_000_000_000
                },
                Event::Fork {
                    parent: 7,
                    child: 9
                },
                Event::Exec {
                    process: 9,
                    at_nanos: 99_000_000_000
                },
            ]
        );
        // An adopted process reports all of its own time, and its children's not again.
        assert_eq!(cpu(&events), 5);
    }

    #[test]
    fn counts_children_once_whether_or_not_they_were_seen() {
        let mut sampler = Sampler::new(Vec::new());
        let mut total = cpu(&sampler.look(vec![look(1, 0, 0, 10, 0), look(2, 1, 1, 100, 0)], 1, 1));
        assert_eq!(total, 110);
        // The child ends and its parent has not collected it yet.
        assert!(sampler.end(2) && !sampler.end(2) && !sampler.knows(2));
        total += cpu(&sampler.look(vec![look(1, 0, 0, 10, 0)], 2, 2));
        assert_eq!(total, 110);
        // It used 20 more before it ended, and another child was never seen and used 7.
        total += cpu(&sampler.look(vec![look(1, 0, 0, 10, 127)], 3, 3));
        assert_eq!(total, 137);
        total += cpu(&sampler.look(vec![look(1, 0, 0, 11, 130)], 4, 4));
        assert_eq!(total, 141);
    }

    #[test]
    fn notices_endings_and_reused_numbers() {
        let mut sampler = Sampler::new(Vec::new());
        sampler.look(vec![look(1, 0, 0, 0, 0), look(2, 1, 1, 0, 0)], 1, 1);
        // Reported as ended while the list still shows it.
        assert!(sampler.end(2));
        assert_eq!(
            sampler.look(vec![look(1, 0, 0, 0, 0), look(2, 1, 1, 0, 0)], 2, 2),
            []
        );
        let events = sampler.look(vec![look(1, 0, 3, 0, 0), look(2, 1, 3, 0, 0)], 3, 3);
        assert_eq!(
            events[0],
            Event::Vanish {
                process: 1,
                at_nanos: 3
            }
        );
        assert_eq!(events.len(), 5);
        assert!(!sampler.end(5));
    }

    #[test]
    fn follows_replaced_programs_and_orphans() {
        let mut sampler = Sampler::new(vec![look(1, 0, 0, 0, 0)]);
        let replaced = Look {
            program: "node".into(),
            peak_rss_bytes: 9,
            ..look(1, 0, 0, 0, 0)
        };
        let orphan = Look {
            group: 1,
            ..look(3, 0, 1, 0, 0)
        };
        let events = sampler.look(vec![replaced, orphan], 1, 1);
        assert_eq!(
            events[..3],
            [
                Event::Exec {
                    process: 1,
                    at_nanos: 1
                },
                Event::Usage(Usage {
                    process: 1,
                    peak_rss_bytes: 9,
                    ..Usage::default()
                }),
                Event::Fork {
                    parent: 1,
                    child: 3
                },
            ]
        );
    }

    #[test]
    fn reads_arguments_and_environment() {
        let mut bytes = 3i32.to_ne_bytes().to_vec();
        bytes.extend(b"/bin/bun\0\0\0bun\0test\0\0A=1\0B=2\0\0");
        let (arguments, environment) = arguments_and_environment(&bytes).unwrap();
        assert_eq!(arguments, ["bun", "test"]);
        assert!(environment.starts_with("A=1\0B=2"));
        assert_eq!(arguments_and_environment(b"abc"), None);
        assert_eq!(arguments_and_environment(&bytes[..12]), None);
    }
}
