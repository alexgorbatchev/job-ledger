//! Decoding of the kernel's process events and per-task usage reports.
//!
//! Two netlink families are involved. The process connector announces forks, execs and
//! exits. Taskstats reports what each task used, once, when it exits.

/// What one exited task used.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Usage {
    pub process: u32,
    pub cpu_micros: u64,
    pub peak_rss_bytes: u64,
    pub read_bytes: u64,
    pub written_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    Fork {
        parent: u32,
        child: u32,
    },
    Exec {
        process: u32,
        at_nanos: u64,
    },
    Exit {
        process: u32,
        status: u32,
        at_nanos: u64,
    },
    /// Ended without anyone seeing how.
    Vanish {
        process: u32,
        at_nanos: u64,
    },
    Usage(Usage),
}

/// Events from one wait, in the order they apply.
#[derive(Default)]
pub struct Received {
    pub events: Vec<Event>,
    /// Events were dropped because they were not read in time.
    pub lost: bool,
}

const NETLINK_HEADER: usize = 16;
const GENERIC_HEADER: usize = 4;
const CONNECTOR_HEADER: usize = 20;

const FORK: u32 = 0x1;
const EXEC: u32 = 0x2;
const EXIT: u32 = 0x8000_0000;

const CONTROL_FAMILY: u16 = 16;
const GET_FAMILY: u8 = 3;
const FAMILY_ID: u16 = 1;
const FAMILY_NAME: u16 = 2;
const TASKSTATS_GET: u8 = 1;
const REGISTER_CPUS: u16 = 3;
const STATS: u16 = 3;
const PER_TASK: u16 = 4;

/// The first taskstats version that reports the process a thread belongs to.
const OLDEST_VERSION: u16 = 12;
const CPU_USER: usize = 152;
const CPU_SYSTEM: usize = 160;
const PEAK_RSS_KIB: usize = 200;
const READ_BYTES: usize = 248;
const WRITTEN_BYTES: usize = 256;
const PROCESS: usize = 368;

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_ne_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_ne_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn u64_at(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_ne_bytes(bytes.get(at..at + 8)?.try_into().ok()?))
}

/// Netlink messages in one datagram, as (type, payload).
fn messages(mut bytes: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    std::iter::from_fn(move || {
        let length = u32_at(bytes, 0)? as usize;
        let kind = u16_at(bytes, 4)?;
        let payload = bytes.get(NETLINK_HEADER..length)?;
        bytes = bytes.get(length.next_multiple_of(4)..).unwrap_or_default();
        Some((kind, payload))
    })
}

/// Netlink attributes, as (type, value).
fn attributes(mut bytes: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    std::iter::from_fn(move || {
        let length = usize::from(u16_at(bytes, 0)?);
        let kind = u16_at(bytes, 2)? & 0x3fff;
        let value = bytes.get(4..length)?;
        bytes = bytes.get(length.next_multiple_of(4)..).unwrap_or_default();
        Some((kind, value))
    })
}

fn message(kind: u16, flags: u16, payload: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(NETLINK_HEADER + payload.len());
    bytes.extend(((NETLINK_HEADER + payload.len()) as u32).to_ne_bytes());
    bytes.extend(kind.to_ne_bytes());
    bytes.extend(flags.to_ne_bytes());
    bytes.extend([0; 8]); // sequence and port, unused
    bytes.extend(payload);
    bytes
}

fn generic(family: u16, flags: u16, command: u8, attribute: u16, text: &str) -> Vec<u8> {
    let length = 4 + text.len() + 1;
    let mut payload = vec![command, 1, 0, 0];
    payload.extend((length as u16).to_ne_bytes());
    payload.extend(attribute.to_ne_bytes());
    payload.extend(text.as_bytes());
    payload.resize(GENERIC_HEADER + length.next_multiple_of(4), 0);
    message(family, flags, &payload)
}

const REQUEST: u16 = 1;
const ACKNOWLEDGE: u16 = 4;

pub fn find_taskstats() -> Vec<u8> {
    generic(
        CONTROL_FAMILY,
        REQUEST,
        GET_FAMILY,
        FAMILY_NAME,
        "TASKSTATS",
    )
}

pub fn taskstats_family(reply: &[u8]) -> Option<u16> {
    let (_, payload) = messages(reply).find(|(kind, _)| *kind == CONTROL_FAMILY)?;
    attributes(payload.get(GENERIC_HEADER..)?)
        .find(|(kind, _)| *kind == FAMILY_ID)
        .and_then(|(_, value)| u16_at(value, 0))
}

/// Asks for the usage of every task that exits on any of `cpus`, a list like `0-31`.
pub fn register_cpus(family: u16, cpus: &str) -> Vec<u8> {
    generic(
        family,
        REQUEST | ACKNOWLEDGE,
        TASKSTATS_GET,
        REGISTER_CPUS,
        cpus,
    )
}

/// The error number in an acknowledgement; zero means the request was accepted.
pub fn acknowledgement(reply: &[u8]) -> Option<i32> {
    let (_, payload) = messages(reply).find(|(kind, _)| *kind == 2)?;
    u32_at(payload, 0).map(|code| -(code as i32))
}

pub fn listen_to_processes() -> Vec<u8> {
    let mut payload = Vec::new();
    for word in [1u32, 1, 0, 0] {
        payload.extend(word.to_ne_bytes()); // connector index, value, sequence, acknowledgement
    }
    payload.extend(4u16.to_ne_bytes());
    payload.extend(0u16.to_ne_bytes());
    payload.extend(1u32.to_ne_bytes()); // PROC_CN_MCAST_LISTEN
    message(3, 0, &payload)
}

/// Process events in a datagram from the connector. Thread creation and exits of single
/// threads are left out.
pub fn process_events(datagram: &[u8]) -> Vec<Event> {
    messages(datagram)
        .filter_map(|(_, payload)| process_event(payload.get(CONNECTOR_HEADER..)?))
        .collect()
}

fn process_event(bytes: &[u8]) -> Option<Event> {
    let at_nanos = u64_at(bytes, 8)?;
    let field = |index: usize| u32_at(bytes, 16 + index * 4);
    match u32_at(bytes, 0)? {
        FORK if field(2)? == field(3)? => Some(Event::Fork {
            parent: field(1)?,
            child: field(3)?,
        }),
        EXEC => Some(Event::Exec {
            process: field(1)?,
            at_nanos,
        }),
        EXIT if field(0)? == field(1)? => Some(Event::Exit {
            process: field(1)?,
            status: field(2)?,
            at_nanos,
        }),
        _ => None,
    }
}

/// Usage reports in a datagram from the taskstats family.
pub fn usage_events(datagram: &[u8], family: u16) -> Vec<Event> {
    messages(datagram)
        .filter(|(kind, _)| *kind == family)
        .filter_map(|(_, payload)| payload.get(GENERIC_HEADER..))
        .flat_map(attributes)
        .filter(|(kind, _)| *kind == PER_TASK)
        .filter_map(|(_, task)| attributes(task).find(|(kind, _)| *kind == STATS))
        .filter_map(|(_, stats)| usage(stats))
        .map(Event::Usage)
        .collect()
}

fn usage(stats: &[u8]) -> Option<Usage> {
    if u16_at(stats, 0)? < OLDEST_VERSION {
        return None;
    }
    Some(Usage {
        process: u32_at(stats, PROCESS)?,
        cpu_micros: u64_at(stats, CPU_USER)? + u64_at(stats, CPU_SYSTEM)?,
        peak_rss_bytes: u64_at(stats, PEAK_RSS_KIB)? * 1024,
        read_bytes: u64_at(stats, READ_BYTES)?,
        written_bytes: u64_at(stats, WRITTEN_BYTES)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attribute(kind: u16, value: &[u8]) -> Vec<u8> {
        let mut bytes = ((4 + value.len()) as u16).to_ne_bytes().to_vec();
        bytes.extend(kind.to_ne_bytes());
        bytes.extend(value);
        bytes.resize(bytes.len().next_multiple_of(4), 0);
        bytes
    }

    fn connector(what: u32, fields: [u32; 4]) -> Vec<u8> {
        let mut payload = vec![0; CONNECTOR_HEADER];
        payload.extend(what.to_ne_bytes());
        payload.extend(0u32.to_ne_bytes());
        payload.extend(77u64.to_ne_bytes());
        fields.iter().for_each(|f| payload.extend(f.to_ne_bytes()));
        message(3, 0, &payload)
    }

    fn stats(version: u16) -> Vec<u8> {
        let mut bytes = vec![0; 432];
        bytes[..2].copy_from_slice(&version.to_ne_bytes());
        for (at, value) in [
            (CPU_USER, 5_000u64),
            (CPU_SYSTEM, 700),
            (PEAK_RSS_KIB, 2),
            (READ_BYTES, 11),
            (WRITTEN_BYTES, 13),
        ] {
            bytes[at..at + 8].copy_from_slice(&value.to_ne_bytes());
        }
        bytes[PROCESS..PROCESS + 4].copy_from_slice(&42u32.to_ne_bytes());
        bytes
    }

    fn report(family: u16, version: u16) -> Vec<u8> {
        let mut task = attribute(1, &43u32.to_ne_bytes());
        task.extend(attribute(STATS, &stats(version)));
        let mut payload = vec![2, 1, 0, 0];
        payload.extend(attribute(PER_TASK, &task));
        payload.extend(attribute(5, &task)); // the process total repeats its threads
        message(family, 0, &payload)
    }

    #[test]
    fn reads_forks_execs_and_exits_of_processes() {
        let mut datagram = connector(FORK, [1, 10, 20, 20]);
        datagram.extend(connector(EXEC, [20, 20, 0, 0]));
        datagram.extend(connector(EXIT, [20, 20, 256, 17]));
        assert_eq!(
            process_events(&datagram),
            [
                Event::Fork {
                    parent: 10,
                    child: 20
                },
                Event::Exec {
                    process: 20,
                    at_nanos: 77
                },
                Event::Exit {
                    process: 20,
                    status: 256,
                    at_nanos: 77
                },
            ]
        );
    }

    #[test]
    fn leaves_out_threads_and_other_events() {
        let mut datagram = connector(FORK, [1, 10, 21, 20]);
        datagram.extend(connector(EXIT, [21, 20, 0, 17]));
        datagram.extend(connector(4, [1, 1, 1, 1]));
        assert!(process_events(&datagram).is_empty());
    }

    #[test]
    fn counts_each_task_once_and_names_its_process() {
        assert_eq!(
            usage_events(&report(30, 14), 30),
            [Event::Usage(Usage {
                process: 42,
                cpu_micros: 5_700,
                peak_rss_bytes: 2_048,
                read_bytes: 11,
                written_bytes: 13,
            })]
        );
        assert!(usage_events(&report(31, 14), 30).is_empty());
        assert!(usage_events(&report(30, 11), 30).is_empty());
    }

    #[test]
    fn survives_truncated_datagrams() {
        let whole = report(30, 14);
        let events = connector(FORK, [1, 10, 20, 20]);
        for length in 0..whole.len() {
            assert!(usage_events(&whole[..length], 30).is_empty());
        }
        for length in 0..events.len() {
            assert!(process_events(&events[..length]).is_empty());
        }
    }

    #[test]
    fn builds_requests_and_reads_replies() {
        let request = find_taskstats();
        assert_eq!(request.len(), 36);
        assert_eq!(&request[24..33], b"TASKSTATS");
        assert_eq!(&register_cpus(30, "0-7")[24..27], b"0-7");
        assert_eq!(listen_to_processes().len(), 40);

        let mut payload = vec![1, 2, 0, 0];
        payload.extend(attribute(FAMILY_NAME, b"TASKSTATS\0"));
        payload.extend(attribute(FAMILY_ID, &30u16.to_ne_bytes()));
        assert_eq!(
            taskstats_family(&message(CONTROL_FAMILY, 0, &payload)),
            Some(30)
        );
        assert_eq!(taskstats_family(&message(2, 0, &[0; 20])), None);
        assert_eq!(
            acknowledgement(&message(2, 0, &(-1i32).to_ne_bytes())),
            Some(1)
        );
        assert_eq!(
            acknowledgement(&message(2, 0, &0i32.to_ne_bytes())),
            Some(0)
        );
    }
}
