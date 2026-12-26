//! The service that records jobs on this machine.

#[cfg(target_os = "macos")]
use crate::macos::{Kernel, Machine, give_way};
use crate::{
    config::Config,
    disk::{Areas, measure},
    events::Received,
    relay::Importer,
    spool::{Batch, FileSystem, Spool},
    store::Store,
    tracker::{Now, Tracker},
};
#[cfg(target_os = "linux")]
use crate::{
    kernel::{Kernel, give_way},
    procfs::ProcFs as Machine,
};
use std::{
    fs, io,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, Sender, channel},
    },
    thread,
    time::{Duration, Instant},
};

const FLUSH: Duration = Duration::from_secs(10);
const SAMPLE: Duration = Duration::from_secs(60);
/// A pass reads every file's size, which takes minutes on a large disk.
const MEASURE: Duration = Duration::from_secs(6 * 60 * 60);
/// How often relay-jobs records are looked through.
const IMPORT: Duration = Duration::from_secs(60);
const PRUNE: Duration = Duration::from_secs(24 * 60 * 60);
/// Imported records per batch; the first import can bring tens of thousands.
const IMPORTED: usize = 1_000;

/// Records until `stop` is set, then writes what finished.
pub fn serve(config: &Config, stop: &AtomicBool) -> io::Result<()> {
    let processes = Machine::system();
    let host = config.host.clone().unwrap_or_else(|| {
        rustix::system::uname()
            .nodename()
            .to_string_lossy()
            .into_owned()
    });
    let tracker = Tracker::new(host.clone(), processes.boot()?, processes);
    let mut kernel = Kernel::open()?;
    let spool = Spool::open(&config.spool)?;
    let (added, waiting) = channel();
    let shipper = {
        let config = config.clone();
        thread::Builder::new()
            .name("shipper".into())
            .spawn(move || ship(&config, &waiting))?
    };
    let (gathered, extra) = channel();
    eprintln!("recording jobs on {host}");
    let importers: Vec<_> = [
        config.relay_jobs.as_deref().map(Importer::coordinator),
        config
            .relay_worker
            .as_deref()
            .map(|state| Importer::worker(state, &host)),
    ]
    .into_iter()
    .flatten()
    .collect();
    let mut recorder = Recorder {
        host,
        tracker,
        alive: Machine::system(),
        filesystems: config.filesystems.clone(),
        spool,
        batch: Batch::default(),
        flushed: Instant::now(),
        sampled: None,
        extra,
        added,
    };
    // The kernel already reports events, so nothing starts unseen in between.
    recorder
        .tracker
        .adopt(recorder.alive.running()?, Now::read());
    let mut result = Ok(());
    thread::scope(|scope| {
        let host = recorder.host.clone();
        let measured = gathered.clone();
        scope.spawn(move || watch_disks(config, &host, stop, &measured));
        scope.spawn(move || watch_relay(importers, stop, &gathered));
        while !stop.load(Ordering::Relaxed) && !shipper.is_finished() {
            result = kernel
                .receive(Duration::from_secs(1))
                .and_then(|received| recorder.step(received, Now::read()));
            if result.is_err() {
                break;
            }
        }
        stop.store(true, Ordering::Relaxed);
    });
    let flushed = recorder.flush();
    drop(recorder);
    let shipped = shipper
        .join()
        .map_err(|_| io::Error::other("the shipper stopped unexpectedly"));
    result.and(flushed).and(shipped)
}

struct Recorder {
    host: String,
    tracker: Tracker<Machine>,
    alive: Machine,
    filesystems: Vec<PathBuf>,
    spool: Spool,
    batch: Batch,
    flushed: Instant,
    sampled: Option<Instant>,
    /// What the slower threads gathered.
    extra: Receiver<Batch>,
    added: Sender<()>,
}

impl Recorder {
    fn step(&mut self, received: Received, now: Now) -> io::Result<()> {
        for event in received.events {
            self.tracker.apply(event, now);
        }
        if received.lost {
            eprintln!("the kernel dropped process events; running jobs are marked incomplete");
            self.tracker.reconcile(&self.alive.alive()?, now, true);
        }
        self.batch.add_jobs(self.tracker.finished(now));
        if self
            .sampled
            .is_none_or(|sampled| sampled.elapsed() >= SAMPLE)
        {
            self.sampled = Some(Instant::now());
            self.sample(now)?;
        }
        if self.flushed.elapsed() >= FLUSH {
            self.flush()?;
        }
        Ok(())
    }

    fn sample(&mut self, now: Now) -> io::Result<()> {
        self.tracker.reconcile(&self.alive.alive()?, now, false);
        self.batch.add_jobs(self.tracker.running(now, SAMPLE));
        for mount in &self.filesystems {
            // An unmounted drive is not a reason to stop recording jobs.
            if let Ok(space) = rustix::fs::statvfs(mount) {
                self.batch.filesystems.push(FileSystem {
                    host: self.host.clone(),
                    mount: mount.to_string_lossy().into_owned(),
                    at: now.wall_seconds,
                    size_bytes: space.f_blocks * space.f_frsize,
                    available_bytes: space.f_bavail * space.f_frsize,
                });
            }
        }
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flushed = Instant::now();
        for batch in self.extra.try_iter() {
            self.spool.add(&batch)?;
        }
        if !self.batch.is_empty() {
            self.spool.add(&std::mem::take(&mut self.batch))?;
        }
        let _ = self.added.send(()); // the shipper only stops when recording does
        Ok(())
    }
}

/// Imports relay-jobs records until `stop` is set. The first import reads thousands of files,
/// and jobs would go unseen on macOS if recording waited for it.
fn watch_relay(mut importers: Vec<Importer>, stop: &AtomicBool, imported: &Sender<Batch>) {
    let mut failed = false;
    let mut last: Option<Instant> = None;
    while !importers.is_empty() && !stop.load(Ordering::Relaxed) {
        if last.is_some_and(|last| last.elapsed() < IMPORT) {
            thread::sleep(Duration::from_secs(1));
            continue;
        }
        last = Some(Instant::now());
        let mut failure = None;
        for importer in &mut importers {
            match importer.changed() {
                Ok(jobs) => {
                    for some in jobs.chunks(IMPORTED) {
                        // The recorder is gone when this fails.
                        let _ = imported.send(Batch {
                            relay_jobs: some.to_vec(),
                            ..Batch::default()
                        });
                    }
                }
                Err(error) => failure = Some(error),
            }
        }
        if let Some(error) = &failure
            && !failed
        {
            eprintln!("relay-jobs records are unavailable: {error}");
        }
        failed = failure.is_some();
    }
}

/// Measures the named areas now and then until `stop` is set.
fn watch_disks(config: &Config, host: &str, stop: &AtomicBool, measured: &Sender<Batch>) {
    let areas = Areas::new(&config.areas, cfg!(target_os = "macos"));
    if areas.is_empty() {
        return;
    }
    give_way();
    let stopped = || stop.load(Ordering::Relaxed);
    // Survives restarts, so updating the recorder does not start another pass.
    let stamp = config.spool.join("measured");
    while !stopped() {
        let age = fs::metadata(&stamp)
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|at| at.elapsed().ok());
        if age.is_some_and(|age| age < MEASURE) {
            thread::sleep(Duration::from_secs(1));
            continue;
        }
        let at = Now::read().wall_seconds;
        // Growth compares whole passes, so one that is cut short leaves nothing behind.
        let mut found = Vec::new();
        for mount in &config.filesystems {
            match measure(mount, &areas, host, at, &stopped) {
                Ok(Some(directories)) => found.extend(directories),
                Ok(None) => return,
                Err(error) => eprintln!("cannot measure {}: {error}", mount.display()),
            }
        }
        // The recorder is gone when this fails.
        let _ = measured.send(Batch {
            directories: found,
            ..Batch::default()
        });
        if let Err(error) = fs::write(&stamp, "") {
            eprintln!("disk use is measured once: {error}");
            return;
        }
    }
}

/// Moves batches from the spool to the database until the recorder is gone.
fn ship(config: &Config, waiting: &Receiver<()>) {
    let mut store: Option<(Store, Instant)> = None;
    let mut failed = false;
    loop {
        let last = waiting.recv().is_err();
        match drain(config, &mut store) {
            Ok(()) if failed => {
                failed = false;
                eprintln!("the database is available again");
            }
            Ok(()) => {}
            Err(error) => {
                store = None;
                if !failed {
                    failed = true;
                    eprintln!("records wait on disk: {error}");
                }
            }
        }
        if last {
            return;
        }
    }
}

fn drain(
    config: &Config,
    store: &mut Option<(Store, Instant)>,
) -> Result<(), Box<dyn std::error::Error>> {
    if store
        .as_ref()
        .is_none_or(|(_, prepared)| prepared.elapsed() >= PRUNE)
    {
        let mut fresh = Store::connect(&config.database)?;
        fresh.prepare(config.retention_days)?;
        *store = Some((fresh, Instant::now()));
    }
    let Some((store, _)) = store else {
        return Ok(());
    };
    for (_, path) in Spool::open(&config.spool)?.waiting()? {
        if let Some(batch) = Spool::read(&path)? {
            match store.write(&batch) {
                Err(error) if error.is_permanent() => {
                    eprintln!("set aside a batch the database rejects: {error}");
                    Spool::set_aside(&path)?;
                }
                result => {
                    result?;
                    std::fs::remove_file(path)?;
                }
            }
        }
    }
    Ok(())
}
