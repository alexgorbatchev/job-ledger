//! Finished records on disk until the database has them.

use crate::{disk::Directory, relay::RelayJob, tracker::Job};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// Free space of one file system at one moment.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct FileSystem {
    pub host: String,
    pub mount: String,
    pub at: f64,
    pub size_bytes: u64,
    pub available_bytes: u64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Batch {
    pub jobs: Vec<Job>,
    pub relay_jobs: Vec<RelayJob>,
    pub filesystems: Vec<FileSystem>,
    /// Absent from batches an older version left behind.
    #[serde(default)]
    pub directories: Vec<Directory>,
}

impl Batch {
    /// Adds jobs, each replacing what the batch already says about it.
    pub fn add_jobs(&mut self, jobs: Vec<Job>) {
        self.jobs
            .retain(|known| !jobs.iter().any(|job| job.id == known.id));
        self.jobs.extend(jobs);
    }

    pub fn is_empty(&self) -> bool {
        self.jobs.is_empty()
            && self.relay_jobs.is_empty()
            && self.filesystems.is_empty()
            && self.directories.is_empty()
    }
}

/// Eleven days of constant activity without the database, or two months of an idle machine
/// that is awake, so that a laptop can travel. The oldest batches go first.
const MOST_BATCHES: usize = 100_000;
/// Listing that many files takes a while, so only every so many additions count them.
const COUNT_EVERY: u64 = 100;

pub struct Spool {
    directory: PathBuf,
    next: u64,
    most: usize,
}

impl Spool {
    pub fn open(directory: &Path) -> io::Result<Self> {
        fs::create_dir_all(directory)?;
        let spool = Self {
            directory: directory.to_owned(),
            next: 0,
            most: MOST_BATCHES,
        };
        let next = spool.waiting()?.last().map_or(0, |(number, _)| number + 1);
        Ok(Self { next, ..spool })
    }

    pub fn add(&mut self, batch: &Batch) -> io::Result<()> {
        let path = self.directory.join(format!("{:020}.json", self.next));
        let partial = path.with_extension("partial");
        fs::write(&partial, serde_json::to_vec(batch)?)?;
        fs::rename(partial, path)?;
        self.next += 1;
        if self.next.is_multiple_of(COUNT_EVERY) {
            let waiting = self.waiting()?;
            for (_, path) in &waiting[..waiting.len().saturating_sub(self.most)] {
                match fs::remove_file(path) {
                    // The database took it in the meantime.
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    result => result?,
                }
            }
        }
        Ok(())
    }

    /// Batches in the order they were added.
    pub fn waiting(&self) -> io::Result<Vec<(u64, PathBuf)>> {
        let mut found: Vec<(u64, PathBuf)> = fs::read_dir(&self.directory)?
            .filter_map(|entry| {
                let path = entry.ok()?.path();
                (path.extension()? == "json").then_some(())?;
                Some((path.file_stem()?.to_str()?.parse().ok()?, path))
            })
            .collect();
        found.sort();
        Ok(found)
    }

    /// Keeps a batch for inspection without trying it again.
    pub fn set_aside(path: &Path) -> io::Result<()> {
        fs::rename(path, path.with_extension("damaged"))
    }

    /// Reads a batch. A damaged one is set aside, so it cannot block those after it.
    pub fn read(path: &Path) -> io::Result<Option<Batch>> {
        match serde_json::from_slice(&fs::read(path)?) {
            Ok(batch) => Ok(Some(batch)),
            Err(_) => Self::set_aside(path).map(|()| None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn batch(at: f64) -> Batch {
        Batch {
            filesystems: vec![FileSystem {
                host: "h".into(),
                mount: "/".into(),
                at,
                size_bytes: 2,
                available_bytes: 1,
            }],
            ..Batch::default()
        }
    }

    #[test]
    fn keeps_batches_in_order_across_restarts() {
        let temp = tempfile::tempdir().unwrap();
        let mut spool = Spool::open(temp.path()).unwrap();
        spool.add(&batch(1.0)).unwrap();
        spool.add(&batch(2.0)).unwrap();
        let mut spool = Spool::open(temp.path()).unwrap();
        spool.add(&batch(3.0)).unwrap();
        let read: Vec<_> = spool
            .waiting()
            .unwrap()
            .iter()
            .map(|(_, path)| Spool::read(path).unwrap().unwrap().filesystems[0].at)
            .collect();
        assert_eq!(read, [1.0, 2.0, 3.0]);
        assert!(!batch(1.0).is_empty() && Batch::default().is_empty());
    }

    #[test]
    fn sets_damaged_batches_aside() {
        let temp = tempfile::tempdir().unwrap();
        let mut spool = Spool::open(temp.path()).unwrap();
        spool.add(&batch(1.0)).unwrap();
        let path = spool.waiting().unwrap()[0].1.clone();
        fs::write(&path, "{").unwrap();
        assert_eq!(Spool::read(&path).unwrap(), None);
        assert!(spool.waiting().unwrap().is_empty());
        assert!(path.with_extension("damaged").exists());
    }

    #[test]
    fn drops_the_oldest_batches_when_full() {
        let temp = tempfile::tempdir().unwrap();
        let mut spool = Spool::open(temp.path()).unwrap();
        spool.most = 5;
        for number in 0..COUNT_EVERY {
            spool.add(&batch(number as f64)).unwrap();
        }
        let waiting = spool.waiting().unwrap();
        assert_eq!((waiting.len(), waiting[0].0), (5, COUNT_EVERY - 5));
    }
}
