//! Claude's proper-lockfile directories, in the same order as the CLI.
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use super::{Home, Result};

const BUSY: &str = "Claude is busy. Wait for it to finish and retry.";

struct Held {
    path: PathBuf,
    file: File,
    stale: Duration,
}

fn same(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        a.dev() == b.dev() && a.ino() == b.ino()
    }
    #[cfg(windows)]
    {
        a.created().is_ok() && a.created().ok() == b.created().ok()
    }
}

fn open(path: &Path) -> std::io::Result<File> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES, FILE_FLAG_BACKUP_SEMANTICS.
        File::options()
            .access_mode(0x180)
            .custom_flags(0x02000000)
            .open(path)
    }
    #[cfg(unix)]
    File::open(path)
}

impl Held {
    fn acquire(path: PathBuf, secs: u64, until: Instant) -> Result<Self> {
        let stale = Duration::from_secs(secs);
        loop {
            match fs::create_dir(&path) {
                Ok(()) => match open(&path) {
                    Ok(file) => return Ok(Self { path, file, stale }),
                    Err(_) => {
                        let _ = fs::remove_dir(&path);
                        return Err(BUSY);
                    }
                },
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    if let Ok(m) = fs::symlink_metadata(&path) {
                        if !m.is_dir() {
                            return Err(BUSY);
                        }
                        if m.modified()
                            .ok()
                            .and_then(|t| t.elapsed().ok())
                            .is_some_and(|age| age > stale)
                            && fs::symlink_metadata(&path).is_ok_and(|now| {
                                same(&m, &now) && m.modified().ok() == now.modified().ok()
                            })
                            && fs::remove_dir(&path).is_ok()
                        {
                            continue;
                        }
                    }
                }
                Err(_) => return Err(BUSY),
            }
            if Instant::now() >= until {
                return Err(BUSY);
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    fn ours(&self) -> bool {
        self.file.metadata().is_ok_and(|m| {
            fs::symlink_metadata(&self.path).is_ok_and(|now| same(&m, &now))
                && m.modified()
                    .ok()
                    .and_then(|t| t.elapsed().ok())
                    .is_some_and(|age| age < self.stale)
        })
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        if self.ours() {
            let _ = fs::remove_dir(&self.path);
        }
    }
}

pub(super) struct Locks {
    held: Arc<Vec<Held>>,
    worker: Option<(mpsc::Sender<()>, thread::JoinHandle<()>)>,
}

fn sibling(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(".lock");
    path.with_file_name(name)
}

impl Locks {
    pub fn take(home: &Home) -> Result<Self> {
        let mut held = Vec::new();
        let Some(config) = &home.config else {
            return Ok(Self {
                held: Arc::new(held),
                worker: None,
            });
        };
        let until = Instant::now() + Duration::from_secs(3);
        for (path, secs) in [
            (home.dir.join(".oauth_refresh.lock"), 60),
            (sibling(&home.dir), 60),
            (sibling(config), 10),
        ] {
            held.push(Held::acquire(path, secs, until)?);
        }
        held.reverse();
        let held = Arc::new(held);
        let locks = held.clone();
        let (tx, rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            while rx.recv_timeout(Duration::from_secs(2)) == Err(mpsc::RecvTimeoutError::Timeout) {
                for lock in locks.iter() {
                    if !lock.ours() || lock.file.set_modified(SystemTime::now()).is_err() {
                        return;
                    }
                }
            }
        });
        Ok(Self {
            held,
            worker: Some((tx, worker)),
        })
    }

    pub fn check(&self) -> Result<()> {
        if self.worker.as_ref().is_some_and(|(_, t)| t.is_finished())
            || !self.held.iter().all(Held::ours)
        {
            return Err(BUSY);
        }
        Ok(())
    }
}

impl Drop for Locks {
    fn drop(&mut self) {
        if let Some((tx, worker)) = self.worker.take() {
            let _ = tx.send(());
            let _ = worker.join();
        }
    }
}
