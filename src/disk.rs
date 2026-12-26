//! What uses the disks: the size of every directory worth knowing by name.
//!
//! One pass over a file system puts each file in the deepest named directory around it
//! and the rest under the mount point, so the sizes add up to the whole.

use crate::project::locate;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs, io,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};

/// The area of files outside every named directory.
const REST: &str = "other";
/// Directories smaller than this are not worth a row and count toward the one around them.
const SMALLEST: u64 = 10_000_000;

/// The size of one directory at one moment.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Directory {
    pub host: String,
    pub at: f64,
    pub area: String,
    pub path: String,
    pub project: Option<String>,
    pub workspace: Option<String>,
    pub bytes: u64,
    /// The part that installing or building again brings back.
    pub rebuildable_bytes: u64,
}

struct Pattern {
    area: String,
    /// Path components; `*` stands for any one.
    parts: Vec<Vec<u8>>,
}

/// Which directories to measure, by the name of the area they belong to.
pub struct Areas {
    patterns: Vec<Pattern>,
    /// Never open a directory outside the named ones. macOS asks the person at the screen
    /// before a program reads their documents, photos or other programs' data.
    named_only: bool,
}

impl Areas {
    pub fn new(named: &BTreeMap<String, Vec<PathBuf>>, named_only: bool) -> Self {
        let mut patterns: Vec<Pattern> = named
            .iter()
            .flat_map(|(area, paths)| paths.iter().map(move |path| (area, path)))
            .map(|(area, path)| Pattern {
                area: area.clone(),
                parts: parts(path),
            })
            .collect();
        // A directory named exactly wins over a wildcard.
        patterns.sort_by_key(|pattern| pattern.parts.iter().filter(|part| *part == b"*").count());
        Self {
            patterns,
            named_only,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.patterns.is_empty()
    }

    fn of(&self, path: &Path, depth: usize) -> Option<&str> {
        // Most directories lie deeper than every pattern, so look at the depth first.
        let mut candidates = self
            .patterns
            .iter()
            .filter(|pattern| pattern.parts.len() == depth)
            .peekable();
        candidates.peek()?;
        let found = parts(path);
        candidates
            .find(|pattern| {
                pattern
                    .parts
                    .iter()
                    .zip(&found)
                    .all(|(wanted, part)| wanted == b"*" || wanted == part)
            })
            .map(|pattern| pattern.area.as_str())
    }

    /// Whether to stay out of a directory without a name of its own. Zero is the area
    /// around everything, so any other holds it.
    fn skips(&self, path: &Path, depth: usize, named: usize) -> bool {
        self.named_only && named == 0 && {
            let found = parts(path);
            !self.patterns.iter().any(|pattern| {
                pattern.parts.len() > depth
                    && pattern
                        .parts
                        .iter()
                        .zip(&found)
                        .all(|(wanted, part)| wanted == b"*" || wanted == part)
            })
        }
    }
}

/// The device numbers of the file system at `mount`. The one macOS starts from comes in
/// two parts: the system, and everything else, which appears inside it.
fn devices(mount: &Path) -> io::Result<Vec<u64>> {
    let mut devices = vec![fs::metadata(mount)?.dev()];
    if cfg!(target_os = "macos") && mount == Path::new("/") {
        devices.push(fs::metadata("/System/Volumes/Data")?.dev());
    }
    Ok(devices)
}

fn parts(path: &Path) -> Vec<Vec<u8>> {
    path.components()
        .skip(1)
        .map(|part| part.as_os_str().as_bytes().to_vec())
        .collect()
}

struct Named {
    around: usize,
    area: String,
    path: PathBuf,
    bytes: u64,
    rebuildable: u64,
}

struct Visit {
    path: PathBuf,
    depth: usize,
    named: usize,
    rebuildable: bool,
}

/// Measures the file system mounted at `mount`, without entering others. `None` when
/// `stop` asked for an early end.
pub fn measure(
    mount: &Path,
    areas: &Areas,
    host: &str,
    at: f64,
    stop: &dyn Fn() -> bool,
) -> io::Result<Option<Vec<Directory>>> {
    let devices = devices(mount)?;
    let depth = parts(mount).len();
    let mut found = vec![Named {
        around: 0,
        area: areas.of(mount, depth).unwrap_or(REST).to_owned(),
        path: mount.to_owned(),
        bytes: 0,
        rebuildable: 0,
    }];
    let mut waiting = vec![Visit {
        path: mount.to_owned(),
        depth,
        named: 0,
        rebuildable: false,
    }];
    while let Some(visit) = waiting.pop() {
        if stop() {
            return Ok(None);
        }
        // Files come and go while others work; what is gone uses nothing.
        let Ok(entries) = fs::read_dir(&visit.path) else {
            continue;
        };
        let mut bytes = 0;
        let mut below = Vec::new();
        let mut rebuildable = visit.rebuildable;
        for entry in entries.flatten() {
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if !devices.contains(&metadata.dev()) {
                continue;
            }
            let size = metadata.blocks() * 512;
            if metadata.is_dir() {
                bytes += size;
                below.push(entry);
            } else {
                // Package managers link one file into many places. Each gets its share.
                bytes += size / metadata.nlink().max(1);
                // Compilers mark output directories this way for backup tools.
                rebuildable |= entry.file_name() == "CACHEDIR.TAG";
            }
        }
        found[visit.named].bytes += bytes;
        if rebuildable {
            found[visit.named].rebuildable += bytes;
        }
        for entry in below {
            let path = entry.path();
            let depth = visit.depth + 1;
            let named = match areas.of(&path, depth) {
                Some(area) => {
                    found.push(Named {
                        around: visit.named,
                        area: area.to_owned(),
                        path: path.clone(),
                        bytes: 0,
                        rebuildable: 0,
                    });
                    found.len() - 1
                }
                None if areas.skips(&path, depth, visit.named) => continue,
                None => visit.named,
            };
            waiting.push(Visit {
                rebuildable: rebuildable || entry.file_name() == "node_modules",
                path,
                depth,
                named,
            });
        }
    }
    // A directory is found after the one around it, so backwards every small one moves out.
    for at in (1..found.len()).rev() {
        if found[at].bytes < SMALLEST {
            let (around, bytes) = (found[at].around, std::mem::take(&mut found[at].bytes));
            found[around].bytes += bytes;
            found[around].rebuildable += std::mem::take(&mut found[at].rebuildable);
        }
    }
    if areas.named_only {
        // The rest was not looked at, but the file system knows how much there is.
        let space = rustix::fs::statvfs(mount)?;
        let used = space.f_blocks.saturating_sub(space.f_bavail) * space.f_frsize;
        let named: u64 = found[1..].iter().map(|named| named.bytes).sum();
        found[0].bytes = used.saturating_sub(named);
    }
    let directories = found
        .into_iter()
        .filter(|named| named.bytes > 0)
        .map(|named| {
            let location = locate(&named.path);
            Directory {
                host: host.to_owned(),
                at,
                area: named.area,
                path: named.path.to_string_lossy().into_owned(),
                project: location.project,
                workspace: location.workspace,
                bytes: named.bytes,
                rebuildable_bytes: named.rebuildable,
            }
        })
        .collect();
    Ok(Some(directories))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Large enough that directories themselves do not show.
    const UNIT: usize = 10 << 20;

    fn file(root: &Path, path: &str, size: usize) {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, vec![1; size]).unwrap();
    }

    fn areas(root: &Path, named_only: bool) -> Areas {
        let named = |paths: &[&str]| paths.iter().map(|path| root.join(path)).collect();
        Areas::new(
            &BTreeMap::from([
                ("checkouts".to_owned(), named(&["repos/*", "trees/*/*"])),
                ("the main one".to_owned(), named(&["repos/main"])),
            ]),
            named_only,
        )
    }

    #[test]
    fn puts_every_file_in_the_deepest_named_directory() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        file(root, "repos/studio/src/a", 2 * UNIT);
        file(root, "repos/studio/node_modules/x/b", 3 * UNIT);
        file(root, "repos/studio/target/CACHEDIR.TAG", 1);
        file(root, "repos/studio/target/debug/c", 4 * UNIT);
        file(root, "repos/main/a", 2 * UNIT);
        file(root, "repos/tiny/node_modules/a", UNIT / 2);
        file(root, "trees/studio/t3/a", 2 * UNIT);
        file(root, "cache/big", 6 * UNIT);
        fs::create_dir_all(root.join("trees/studio/t4")).unwrap();
        for linked in ["cache/linked", "trees/studio/t4/linked"] {
            fs::hard_link(root.join("cache/big"), root.join(linked)).unwrap();
        }
        std::os::unix::fs::symlink(root.join("cache"), root.join("repos/link")).unwrap();

        let found = measure(root, &areas(root, false), "server", 5.0, &|| false)
            .unwrap()
            .unwrap();
        let of = |path: &str| {
            let path = root.join(path);
            let found = found
                .iter()
                .find(|directory| Path::new(&directory.path) == path)
                .unwrap_or_else(|| panic!("{path:?} is missing"));
            let units = |bytes: u64| (bytes as f64 / UNIT as f64 * 2.0).round() / 2.0;
            (
                found.area.as_str(),
                units(found.bytes),
                units(found.rebuildable_bytes),
            )
        };
        assert_eq!(of("repos/studio"), ("checkouts", 9.0, 7.0));
        assert_eq!(of("repos/main"), ("the main one", 2.0, 0.0));
        assert_eq!(of("trees/studio/t3"), ("checkouts", 2.0, 0.0));
        assert_eq!(of("trees/studio/t4"), ("checkouts", 2.0, 0.0));
        assert_eq!(of(""), ("other", 4.5, 0.5));
        assert_eq!(found.len(), 5);
        let studio = found
            .iter()
            .find(|directory| directory.path.ends_with("repos/studio"))
            .unwrap();
        assert_eq!(
            (studio.host.as_str(), studio.at, studio.project.as_deref()),
            ("server", 5.0, Some("studio"))
        );
    }

    #[test]
    fn stays_out_of_directories_without_a_name() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        file(root, "repos/studio/src/deep/a", 2 * UNIT);
        file(root, "trees/studio/t3/a", 2 * UNIT);
        file(root, "Documents/private", 2 * UNIT);
        let areas = areas(root, true);
        let skips = |path: &str, named| {
            let path = root.join(path);
            areas.skips(&path, parts(&path).len(), named)
        };
        assert!(skips("Documents", 0) && skips("trees/studio/t3/src", 0));
        assert!(!skips("trees", 0) && !skips("trees/studio", 0) && !skips("trees/x/t3/src", 1));
        let found = measure(root, &areas, "mac", 5.0, &|| false)
            .unwrap()
            .unwrap();
        // The whole disk is in use, not only what was opened.
        let space = rustix::fs::statvfs(root).unwrap();
        let used = (space.f_blocks - space.f_bavail) * space.f_frsize;
        let total: u64 = found.iter().map(|directory| directory.bytes).sum();
        assert!(total.abs_diff(used) < 1 << 30, "{total} {used}");
        assert_eq!(found.iter().filter(|found| found.area != REST).count(), 2);
    }

    #[test]
    fn ends_early_and_reports_a_missing_disk() {
        let temp = tempfile::tempdir().unwrap();
        let areas = areas(temp.path(), false);
        assert!(!areas.is_empty() && Areas::new(&BTreeMap::new(), false).is_empty());
        let early = measure(temp.path(), &areas, "server", 5.0, &|| true).unwrap();
        assert_eq!(early, None);
        assert!(measure(Path::new("/nonexistent"), &areas, "server", 5.0, &|| false).is_err());
    }
}
