//! Runtime state the daemon publishes for the GUI, plus the single-instance lock.

use std::fs::{self, File, OpenOptions};
use std::io;

use serde::{Deserialize, Serialize};

use crate::paths;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Output {
    pub name: String,
    pub description: String,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    pub outputs: Vec<Output>,
}

impl State {
    pub fn load() -> Option<Self> {
        serde_json::from_slice(&fs::read(paths::state_file()).ok()?).ok()
    }

    pub fn save(&self) -> io::Result<()> {
        let path = paths::state_file();
        fs::create_dir_all(paths::runtime_dir())?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        fs::rename(tmp, path)
    }
}

fn open_lock() -> io::Result<File> {
    fs::create_dir_all(paths::runtime_dir())?;
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(paths::lock_file())
}

/// Takes the daemon lock; `Ok(None)` means another daemon holds it. Keep the file alive to hold it.
pub fn acquire_lock() -> io::Result<Option<File>> {
    let file = open_lock()?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(e)) => Err(e),
    }
}

/// True when a daemon currently holds the lock.
pub fn daemon_running() -> bool {
    // Taking and immediately dropping the lock is a harmless probe.
    matches!(acquire_lock(), Ok(None))
}
