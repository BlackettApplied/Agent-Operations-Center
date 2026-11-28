//! Per-data-dir daemon lock (`<data_dir>/daemon.lock` + `<data_dir>/daemon.pid`).
//!
//! Uses OS kernel exclusive file locking (`std::fs::File::try_lock`) so locks are
//! automatically released on process crash or `SIGKILL`, preventing stale lockfiles.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DaemonLockStatus {
    pub running: bool,
    pub pid: Option<u32>,
}

/// Guard holding the exclusive per-data-dir daemon lock for the lifetime of `aoc run`.
pub struct DaemonLock {
    _file: File,
    pid_path: PathBuf,
    pid: u32,
}

impl Drop for DaemonLock {
    fn drop(&mut self) {
        // Only remove daemon.pid if it still records our PID.
        if read_pid_file(&self.pid_path) == Some(self.pid) {
            let _ = fs::remove_file(&self.pid_path);
        }
        // `_file` drops here and the OS releases the exclusive lock immediately.
    }
}

pub fn lock_file_path(data_dir: &Path) -> PathBuf {
    data_dir.join("daemon.lock")
}

pub fn pid_file_path(data_dir: &Path) -> PathBuf {
    data_dir.join("daemon.pid")
}

/// Acquire the exclusive daemon lock for `data_dir`.
///
/// If another `aoc run` instance already holds the lock for this data directory,
/// returns a clear error naming the data dir and the existing PID (when readable).
pub fn acquire_daemon_lock(data_dir: &Path) -> Result<DaemonLock, String> {
    fs::create_dir_all(data_dir)
        .map_err(|e| format!("failed to create data directory {}: {e}", data_dir.display()))?;

    let lock_path = lock_file_path(data_dir);
    let pid_path = pid_file_path(data_dir);

    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|e| format!("failed to open daemon lock {}: {e}", lock_path.display()))?;

    match file.try_lock() {
        Ok(()) => {
            let pid = std::process::id();
            let _ = fs::write(&pid_path, format!("{pid}\n"));
            Ok(DaemonLock {
                _file: file,
                pid_path,
                pid,
            })
        }
        Err(TryLockError::WouldBlock) => {
            let holder = read_pid_file(&pid_path);
            let pid_desc = match holder {
                Some(pid) => format!("pid {pid}"),
                None => "unknown pid".to_string(),
            };
            Err(format!(
                "another aoc daemon is already running for data dir {} ({pid_desc}; lock: {})",
                data_dir.display(),
                lock_path.display()
            ))
        }
        Err(TryLockError::Error(err)) => Err(format!(
            "failed to acquire daemon lock {}: {err}",
            lock_path.display()
        )),
    }
}

/// Non-intrusively probe whether a daemon currently holds the lock for `data_dir`.
pub fn check_daemon_running(data_dir: &Path) -> DaemonLockStatus {
    let lock_path = lock_file_path(data_dir);
    if !lock_path.exists() {
        return DaemonLockStatus {
            running: false,
            pid: None,
        };
    }

    let Ok(file) = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock_path)
    else {
        return DaemonLockStatus {
            running: false,
            pid: None,
        };
    };

    match file.try_lock() {
        Ok(()) => {
            // Not locked by any running process; release immediately.
            drop(file);
            DaemonLockStatus {
                running: false,
                pid: None,
            }
        }
        Err(TryLockError::WouldBlock) => DaemonLockStatus {
            running: true,
            pid: read_pid_file(&pid_file_path(data_dir)),
        },
        Err(TryLockError::Error(_)) => DaemonLockStatus {
            running: false,
            pid: None,
        },
    }
}

fn read_pid_file(path: &Path) -> Option<u32> {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .filter(|&pid| pid > 0)
}
