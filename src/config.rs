//! The TOML configuration file.

use serde::Deserialize;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

pub const SYSTEM_PATH: &str = "/etc/job-ledger.toml";

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Postgres connection URL.
    pub database: String,
    /// Name recorded for this machine; its host name when unset.
    pub host: Option<String>,
    #[serde(default = "default_spool")]
    pub spool: PathBuf,
    /// State directory of a relay-jobs coordinator to import job records from.
    pub relay_jobs: Option<PathBuf>,
    /// State directory of a relay-jobs worker, for jobs that other coordinators sent here.
    pub relay_worker: Option<PathBuf>,
    /// Mount points whose free space is recorded, and whose use when `areas` are named.
    #[serde(default = "default_filesystems")]
    pub filesystems: Vec<PathBuf>,
    /// Directories to measure, by the name of what they hold. A `*` stands for any one name.
    #[serde(default)]
    pub areas: BTreeMap<String, Vec<PathBuf>>,
    #[serde(default = "default_retention")]
    pub retention_days: u32,
}

fn default_spool() -> PathBuf {
    "/var/lib/job-ledger/spool".into()
}
fn default_filesystems() -> Vec<PathBuf> {
    vec!["/".into()]
}
fn default_retention() -> u32 {
    400
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = fs::read_to_string(path)
            .map_err(|error| format!("read configuration {}: {error}", path.display()))?;
        // The parser quotes the offending line, which may hold the database password.
        toml::from_str(&text).map_err(|error: toml::de::Error| {
            format!("configuration {}: {}", path.display(), error.message())
        })
    }

    /// The user's own file when there is one, else the system's.
    pub fn default_path(home: Option<&Path>) -> PathBuf {
        home.map(|home| home.join(".config/job-ledger/job-ledger.toml"))
            .filter(|path| path.is_file())
            .unwrap_or_else(|| SYSTEM_PATH.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fills_in_defaults_and_rejects_mistakes() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("c.toml");
        fs::write(&path, "database = \"postgres://x\"\n").unwrap();
        let config = Config::load(&path).unwrap();
        assert_eq!(
            (config.retention_days, config.filesystems),
            (400, vec![PathBuf::from("/")])
        );
        assert_eq!(config.spool, default_spool());
        assert!(config.areas.is_empty());
        fs::write(&path, "database = \"postgres://u:hunter2@h\"\nhots = 1\n").unwrap();
        let error = Config::load(&path).unwrap_err();
        assert!(
            error.contains("hots") && !error.contains("hunter2"),
            "{error}"
        );
        assert!(
            Config::load(&temp.path().join("none"))
                .unwrap_err()
                .contains("read configuration")
        );
    }

    #[test]
    fn prefers_the_users_file() {
        let temp = tempfile::tempdir().unwrap();
        assert_eq!(
            Config::default_path(Some(temp.path())),
            Path::new(SYSTEM_PATH)
        );
        let own = temp.path().join(".config/job-ledger/job-ledger.toml");
        fs::create_dir_all(own.parent().unwrap()).unwrap();
        fs::write(&own, "").unwrap();
        assert_eq!(Config::default_path(Some(temp.path())), own);
        assert_eq!(Config::default_path(None), Path::new(SYSTEM_PATH));
    }
}
