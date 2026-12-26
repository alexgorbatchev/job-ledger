//! What macOS says about running processes. It reports the caller's own processes without
//! special rights, so the recorder runs as the person whose jobs it records.

use crate::{
    events::{Event, Received},
    project::{Location, locate},
    sample::{Look, Sampler, arguments_and_environment},
    tracker::{Now, Processes, Running, Session},
};
use rustix::{
    event::kqueue::{Event as Notice, EventFilter, EventFlags, ProcessEvents, kevent, kqueue},
    process::{Pid, getuid},
};
use std::{
    collections::HashSet,
    ffi::{CStr, c_int, c_void},
    io,
    mem::{MaybeUninit, size_of},
    os::{fd::OwnedFd, unix::ffi::OsStrExt},
    path::{Path, PathBuf},
    ptr,
    time::{Duration, Instant},
};

/// Shorter jobs can go unseen; what they used still counts toward the job around them.
const LOOK: Duration = Duration::from_secs(1);
/// The largest argument list and environment the system accepts.
const LARGEST_START: usize = 1 << 20;

pub struct Kernel {
    machine: Machine,
    exits: OwnedFd,
    sampler: Sampler,
    next: Instant,
}

impl Kernel {
    pub fn open() -> io::Result<Self> {
        let machine = Machine::system();
        let looks = machine.looks()?;
        let exits = kqueue()?;
        for look in &looks {
            watch(&exits, look.process);
        }
        Ok(Self {
            machine,
            exits,
            sampler: Sampler::new(looks),
            next: Instant::now(),
        })
    }

    pub fn receive(&mut self, wait: Duration) -> io::Result<Received> {
        let wait = wait.min(self.next.saturating_duration_since(Instant::now()));
        let mut notices = Vec::with_capacity(256);
        // SAFETY: no descriptor is registered, so none can be closed too early.
        match unsafe {
            kevent(
                &self.exits,
                &[],
                rustix::buffer::spare_capacity(&mut notices),
                Some(wait),
            )
        } {
            Ok(_) | Err(rustix::io::Errno::INTR) => {}
            Err(error) => return Err(error.into()),
        }
        let mut received = Received::default();
        let now = Now::read();
        for notice in notices {
            let EventFilter::Proc { pid, .. } = notice.filter() else {
                continue;
            };
            let process = pid.as_raw_nonzero().get() as u32;
            if self.sampler.end(process) {
                received.events.push(Event::Exit {
                    process,
                    status: notice.data() as u32,
                    at_nanos: now.nanos,
                });
            }
        }
        if Instant::now() >= self.next {
            let looks = self.machine.looks()?;
            for look in &looks {
                if !self.sampler.knows(look.process) {
                    watch(&self.exits, look.process);
                }
            }
            let epoch_micros = (now.wall_seconds * 1e6) as u64;
            received
                .events
                .extend(self.sampler.look(looks, epoch_micros, now.nanos));
            self.next = Instant::now() + LOOK;
        }
        Ok(received)
    }
}

/// Asks for a notice with the exit status. A process that is already gone is noticed
/// missing at the next look.
fn watch(exits: &OwnedFd, process: u32) {
    let Some(pid) = Pid::from_raw(process as i32) else {
        return;
    };
    let flags = ProcessEvents::from_bits_retain(libc::NOTE_EXIT | libc::NOTE_EXITSTATUS);
    let notice = Notice::new(
        EventFilter::Proc { pid, flags },
        EventFlags::ADD | EventFlags::ONESHOT,
        ptr::null_mut(),
    );
    let mut none: [Notice; 0] = [];
    // SAFETY: the notice names a process, not a descriptor that could be closed.
    let _ = unsafe { kevent(exits, &[notice], &mut none, Some(Duration::ZERO)) };
}

pub struct Machine {
    user: u32,
    nanos_per_tick: f64,
}

impl Machine {
    pub fn system() -> Self {
        Self {
            user: getuid().as_raw(),
            nanos_per_tick: nanos_per_tick(),
        }
    }

    /// An identifier that changes at every boot, so process numbers never repeat in it.
    pub fn boot(&self) -> io::Result<String> {
        let mut text = [0u8; 64];
        let mut length = text.len();
        // SAFETY: the system writes at most `length` bytes into `text`.
        let result = unsafe {
            libc::sysctlbyname(
                c"kern.bootsessionuuid".as_ptr(),
                text.as_mut_ptr().cast(),
                &mut length,
                ptr::null_mut(),
                0,
            )
        };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(String::from_utf8_lossy(&text[..8]).to_lowercase())
    }

    pub fn alive(&self) -> io::Result<HashSet<u32>> {
        Ok(self.looks()?.iter().map(|look| look.process).collect())
    }

    /// Every process of this user there is now.
    pub fn running(&self) -> io::Result<Vec<Running>> {
        let now = (Now::read().wall_seconds * 1e6) as u64;
        Ok(self
            .looks()?
            .into_iter()
            .map(|look| Running {
                process: look.process,
                parent: look.parent,
                age: Duration::from_micros(now.saturating_sub(look.started)),
                ended_micros: look.ended_micros,
            })
            .collect())
    }

    fn looks(&self) -> io::Result<Vec<Look>> {
        // Room for processes that start between the two calls.
        // SAFETY: without a buffer the call only counts.
        let count = unsafe { libc::proc_listallpids(ptr::null_mut(), 0) };
        let mut processes = vec![0i32; usize::try_from(count).unwrap_or_default() + 256];
        let bytes = (processes.len() * size_of::<i32>()) as c_int;
        // SAFETY: the system writes at most `bytes` bytes into `processes`.
        let count = unsafe { libc::proc_listallpids(processes.as_mut_ptr().cast(), bytes) };
        if count <= 0 {
            return Err(io::Error::last_os_error());
        }
        processes.truncate(count as usize);
        Ok(processes
            .into_iter()
            .filter_map(|process| self.look(process))
            .collect())
    }

    fn look(&self, process: i32) -> Option<Look> {
        let basics: libc::proc_bsdinfo = information(process, libc::PROC_PIDTBSDINFO)?;
        if basics.pbi_uid != self.user {
            return None;
        }
        let used = usage(process)?;
        let micros = |ticks: u64| (ticks as f64 * self.nanos_per_tick / 1e3) as u64;
        Some(Look {
            process: basics.pbi_pid,
            parent: basics.pbi_ppid,
            group: basics.pbi_pgid,
            started: basics.pbi_start_tvsec * 1_000_000 + basics.pbi_start_tvusec,
            program: text(basics.pbi_comm.as_ptr().cast(), basics.pbi_comm.len())
                .to_string_lossy()
                .into_owned(),
            cpu_micros: micros(used.ri_user_time + used.ri_system_time),
            ended_micros: micros(used.ri_child_user_time + used.ri_child_system_time),
            peak_rss_bytes: used
                .ri_lifetime_max_phys_footprint
                .max(used.ri_resident_size),
            read_bytes: used.ri_diskio_bytesread,
            written_bytes: used.ri_diskio_byteswritten,
        })
    }

    fn start(&self, process: u32) -> Option<(Vec<String>, String)> {
        let mut name = [libc::CTL_KERN, libc::KERN_PROCARGS2, process as c_int];
        let mut bytes = vec![0u8; LARGEST_START];
        let mut length = bytes.len();
        // SAFETY: the system writes at most `length` bytes into `bytes`.
        let result = unsafe {
            libc::sysctl(
                name.as_mut_ptr(),
                name.len() as u32,
                bytes.as_mut_ptr().cast(),
                &mut length,
                ptr::null_mut(),
                0,
            )
        };
        if result != 0 {
            return None;
        }
        arguments_and_environment(bytes.get(..length)?)
    }
}

/// Time since boot without the time asleep, which macOS counts in its monotonic clock.
pub fn awake_nanos() -> u64 {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `time` is a valid place for the answer.
    unsafe { libc::clock_gettime(libc::CLOCK_UPTIME_RAW, &mut time) };
    time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64
}

/// The unit of the times in usage reports, which is not a nanosecond on Apple processors.
#[allow(deprecated)] // the crate it points to would be a dependency for this one call
fn nanos_per_tick() -> f64 {
    let mut ratio = libc::mach_timebase_info { numer: 1, denom: 1 };
    // SAFETY: `ratio` is a valid place for the answer.
    unsafe { libc::mach_timebase_info(&mut ratio) };
    f64::from(ratio.numer) / f64::from(ratio.denom.max(1))
}

impl Processes for Machine {
    fn arguments(&self, process: u32) -> Vec<String> {
        self.start(process)
            .map(|(arguments, _)| arguments)
            .unwrap_or_default()
    }

    fn context(&self, process: u32) -> (Location, Session) {
        let location = directory(process)
            .map(|directory| locate(&directory))
            .unwrap_or_default();
        let environment = self.start(process).map(|(_, environment)| environment);
        (
            location,
            Session::from_environment(&environment.unwrap_or_default()),
        )
    }

    fn cpu_micros(&self, process: u32) -> Option<u64> {
        self.look(process as i32).map(|look| look.cpu_micros)
    }

    fn started(&self, process: u32) -> Option<u64> {
        self.look(process as i32).map(|look| look.started)
    }
}

fn directory(process: u32) -> Option<PathBuf> {
    let paths: libc::proc_vnodepathinfo = information(process as i32, libc::PROC_PIDVNODEPATHINFO)?;
    let path = &paths.pvi_cdir.vip_path;
    let path = text(path.as_ptr().cast(), size_of_val(path));
    (!path.is_empty()).then(|| Path::new(&path).to_owned())
}

/// A null-terminated text in a fixed field of `length` bytes.
fn text(field: *const u8, length: usize) -> std::ffi::OsString {
    // SAFETY: callers pass a field of a structure they hold, with its own length.
    let bytes = unsafe { std::slice::from_raw_parts(field, length) };
    let bytes = CStr::from_bytes_until_nul(bytes).map_or(bytes, CStr::to_bytes);
    std::ffi::OsStr::from_bytes(bytes).to_owned()
}

/// One of the plain C structures `proc_pidinfo` fills in.
fn information<T>(process: i32, flavor: c_int) -> Option<T> {
    let mut answer = MaybeUninit::<T>::zeroed();
    let size = size_of::<T>() as c_int;
    // SAFETY: the system writes at most `size` bytes into `answer`.
    let written = unsafe {
        libc::proc_pidinfo(
            process,
            flavor,
            0,
            answer.as_mut_ptr().cast::<c_void>(),
            size,
        )
    };
    // SAFETY: the structure is complete, and any bytes are valid in its integer fields.
    (written == size).then(|| unsafe { answer.assume_init() })
}

fn usage(process: i32) -> Option<libc::rusage_info_v4> {
    let mut answer = MaybeUninit::<libc::rusage_info_v4>::zeroed();
    // SAFETY: the buffer has the type this version of the call fills in.
    let result =
        unsafe { libc::proc_pid_rusage(process, libc::RUSAGE_INFO_V4, answer.as_mut_ptr().cast()) };
    // SAFETY: the call succeeded, and any bytes are valid in its integer fields.
    (result == 0).then(|| unsafe { answer.assume_init() })
}

/// Lets everything else on the machine go before the calling thread.
pub fn give_way() {
    // SAFETY: the call takes numbers only and changes nothing but this thread.
    unsafe { libc::setpriority(libc::PRIO_DARWIN_THREAD, 0, libc::PRIO_DARWIN_BG) };
}
