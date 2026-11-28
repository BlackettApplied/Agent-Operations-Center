//! Host resource metrics collection for telemetry snapshots (`sysinfo`).
//!
//! Collects:
//! - CPU usage percentage (across all cores, clamped to 0..=100)
//! - RAM used / total (MiB)
//! - Free disk space on the volume containing `data_dir` (MiB)

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use aoc_protocol::wire::HostMetrics;
use sysinfo::{CpuRefreshKind, Disks, MemoryRefreshKind, RefreshKind, System};

const BYTES_PER_MIB: u64 = 1024 * 1024;

/// Stateful collector kept alive across snapshot intervals so CPU usage deltas are accurate.
pub struct MetricsCollector {
    sys: System,
    disks: Disks,
    data_dir: PathBuf,
    primed_at: Instant,
}

impl MetricsCollector {
    pub fn new(data_dir: &Path) -> Self {
        let specifics = RefreshKind::nothing()
            .with_cpu(CpuRefreshKind::nothing().with_cpu_usage())
            .with_memory(MemoryRefreshKind::nothing().with_ram());
        let sys = System::new_with_specifics(specifics);
        let disks = Disks::new_with_refreshed_list();
        Self {
            sys,
            disks,
            data_dir: data_dir.to_path_buf(),
            primed_at: Instant::now(),
        }
    }

    /// Ensure at least `MINIMUM_CPU_UPDATE_INTERVAL` (~200ms) has elapsed since initial prime
    /// so the very first snapshot reports a real CPU percentage instead of 0%.
    pub fn remaining_prime_delay(&self) -> Option<Duration> {
        let min_interval = sysinfo::MINIMUM_CPU_UPDATE_INTERVAL.max(Duration::from_millis(220));
        min_interval.checked_sub(self.primed_at.elapsed())
    }

    pub fn sample(&mut self) -> HostMetrics {
        self.sys.refresh_cpu_usage();
        self.sys.refresh_memory();
        self.disks.refresh(true);

        let raw_cpu = self.sys.global_cpu_usage();
        let cpu_pct = if raw_cpu.is_finite() {
            raw_cpu.clamp(0.0, 100.0)
        } else {
            0.0
        };

        let mem_total_mb = self.sys.total_memory() / BYTES_PER_MIB;
        let mem_used_mb = self.sys.used_memory() / BYTES_PER_MIB;
        let disk_free_mb = free_disk_mb_for_path(&self.disks, &self.data_dir);

        HostMetrics {
            cpu_pct,
            mem_used_mb,
            mem_total_mb,
            disk_free_mb,
        }
    }
}

fn free_disk_mb_for_path(disks: &Disks, data_dir: &Path) -> u64 {
    let target = resolve_existing_canonical(data_dir);

    #[cfg(windows)]
    {
        let target_norm = normalize_windows_path(&target);
        let mut best: Option<(usize, u64)> = None;

        for disk in disks.list() {
            let mount_norm = normalize_windows_path(disk.mount_point());
            if mount_norm.is_empty() {
                continue;
            }
            if windows_path_starts_with(&target_norm, &mount_norm) {
                let len = mount_norm.len();
                let avail_mb = disk.available_space() / BYTES_PER_MIB;
                if best.map(|(best_len, _)| len > best_len).unwrap_or(true) {
                    best = Some((len, avail_mb));
                }
            }
        }

        if let Some((_, mb)) = best {
            return mb;
        }
    }

    #[cfg(not(windows))]
    {
        let mut best: Option<(usize, u64)> = None;
        for disk in disks.list() {
            let mount = disk.mount_point();
            if target.starts_with(mount) {
                let len = mount.as_os_str().len();
                let avail_mb = disk.available_space() / BYTES_PER_MIB;
                if best.map(|(best_len, _)| len > best_len).unwrap_or(true) {
                    best = Some((len, avail_mb));
                }
            }
        }
        if let Some((_, mb)) = best {
            return mb;
        }
    }

    // Fallback: pick the root volume or first disk if no mount point matched.
    disks
        .list()
        .first()
        .map(|d| d.available_space() / BYTES_PER_MIB)
        .unwrap_or(0)
}

fn resolve_existing_canonical(path: &Path) -> PathBuf {
    let mut cur = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };

    loop {
        if cur.exists() {
            return fs::canonicalize(&cur).unwrap_or(cur);
        }
        match cur.parent() {
            Some(parent) if parent != cur => cur = parent.to_path_buf(),
            _ => return cur,
        }
    }
}

#[cfg(windows)]
fn normalize_windows_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let stripped = raw
        .strip_prefix(r"\\?\UNC\")
        .map(|rest| format!(r"\\{rest}"))
        .or_else(|| raw.strip_prefix(r"\\?\").map(str::to_string))
        .unwrap_or_else(|| raw.into_owned());
    stripped.replace('/', "\\").to_ascii_lowercase()
}

#[cfg(windows)]
fn windows_path_starts_with(target: &str, mount: &str) -> bool {
    if !target.starts_with(mount) {
        return false;
    }
    if target.len() == mount.len() || mount.ends_with('\\') {
        return true;
    }
    target.as_bytes().get(mount.len()) == Some(&b'\\')
}
