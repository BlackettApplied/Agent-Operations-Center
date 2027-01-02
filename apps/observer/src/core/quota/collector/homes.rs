//! The directory lock protects names and promotion. A separate lock for each
//! name stays put when a login is replaced, and is released on process death.
use super::{Folder, Provider, STATE};
use std::fs::{self, File, TryLockError};
use std::io;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

fn secure(path: &Path, directory: bool) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if (directory && !meta.is_dir()) || (!directory && !meta.is_file()) {
        return Err(io::Error::other(
            "expected a private directory or regular file",
        ));
    }
    #[cfg(unix)]
    {
        // SAFETY: geteuid takes no arguments and has no preconditions.
        if meta.uid() != unsafe { libc::geteuid() } || (!directory && meta.nlink() != 1) {
            return Err(io::Error::other(
                "collector must own its private files and directories",
            ));
        }
        let mode = if directory { 0o700 } else { 0o600 };
        if meta.mode() & 0o7777 != mode {
            fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
            if fs::symlink_metadata(path)?.mode() & 0o7777 != mode {
                return Err(io::Error::other("could not secure collector permissions"));
            }
        }
    }
    Ok(())
}

pub(in crate::core) fn directory(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    builder.mode(0o700);
    builder.recursive(true).create(path)?;
    secure(path, true)
}

pub(super) fn secure_home(path: &Path) -> io::Result<()> {
    secure(path, true)?;
    match secure(&path.join(STATE), false) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

pub(super) fn save(path: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let tmp = path.join(".aoc-account.tmp");
    if tmp.try_exists()? {
        fs::remove_file(&tmp)?;
    }
    let mut opts = File::options();
    #[cfg(unix)]
    opts.mode(0o600);
    let mut file = opts.write(true).create_new(true).open(&tmp)?;
    secure(&tmp, false)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(tmp, path.join(name))
}

pub(in crate::core) fn lock_file(root: &Path, name: &str) -> io::Result<File> {
    let mut opts = File::options();
    #[cfg(unix)]
    opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    opts.read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join(name))
}

pub(super) fn lock(root: &Path) -> io::Result<File> {
    secure(root, true)?;
    let file = lock_file(root, ".lock")?;
    file.lock()?;
    Ok(file)
}

pub(in crate::core) fn try_account(root: &Path, name: &str) -> io::Result<Option<File>> {
    let file = lock_file(root, &format!(".lock-{name}"))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

fn number(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn parse(name: &str) -> Option<Provider> {
    let (prefix, n) = name.split_once('-')?;
    if !number(n) {
        return None;
    }
    match prefix {
        "claude" => Some(Provider::Claude),
        "codex" => Some(Provider::Codex),
        "grok" => Some(Provider::Grok),
        _ => None,
    }
}

pub(super) fn scan(root: &Path) -> io::Result<Vec<Folder>> {
    let mut folders = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Some(provider) = parse(name.strip_prefix(".previous-").unwrap_or(&name)) else {
            continue;
        };
        secure_home(&entry.path())?;
        folders.push(Folder {
            name,
            provider,
            path: entry.path(),
        });
    }
    folders.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(folders)
}

// Run under the directory lock, including before allocating numbers. Old
// versions moved a login aside *before* signing in. The backup may be the
// only verified home even when a partial replacement exists.
pub(super) fn recover(root: &Path) -> io::Result<()> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name.strip_prefix(".new-").is_some_and(number) {
            if let Some(_abandoned) = try_account(root, &name)? {
                clear_stage(root, &name)?;
            }
        } else if let Some(target) = name
            .strip_prefix(".previous-")
            .filter(|s| parse(s).is_some())
        {
            let Some(_guard) = try_account(root, target)? else {
                continue;
            };
            secure_home(&entry.path())?;
            let dest = root.join(target);
            if dest.try_exists()? {
                secure_home(&dest)?;
                // Only the live reauth path has proof of a successful sign-in.
                // A worker can reconstruct matching IDs from config alone.
                // After a crash, leave both homes visible for explicit resolution.
                if fs::read_dir(&dest)?.next().is_some() {
                    continue;
                }
                fs::remove_dir(&dest)?;
            }
            fs::rename(entry.path(), dest)?;
        }
    }
    Ok(())
}

pub(in crate::core) fn available(root: &Path, prefix: &str) -> io::Result<String> {
    for n in 1usize.. {
        let name = format!("{prefix}-{n}");
        if !root.join(&name).try_exists()?
            && !root.join(format!(".previous-{name}")).try_exists()?
        {
            return Ok(name);
        }
    }
    unreachable!()
}

pub(super) fn stage_name() -> String {
    format!(".new-{}", rand::random::<u128>())
}

pub(super) fn clear_stage(root: &Path, name: &str) -> io::Result<()> {
    let stage = root.join(name);
    if stage.try_exists()? {
        fs::remove_dir_all(stage)?;
    }
    fs::remove_file(root.join(format!(".lock-{name}")))
}

fn discard_backup(backup: &Path) -> io::Result<()> {
    // Move first so an interrupted recursive removal cannot turn a verified
    // backup into an ambiguous one. Recovery sweeps abandoned stages.
    let trash = backup.with_file_name(stage_name());
    fs::rename(backup, &trash)?;
    fs::remove_dir_all(trash)
}

pub(super) fn swap(staged: &Path, active: &Path) -> io::Result<()> {
    swap_using(staged, active, exchange)
}

pub(super) fn swap_using(
    staged: &Path,
    active: &Path,
    exchange: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    let name = active.file_name().unwrap().to_string_lossy();
    let backup = active.with_file_name(format!(".previous-{name}"));
    if backup.try_exists()? {
        return Err(io::Error::other(
            "resolve the previous login shown by collect list first",
        ));
    }
    match exchange(staged, active) {
        #[cfg(unix)]
        Err(e)
            if matches!(
                e.raw_os_error(),
                Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP | libc::EXDEV)
            ) =>
        {
            // shfs and some other FUSE filesystems support only ordinary rename.
            fs::rename(active, &backup)?;
            if let Err(e) = fs::rename(staged, active) {
                fs::rename(&backup, active)?;
                return Err(e);
            }
            discard_backup(&backup)
        }
        result => result,
    }
}

#[cfg(target_os = "linux")]
fn exchange(staged: &Path, active: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let staged = CString::new(staged.as_os_str().as_bytes())?;
    let active = CString::new(active.as_os_str().as_bytes())?;
    // SAFETY: both C strings live through this call. A crash leaves the old
    // home either active or in the recoverable staging slot, never missing.
    let rc = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            staged.as_ptr(),
            libc::AT_FDCWD,
            active.as_ptr(),
            libc::RENAME_EXCHANGE,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(target_os = "linux"))]
fn exchange(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::Error::other("collector reauth requires Linux"))
}
