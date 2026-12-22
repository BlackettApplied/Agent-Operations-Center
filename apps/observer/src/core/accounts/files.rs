use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{de::DeserializeOwned, Serialize};

use super::{homes, Result, CHANGED};

const FILE_ERROR: &str =
    "Could not update a private file. Close any app holding it open and retry.";

pub(super) fn directory(path: &Path) -> Result<()> {
    homes::directory(path).map_err(|_| "Could not secure the account folder.")?;
    #[cfg(windows)]
    {
        use crate::core::{identity::windows_principal, platform::hidden_command};
        let error = "Could not restrict the account folder to this user.";
        let user = windows_principal().ok_or(error)?;
        if !hidden_command("icacls")
            .arg(path)
            .args(["/inheritance:r", "/grant:r", &format!("{user}:(OI)(CI)F")])
            .output()
            .is_ok_and(|o| o.status.success())
        {
            return Err(error);
        }
    }
    Ok(())
}

pub(super) fn read(path: &Path) -> Result<Option<Vec<u8>>> {
    let error = "Could not read a local account file.";
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() && m.len() <= 64 * 1024 * 1024 => {
            fs::read(path).map(Some).map_err(|_| error)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        _ => Err(error),
    }
}

pub(super) fn json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    read(path)?
        .map(|bytes| {
            serde_json::from_slice(&bytes)
                .map_err(|_| "Invalid account file. Check the saved login.")
        })
        .transpose()
}

pub(super) fn save(path: &Path, data: &impl Serialize) -> Result<()> {
    let bytes = serde_json::to_vec(data).map_err(|_| FILE_ERROR)?;
    replace(path, Some(&bytes), || Ok(()), rename)
}

pub(super) fn rename(src: &Path, dst: &Path) -> io::Result<()> {
    fs::rename(src, dst)
}

pub(super) fn remove(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(FILE_ERROR),
    }
}

pub(super) fn temporary(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".aoc-switch.tmp");
    name.into()
}

// The accounts lock owns the scratch name. Repeat the comparison on each
// sharing violation so a Codex refresh during the wait wins.
pub(super) fn replace(
    path: &Path,
    bytes: Option<&[u8]>,
    check: impl Fn() -> Result<()>,
    rename: fn(&Path, &Path) -> io::Result<()>,
) -> Result<()> {
    let tmp = temporary(path);
    remove(&tmp)?;
    let result = (|| {
        if let Some(bytes) = bytes {
            let mut opts = File::options();
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut f = opts
                .write(true)
                .create_new(true)
                .open(&tmp)
                .map_err(|_| FILE_ERROR)?;
            f.write_all(bytes)
                .and_then(|_| f.sync_all())
                .map_err(|_| FILE_ERROR)?;
        }
        for attempt in 0..=6 {
            check()?;
            let op = if bytes.is_some() {
                rename(&tmp, path)
            } else {
                fs::remove_file(path)
            };
            match op {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(CHANGED),
                Err(e) if attempt < 6 && matches!(e.raw_os_error(), Some(5 | 32 | 33)) => {
                    std::thread::sleep(Duration::from_millis(50))
                }
                Err(_) => return Err(FILE_ERROR),
            }
        }
        unreachable!()
    })();
    if result.is_err() {
        remove(&tmp)?;
    }
    result
}

pub(super) fn dialog(dir: &Path) -> Result<bool> {
    use crate::adapters::hooks::{read_settings_json, write_settings_using};
    const KEY: &str = "CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG";
    let error = "Could not update Claude settings.json. Check its env section.";
    let path = dir.join("settings.json");
    let original = read(&path)?;
    let (mut settings, existed) = read_settings_json(&path).map_err(|_| error)?;
    let env = settings
        .as_object_mut()
        .ok_or(error)?
        .entry("env")
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .ok_or(error)?;
    if env.get(KEY).and_then(|v| v.as_str()) == Some("1") {
        return Ok(false);
    }
    env.insert(KEY.into(), "1".into());
    write_settings_using(&path, &settings, existed, |bytes| {
        replace(
            &path,
            Some(bytes),
            || {
                if read(&path)? != original {
                    return Err(CHANGED);
                }
                Ok(())
            },
            rename,
        )
        .map_err(io::Error::other)
    })
    .map_err(|_| error)?;
    Ok(true)
}
