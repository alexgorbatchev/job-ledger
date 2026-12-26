//! The netlink sockets process events and usage reports arrive on.

use crate::{
    events::{self, Event},
    tracker::Now,
};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    io::Errno,
    net::{
        AddressFamily, RecvFlags, SendFlags, SocketFlags, SocketType, bind, netlink, recv, send,
        socket_with, sockopt,
    },
    time::{ClockId, clock_gettime},
};
use std::{io, os::fd::OwnedFd, time::Duration};

/// Enough for several seconds of the busiest builds while this process is not scheduled.
const RECEIVE_BUFFER: usize = 32 << 20;
const PROCESS_EVENTS: u32 = 1;

pub struct Kernel {
    processes: OwnedFd,
    usage: OwnedFd,
    family: u16,
    buffer: Vec<u8>,
}

/// Events from one wait, in the order they apply.
#[derive(Default)]
pub struct Received {
    pub events: Vec<Event>,
    /// The kernel dropped events because they were not read in time.
    pub lost: bool,
}

pub fn now() -> Now {
    let seconds = |time: Timespec| time.tv_sec as f64 + time.tv_nsec as f64 / 1e9;
    let monotonic = clock_gettime(ClockId::Monotonic);
    Now {
        wall_seconds: seconds(clock_gettime(ClockId::Realtime)),
        nanos: monotonic.tv_sec as u64 * 1_000_000_000 + monotonic.tv_nsec as u64,
    }
}

impl Kernel {
    /// Needs `CAP_NET_ADMIN` in the initial user namespace.
    pub fn open() -> io::Result<Self> {
        let mut buffer = vec![0; 1 << 16];
        let usage = open(SocketType::RAW, netlink::GENERIC, 0)?;
        send(&usage, &events::find_taskstats(), SendFlags::empty())?;
        let (length, _) = recv(&usage, &mut buffer[..], RecvFlags::empty())?;
        let family = events::taskstats_family(&buffer[..length]).ok_or_else(|| {
            io::Error::other("this kernel has no task usage reports (CONFIG_TASKSTATS)")
        })?;
        let cpus = std::fs::read_to_string("/sys/devices/system/cpu/possible")?;
        send(
            &usage,
            &events::register_cpus(family, cpus.trim()),
            SendFlags::empty(),
        )?;
        let (length, _) = recv(&usage, &mut buffer[..], RecvFlags::empty())?;
        if let Some(code @ 1..) = events::acknowledgement(&buffer[..length]) {
            return Err(io::Error::from_raw_os_error(code));
        }
        let processes = open(SocketType::DGRAM, netlink::CONNECTOR, PROCESS_EVENTS)?;
        send(
            &processes,
            &events::listen_to_processes(),
            SendFlags::empty(),
        )?;
        Ok(Self {
            processes,
            usage,
            family,
            buffer,
        })
    }

    pub fn receive(&mut self, wait: Duration) -> io::Result<Received> {
        let timeout = Timespec {
            tv_sec: wait.as_secs() as _,
            tv_nsec: wait.subsec_nanos() as _,
        };
        let mut waiting = [
            PollFd::new(&self.processes, PollFlags::IN),
            PollFd::new(&self.usage, PollFlags::IN),
        ];
        match poll(&mut waiting, Some(&timeout)) {
            Ok(_) | Err(Errno::INTR) => {}
            Err(error) => return Err(error.into()),
        }
        let mut received = Received::default();
        // Forks and execs first, so usage finds the job it belongs to.
        while let Some(length) = drain(&self.processes, &mut self.buffer, &mut received.lost)? {
            received
                .events
                .extend(events::process_events(&self.buffer[..length]));
        }
        while let Some(length) = drain(&self.usage, &mut self.buffer, &mut received.lost)? {
            received
                .events
                .extend(events::usage_events(&self.buffer[..length], self.family));
        }
        Ok(received)
    }
}

fn open(kind: SocketType, protocol: rustix::net::Protocol, groups: u32) -> io::Result<OwnedFd> {
    let socket = socket_with(
        AddressFamily::NETLINK,
        kind,
        SocketFlags::CLOEXEC,
        Some(protocol),
    )?;
    sockopt::set_socket_recv_buffer_size_force(&socket, RECEIVE_BUFFER)?;
    bind(&socket, &netlink::SocketAddrNetlink::new(0, groups))?;
    Ok(socket)
}

fn drain(socket: &OwnedFd, buffer: &mut [u8], lost: &mut bool) -> io::Result<Option<usize>> {
    loop {
        match recv(socket, &mut *buffer, RecvFlags::DONTWAIT) {
            Ok((length, _)) => return Ok(Some(length)),
            Err(Errno::AGAIN) => return Ok(None),
            Err(Errno::NOBUFS) => *lost = true,
            Err(Errno::INTR) => {}
            Err(error) => return Err(error.into()),
        }
    }
}
