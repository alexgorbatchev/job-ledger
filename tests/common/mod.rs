//! A database of its own for each test, on the server `just test` starts.

use postgres::{Client, NoTls};

pub struct Database {
    admin: String,
    name: String,
    pub url: String,
}

impl Database {
    /// `None` without a server, so a plain `cargo test` still runs everything else.
    pub fn new(name: &str) -> Option<Self> {
        let Ok(admin) = std::env::var("JOB_LEDGER_TEST_DATABASE") else {
            eprintln!("skipped: JOB_LEDGER_TEST_DATABASE is not set; run `just test`");
            return None;
        };
        let name = format!("test_{name}_{}", std::process::id());
        Client::connect(&admin, NoTls)
            .unwrap()
            .batch_execute(&format!("CREATE DATABASE {name}"))
            .unwrap();
        let url = format!("{}/{name}", admin.rsplit_once('/').unwrap().0);
        Some(Self { admin, name, url })
    }
}

impl Drop for Database {
    fn drop(&mut self) {
        if let Ok(mut admin) = Client::connect(&self.admin, NoTls) {
            let _ = admin.batch_execute(&format!("DROP DATABASE {} WITH (FORCE)", self.name));
        }
    }
}
