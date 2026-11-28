//! This machine's RustDesk ID, read from the local RustDesk install (`rustdesk --get-id`), so
//! the wall can offer Connect without the owner typing the ID in.
//!
//! RustDesk keeps its ID encrypted in its config, so the observer asks the binary instead. A
//! background thread asks at start and then hourly; snapshots read the cached answer.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const REFRESH: Duration = Duration::from_secs(60 * 60);
const RETRY: Duration = Duration::from_secs(5 * 60);
const TIMEOUT: Duration = Duration::from_secs(15);

static CACHE: OnceLock<Mutex<Option<String>>> = OnceLock::new();

fn cache() -> &'static Mutex<Option<String>> {
    CACHE.get_or_init(|| {
        std::thread::Builder::new()
            .name("rustdesk-id".into())
            .spawn(|| loop {
                let id = probe();
                let found = id.is_some();
                if let Ok(mut c) = cache().lock() {
                    // Keep the last good ID if a later probe fails (app updating, etc.).
                    if found {
                        *c = id;
                    }
                }
                std::thread::sleep(if found { REFRESH } else { RETRY });
            })
            .ok();
        Mutex::new(None)
    })
}

/// The cached RustDesk ID, if RustDesk is installed and answered. Starts the probe thread on
/// first use.
pub fn local_id() -> Option<String> {
    cache().lock().ok().and_then(|c| c.clone())
}

fn candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if cfg!(windows) {
        for var in ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"] {
            if let Some(dir) = std::env::var_os(var) {
                out.push(PathBuf::from(dir).join("RustDesk").join("rustdesk.exe"));
            }
        }
        out.push(PathBuf::from(r"C:\Program Files\RustDesk\rustdesk.exe"));
    } else if cfg!(target_os = "macos") {
        out.push(PathBuf::from("/Applications/RustDesk.app/Contents/MacOS/RustDesk"));
        if let Some(home) = std::env::var_os("HOME") {
            out.push(PathBuf::from(home).join("Applications/RustDesk.app/Contents/MacOS/RustDesk"));
        }
    } else {
        out.push(PathBuf::from("/usr/bin/rustdesk"));
        out.push(PathBuf::from("/usr/local/bin/rustdesk"));
    }
    out
}

fn probe() -> Option<String> {
    let bin = candidates().into_iter().find(|p| p.is_file())?;
    let mut cmd = Command::new(bin);
    cmd.arg("--get-id")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().ok()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() < TIMEOUT => std::thread::sleep(Duration::from_millis(100)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let mut out = String::new();
    use std::io::Read;
    child.stdout.take()?.read_to_string(&mut out).ok()?;
    parse_id(&out)
}

/// The ID line from `--get-id` output: digits only (the wall's Connect link takes numeric IDs).
fn parse_id(out: &str) -> Option<String> {
    out.lines()
        .map(str::trim)
        .find(|l| (6..=16).contains(&l.len()) && l.bytes().all(|b| b.is_ascii_digit()))
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::parse_id;

    #[test]
    fn id_is_the_digit_line() {
        assert_eq!(parse_id("123456789\n"), Some("123456789".into()));
        assert_eq!(parse_id("  41282391\r\n"), Some("41282391".into()));
        assert_eq!(parse_id("some log line\n987654321\n"), Some("987654321".into()));
        assert_eq!(parse_id("my-custom-id\n"), None);
        assert_eq!(parse_id(""), None);
    }
}
