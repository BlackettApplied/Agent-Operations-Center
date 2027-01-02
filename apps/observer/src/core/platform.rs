//! Lightweight cross-platform host inventory, process helpers, and signal utilities.

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use aoc_protocol::wire::MinimalInventory;
use aoc_protocol::Os;

pub const OBSERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Build a `Command` that never flashes a console window when invoked from a GUI-subsystem
/// Windows process (`aocw.exe` with `windows_subsystem = "windows"`).
pub fn hidden_command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut cmd = cmd;
        cmd.creation_flags(CREATE_NO_WINDOW);
        return cmd;
    }
    #[cfg(not(windows))]
    {
        cmd
    }
}

/// Start probes in a group we can terminate together with their descendants.
pub(super) fn isolate_cli(cmd: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(not(unix))]
    let _ = cmd;
}

pub(super) fn stop_cli(child: &mut std::process::Child) {
    #[cfg(unix)]
    // SAFETY: the unreaped child leads its own process group.
    unsafe {
        libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
    }
    #[cfg(windows)]
    let _ = hidden_command("taskkill")
        .args(["/PID", &child.id().to_string(), "/T", "/F"])
        .output();
    let _ = child.kill();
    let _ = child.wait();
}

/// Run this process ahead of ordinary programs, so a machine at full load still reports.
/// Windows only: raising priority needs root elsewhere (macOS uses the LaunchAgent's
/// `ProcessType`). Child processes start at normal priority.
pub fn raise_process_priority() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Threading::{
            GetCurrentProcess, SetPriorityClass, ABOVE_NORMAL_PRIORITY_CLASS,
        };
        SetPriorityClass(GetCurrentProcess(), ABOVE_NORMAL_PRIORITY_CLASS);
    }
}

/// Put the calling thread behind the rest of AOC, for bulk work that can wait.
pub fn lower_thread_priority() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_LOWEST,
        };
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST);
    }
    #[cfg(target_os = "macos")]
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0);
    }
}

/// Wait for a graceful shutdown signal (`Ctrl-C` / `SIGINT` everywhere, plus `SIGTERM` on Unix
/// so `launchctl bootout` stops the macOS LaunchAgent cleanly).
pub async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut sigterm) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = sigterm.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }

    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

pub fn current_os() -> Os {
    #[cfg(target_os = "windows")]
    {
        Os::Windows
    }
    #[cfg(target_os = "macos")]
    {
        Os::Macos
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        Os::Linux
    }
}

pub fn current_arch() -> String {
    env::consts::ARCH.to_string()
}

pub fn gather_inventory(rustdesk_id: Option<String>) -> MinimalInventory {
    MinimalInventory {
        hostname: detect_hostname(),
        os: current_os(),
        os_version: detect_os_version(),
        arch: current_arch(),
        observer_version: OBSERVER_VERSION.to_string(),
        rustdesk_id,
    }
}

fn detect_hostname() -> String {
    #[cfg(windows)]
    {
        if let Ok(name) = env::var("COMPUTERNAME") {
            let trimmed = name.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }

    if let Ok(name) = env::var("HOSTNAME") {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }

    #[cfg(unix)]
    {
        if let Ok(raw) = fs::read_to_string("/etc/hostname") {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        for bin in ["/bin/hostname", "hostname"] {
            if let Ok(out) = hidden_command(bin).output() {
                if out.status.success() {
                    let trimmed = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    if !trimmed.is_empty() {
                        return trimmed;
                    }
                }
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    {
        if let Ok(out) = hidden_command("hostname").output() {
            if out.status.success() {
                let trimmed = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !trimmed.is_empty() {
                    return trimmed;
                }
            }
        }
    }

    "unknown".to_string()
}

fn detect_os_version() -> String {
    #[cfg(target_os = "macos")]
    {
        for bin in ["/usr/bin/sw_vers", "sw_vers"] {
            if let Ok(out) = hidden_command(bin).arg("-productVersion").output() {
                if out.status.success() {
                    let v = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    if !v.is_empty() {
                        return format!("macOS {v}");
                    }
                }
            }
        }
        "macOS".to_string()
    }

    #[cfg(target_os = "windows")]
    {
        if let Ok(out) = hidden_command("cmd").args(["/C", "ver"]).output() {
            if out.status.success() {
                let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !raw.is_empty() {
                    return raw;
                }
            }
        }
        "Windows".to_string()
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        if let Ok(out) = hidden_command("uname").arg("-r").output() {
            if out.status.success() {
                let v = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !v.is_empty() {
                    return format!("Linux {v}");
                }
            }
        }
        "Linux".to_string()
    }
}

/// Fallback coverage check used only under `--features adapter-test-double` before Lane D lands.
#[cfg(feature = "adapter-test-double")]
pub fn detect_claude_hooks_installed() -> bool {
    let home = user_home_dir();
    let Some(home) = home else {
        return false;
    };
    let settings = home.join(".claude").join("settings.json");
    match fs::read_to_string(settings) {
        Ok(text) => text.contains("aoc") && text.contains("emit"),
        Err(_) => false,
    }
}

pub fn grok_home() -> Option<PathBuf> {
    env::var_os("GROK_HOME").filter(|p| !p.is_empty()).map(PathBuf::from)
        .or_else(|| user_home_dir().map(|home| home.join(".grok")))
}

pub fn user_home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if let Ok(profile) = env::var("USERPROFILE") {
            if !profile.trim().is_empty() {
                return Some(PathBuf::from(profile));
            }
        }
    }
    if let Ok(home) = env::var("HOME") {
        if !home.trim().is_empty() {
            return Some(PathBuf::from(home));
        }
    }
    None
}
