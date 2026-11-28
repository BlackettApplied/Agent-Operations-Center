//! Lightweight cross-platform host inventory and hook-presence detection.

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use aoc_protocol::wire::MinimalInventory;
use aoc_protocol::Os;

pub const OBSERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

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

    if let Ok(out) = Command::new("hostname").output() {
        if out.status.success() {
            let trimmed = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !trimmed.is_empty() {
                return trimmed;
            }
        }
    }

    "unknown".to_string()
}

fn detect_os_version() -> String {
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = Command::new("sw_vers").arg("-productVersion").output() {
            if out.status.success() {
                let v = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !v.is_empty() {
                    return format!("macOS {v}");
                }
            }
        }
        "macOS".to_string()
    }

    #[cfg(target_os = "windows")]
    {
        if let Ok(out) = Command::new("cmd").args(["/C", "ver"]).output() {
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
        if let Ok(out) = Command::new("uname").arg("-r").output() {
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

/// Best-effort M1 coverage placeholder check: looks for an `aoc` hook reference in `~/.claude/settings.json`.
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

fn user_home_dir() -> Option<PathBuf> {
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
