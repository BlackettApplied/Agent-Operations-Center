//! Take each provider's locks in the same order as its CLI.
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use super::{Home, Result};

pub(super) const BUSY: &str = "The login is busy. Wait a few seconds and retry.";

fn codex_lock(dir: &Path, name: &str, until: Instant) -> Result<File> {
    let file = super::homes::lock_file(dir, name).map_err(|_| BUSY)?;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(fs::TryLockError::WouldBlock) if Instant::now() < until => {
                thread::sleep(Duration::from_millis(50))
            }
            Err(_) => return Err(BUSY),
        }
    }
}

struct Held {
    path: PathBuf,
    file: File,
    stale: Duration,
}

#[cfg(unix)]
fn id(file: &File) -> std::io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let m = file.metadata()?;
    Ok((m.dev(), m.ino()))
}

#[cfg(windows)]
fn id(file: &File) -> std::io::Result<(u64, u64)> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: file owns the open directory handle and info is writable.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    Ok((info.dwVolumeSerialNumber.into(), index))
}

pub(super) fn same(file: &File, path: &Path) -> bool {
    id(file).is_ok_and(|a| open(path).and_then(|f| id(&f)).is_ok_and(|b| a == b))
}

pub(super) fn open(path: &Path) -> std::io::Result<File> {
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
    {
        use std::os::unix::fs::OpenOptionsExt;
        File::options()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)
    }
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
                            .is_ok_and(|t| t.elapsed().unwrap_or_default() > stale)
                            && open(&path).is_ok_and(|file| {
                                same(&file, &path)
                                    && file
                                        .metadata()
                                        .and_then(|m| m.modified())
                                        .is_ok_and(|t| t.elapsed().unwrap_or_default() > stale)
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

    fn fresh(&self) -> bool {
        same(&self.file, &self.path)
            && self
                .file
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|t| t.elapsed().unwrap_or_default() < self.stale)
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        if same(&self.file, &self.path) {
            let _ = fs::remove_dir(&self.path);
        }
    }
}

pub(super) struct Locks {
    _codex: Option<[File; 2]>,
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
        let until = Instant::now() + Duration::from_secs(3);
        let Some(config) = &home.config else {
            home.check_codex_store()?;
            let auth = codex_lock(&home.dir, "auth.lock", until)?;
            let json = codex_lock(&home.dir, "auth.json.lock", until)?;
            return Ok(Self {
                _codex: Some([json, auth]),
                held: Arc::new(held),
                worker: None,
            });
        };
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
                    if !lock.fresh() || lock.file.set_modified(SystemTime::now()).is_err() {
                        return;
                    }
                }
            }
        });
        Ok(Self {
            _codex: None,
            held,
            worker: Some((tx, worker)),
        })
    }

    pub fn check(&self) -> Result<()> {
        if self.worker.as_ref().is_some_and(|(_, t)| t.is_finished())
            || !self.held.iter().all(Held::fresh)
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
