//! Host resource metrics collection for telemetry snapshots (`sysinfo` + optional NVML).
//!
//! Collects:
//! - CPU usage percentage (across all cores, clamped to 0..=100) and busiest single logical core
//! - RAM and swap (pagefile on Windows) used / total (MiB)
//! - Free disk space on the volume containing `data_dir` (MiB), and on every fixed drive
//! - Primary NVIDIA GPU utilization, VRAM used / total (MiB), and device name via NVML (non-macOS)

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use aoc_protocol::wire::{DiskSpace, HostMetrics};
use sysinfo::{CpuRefreshKind, Disks, MemoryRefreshKind, RefreshKind, System};

const BYTES_PER_MIB: u64 = 1024 * 1024;

/// Stateful collector kept alive across snapshot intervals so CPU usage deltas and NVML handles
/// are reused without re-initializing on every tick.
pub struct MetricsCollector {
    sys: System,
    disks: Disks,
    data_dir: PathBuf,
    primed_at: Instant,
    gpu: GpuCollector,
}

impl MetricsCollector {
    pub fn new(data_dir: &Path) -> Self {
        let specifics = RefreshKind::nothing()
            .with_cpu(CpuRefreshKind::nothing().with_cpu_usage())
            .with_memory(MemoryRefreshKind::nothing().with_ram().with_swap());
        let sys = System::new_with_specifics(specifics);
        let disks = Disks::new_with_refreshed_list();
        Self {
            sys,
            disks,
            data_dir: data_dir.to_path_buf(),
            primed_at: Instant::now(),
            gpu: GpuCollector::new(),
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
        self.sys
            .refresh_memory_specifics(MemoryRefreshKind::nothing().with_ram().with_swap());
        self.disks.refresh(true);

        let raw_cpu = self.sys.global_cpu_usage();
        let cpu_pct = if raw_cpu.is_finite() {
            raw_cpu.clamp(0.0, 100.0)
        } else {
            0.0
        };

        let core_max_pct = self
            .sys
            .cpus()
            .iter()
            .map(|cpu| cpu.cpu_usage())
            .filter(|u| u.is_finite())
            .map(|u| u.clamp(0.0, 100.0))
            .reduce(f32::max);

        let mem_total_mb = self.sys.total_memory() / BYTES_PER_MIB;
        let mem_used_mb = self.sys.used_memory() / BYTES_PER_MIB;
        // On Windows sysinfo derives "swap" from the commit charge, not pagefile use, so it
        // would mislead; leave it out there until we read the pagefile counters directly.
        let (swap_used_mb, swap_total_mb) = if cfg!(windows) {
            (None, None)
        } else {
            (
                Some(self.sys.used_swap() / BYTES_PER_MIB),
                Some(self.sys.total_swap() / BYTES_PER_MIB),
            )
        };
        let disk_free_mb = free_disk_mb_for_path(&self.disks, &self.data_dir);
        let gpu = self.gpu.sample();

        HostMetrics {
            cpu_pct,
            mem_used_mb,
            mem_total_mb,
            disk_free_mb,
            core_max_pct,
            swap_used_mb,
            swap_total_mb,
            gpu_pct: gpu.gpu_pct,
            vram_used_mb: gpu.vram_used_mb,
            vram_total_mb: gpu.vram_total_mb,
            gpu_name: gpu.gpu_name,
            disks: Some(fixed_disks(&self.disks)),
        }
    }
}

#[derive(Default)]
struct GpuSample {
    gpu_pct: Option<f32>,
    vram_used_mb: Option<u64>,
    vram_total_mb: Option<u64>,
    gpu_name: Option<String>,
}

#[cfg(target_os = "macos")]
struct GpuCollector;

#[cfg(target_os = "macos")]
impl GpuCollector {
    fn new() -> Self {
        Self
    }

    fn sample(&mut self) -> GpuSample {
        GpuSample::default()
    }
}

#[cfg(not(target_os = "macos"))]
mod gpu_nvml {
    use std::time::{Duration, Instant};

    use nvml_wrapper::error::NvmlError;
    use nvml_wrapper::Nvml;

    use super::{GpuSample, BYTES_PER_MIB};

    const NVML_INIT_RETRY_INTERVAL: Duration = Duration::from_secs(10 * 60);

    enum NvmlState {
        Uninitialized,
        Ready(Box<Nvml>),
        FailedAt(Instant),
    }

    #[derive(Default)]
    struct LoggedFailures {
        init: bool,
        device: bool,
        utilization: bool,
        memory: bool,
        name: bool,
    }

    /// Load NVML without relying on the service's PATH: the default name first, then the
    /// driver's install locations (DCH drivers put it in System32; older "standard" drivers
    /// in Program Files\NVIDIA Corporation\NVSMI).
    fn init_nvml() -> Result<Nvml, NvmlError> {
        let first = Nvml::init();
        #[cfg(windows)]
        {
            if first.is_ok() {
                return first;
            }
            let mut candidates = Vec::new();
            if let Some(root) = std::env::var_os("SystemRoot") {
                candidates.push(std::path::PathBuf::from(root).join("System32").join("nvml.dll"));
            }
            if let Some(pf) = std::env::var_os("ProgramW6432").or_else(|| std::env::var_os("ProgramFiles")) {
                candidates.push(
                    std::path::PathBuf::from(pf)
                        .join("NVIDIA Corporation")
                        .join("NVSMI")
                        .join("nvml.dll"),
                );
            }
            for path in candidates.iter().filter(|p| p.is_file()) {
                if let Ok(nvml) = Nvml::builder().lib_path(path.as_os_str()).init() {
                    return Ok(nvml);
                }
            }
        }
        first
    }

    /// Errors after which the NVML handle is no longer usable (driver reset, sleep/resume).
    fn needs_reinit(err: &NvmlError) -> bool {
        matches!(
            err,
            NvmlError::GpuLost
                | NvmlError::ResetRequired
                | NvmlError::DriverNotLoaded
                | NvmlError::Uninitialized
                | NvmlError::LibRmVersionMismatch
        )
    }

    pub(super) struct GpuCollector {
        state: NvmlState,
        logged: LoggedFailures,
    }

    impl GpuCollector {
        pub(super) fn new() -> Self {
            Self {
                state: NvmlState::Uninitialized,
                logged: LoggedFailures::default(),
            }
        }

        fn ensure_ready(&mut self) -> bool {
            match self.state {
                NvmlState::Ready(_) => true,
                NvmlState::FailedAt(at) if at.elapsed() < NVML_INIT_RETRY_INTERVAL => false,
                NvmlState::Uninitialized | NvmlState::FailedAt(_) => match init_nvml() {
                    Ok(nvml) => {
                        tracing::debug!("initialized NVML for GPU metrics");
                        self.state = NvmlState::Ready(Box::new(nvml));
                        true
                    }
                    Err(err) => {
                        if !self.logged.init {
                            self.logged.init = true;
                            tracing::debug!(error = %err, "NVML unavailable; GPU metrics disabled");
                        }
                        self.state = NvmlState::FailedAt(Instant::now());
                        false
                    }
                },
            }
        }

        pub(super) fn sample(&mut self) -> GpuSample {
            if !self.ensure_ready() {
                return GpuSample::default();
            }

            let mut reset_nvml = false;
            let sample = {
                let NvmlState::Ready(ref nvml) = self.state else {
                    return GpuSample::default();
                };

                match nvml.device_by_index(0) {
                    Ok(device) => {
                        let gpu_pct = match device.utilization_rates() {
                            Ok(util) => Some((util.gpu as f32).clamp(0.0, 100.0)),
                            Err(err) => {
                                reset_nvml |= needs_reinit(&err);
                                if !self.logged.utilization {
                                    self.logged.utilization = true;
                                    tracing::warn!(error = %err, "NVML utilization_rates failed");
                                }
                                None
                            }
                        };

                        let (vram_used_mb, vram_total_mb) = match device.memory_info() {
                            Ok(mem) => (
                                Some(mem.used / BYTES_PER_MIB),
                                Some(mem.total / BYTES_PER_MIB),
                            ),
                            Err(err) => {
                                reset_nvml |= needs_reinit(&err);
                                if !self.logged.memory {
                                    self.logged.memory = true;
                                    tracing::warn!(error = %err, "NVML memory_info failed");
                                }
                                (None, None)
                            }
                        };

                        let gpu_name = match device.name() {
                            Ok(name) => {
                                let trimmed = name.trim();
                                if trimmed.is_empty() {
                                    None
                                } else {
                                    Some(trimmed.to_string())
                                }
                            }
                            Err(err) => {
                                reset_nvml |= needs_reinit(&err);
                                if !self.logged.name {
                                    self.logged.name = true;
                                    tracing::warn!(error = %err, "NVML device name failed");
                                }
                                None
                            }
                        };

                        GpuSample {
                            gpu_pct,
                            vram_used_mb,
                            vram_total_mb,
                            gpu_name,
                        }
                    }
                    Err(err) => {
                        if !self.logged.device {
                            self.logged.device = true;
                            if matches!(err, NvmlError::NotFound) {
                                tracing::debug!(error = %err, "no NVIDIA GPU found at index 0");
                            } else {
                                tracing::warn!(error = %err, "NVML device_by_index(0) failed");
                            }
                        }
                        reset_nvml = needs_reinit(&err);
                        GpuSample::default()
                    }
                }
            };

            if reset_nvml {
                self.state = NvmlState::FailedAt(Instant::now());
            }

            sample
        }
    }
}

#[cfg(not(target_os = "macos"))]
use gpu_nvml::GpuCollector;

/// Smaller volumes are recovery and boot partitions, not somewhere agents work.
const MIN_DISK_BYTES: u64 = 50 * 1000 * 1000 * 1000;
/// Linux file systems on a disk of the machine's own, as opposed to overlays, images and shares.
const LINUX_DISK_FS: &[&str] = &["ext2", "ext3", "ext4", "xfs", "btrfs", "zfs", "f2fs", "bcachefs", "jfs", "ntfs3"];

/// Every fixed drive agents can fill, each once.
fn fixed_disks(disks: &Disks) -> Vec<DiskSpace> {
    let mut found: Vec<_> = disks
        .list()
        .iter()
        // A machine can run from an external drive, so `/` always counts.
        .filter(|d| !d.is_removable() || d.mount_point() == Path::new("/"))
        .filter(|d| d.total_space() >= MIN_DISK_BYTES)
        .filter_map(|d| {
            let mount = d.mount_point().to_str()?;
            let name = if cfg!(windows) {
                // Volumes mounted in a folder have no letter.
                mount.trim_end_matches('\\').to_uppercase()
            } else {
                mount.to_string()
            };
            let ours = if cfg!(windows) {
                name.len() == 2 && name.ends_with(':')
            } else if cfg!(target_os = "macos") {
                !name.starts_with("/System/Volumes/") && !name.starts_with("/Volumes/Recovery")
            } else {
                d.file_system().to_str().is_some_and(|fs| LINUX_DISK_FS.contains(&fs))
            };
            ours.then_some((name, d))
        })
        .collect();
    found.sort_by(|(a, _), (b, _)| (a.len(), a).cmp(&(b.len(), b)));

    let mut out: Vec<DiskSpace> = Vec::new();
    let mut devices: Vec<String> = Vec::new();
    for (name, d) in found {
        let disk = DiskSpace {
            name,
            free_mb: d.available_space() / BYTES_PER_MIB,
            total_mb: d.total_space() / BYTES_PER_MIB,
        };
        let seen = if cfg!(target_os = "macos") {
            // APFS volumes of one container share its space and report the same numbers.
            out.iter().any(|o| o.total_mb == disk.total_mb && o.free_mb.abs_diff(disk.free_mb) < 1024)
        } else if cfg!(windows) {
            false
        } else {
            // One device can be mounted many times; ZFS datasets share their pool.
            let device = d.name().to_string_lossy();
            let device = if d.file_system() == "zfs" { device.split('/').next().unwrap_or_default().into() } else { device.into_owned() };
            let seen = devices.contains(&device);
            devices.push(device);
            seen
        };
        if !seen {
            out.push(disk);
        }
    }
    out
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
