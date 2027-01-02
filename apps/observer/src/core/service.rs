//! `aoc service install|remove|status`: manage the background logon service for `aoc run`.
//!
//! - macOS: per-user LaunchAgent in `~/Library/LaunchAgents/<label>.plist` with KeepAlive.
//! - Windows: per-user Scheduled Task at logon, checked every minute, launching the windowless
//!   `aocw.exe` binary (`windows_subsystem = "windows"`) so no console window ever appears.
//! - Logs go to `<data_dir>/logs/observer.log` (default `~/.aoc/logs/observer.log`).

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::{Args, Subcommand};

use crate::core::config::{load_config, normalize_server_url, save_config};
use crate::core::identity::ensure_data_dir;
use crate::core::install::{default_bin_dir, display_clean_path};
use crate::core::lock::check_daemon_running;
use crate::core::platform::hidden_command;
use crate::outbox::api::default_data_dir;

pub const DEFAULT_MACOS_LABEL: &str = "com.aoc.observer";
pub const DEFAULT_WINDOWS_TASK_NAME: &str = "AOC Observer";

#[derive(Debug, Args)]
pub struct ServiceArgs {
    #[command(subcommand)]
    pub action: ServiceAction,
}

#[derive(Debug, Subcommand)]
pub enum ServiceAction {
    /// Install and start the background observer service (logon trigger, no console window)
    Install(ServiceInstallArgs),
    /// Stop and remove the background observer service
    Remove(ServiceTargetArgs),
    /// Show whether the background observer service is installed and running
    Status(ServiceTargetArgs),
}

#[derive(Debug, Args)]
pub struct ServiceInstallArgs {
    /// Optional server URL to save into config.toml before starting the service
    #[arg(long)]
    pub server: Option<String>,
    /// Override local data directory (defaults to ~/.aoc or AOC_DATA_DIR)
    #[arg(long)]
    pub data_dir: Option<PathBuf>,
    /// Override service name (macOS LaunchAgent label or Windows Scheduled Task name)
    #[arg(long)]
    pub name: Option<String>,
    /// Override service binary path (defaults to installed ~/.aoc/bin/aoc[w] or current binary)
    #[arg(long)]
    pub bin: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct ServiceTargetArgs {
    /// Override local data directory (defaults to ~/.aoc or AOC_DATA_DIR)
    #[arg(long)]
    pub data_dir: Option<PathBuf>,
    /// Override service name (macOS LaunchAgent label or Windows Scheduled Task name)
    #[arg(long)]
    pub name: Option<String>,
}

/// Structured status returned by [`query_service_status`] (also consumable by `aoc doctor`).
#[derive(Debug, Clone)]
pub struct ServiceStatus {
    pub name: String,
    pub installed: bool,
    pub running: bool,
    pub pid: Option<u32>,
    pub log_path: PathBuf,
    pub detail: String,
}

pub fn default_service_name() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        DEFAULT_MACOS_LABEL
    }
    #[cfg(windows)]
    {
        DEFAULT_WINDOWS_TASK_NAME
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        DEFAULT_MACOS_LABEL
    }
}

pub fn log_file_path(data_dir: &Path) -> PathBuf {
    data_dir.join("logs").join("observer.log")
}

pub fn run_service(args: ServiceArgs) -> Result<(), String> {
    match args.action {
        ServiceAction::Install(install_args) => install_service(install_args),
        ServiceAction::Remove(target) => remove_service(target),
        ServiceAction::Status(target) => print_service_status(target),
    }
}

/// Query OS service manager + local daemon lock state (read-only; safe for `aoc doctor`).
pub fn query_service_status(name_override: Option<&str>, data_dir: &Path) -> ServiceStatus {
    let abs_data_dir = absolutize_or_keep(data_dir);
    let name = name_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| default_service_name().to_string());
    let log_path = log_file_path(&abs_data_dir);

    #[cfg(target_os = "macos")]
    {
        query_macos_launch_agent(&name, &abs_data_dir, log_path)
    }
    #[cfg(windows)]
    {
        query_windows_scheduled_task(&name, &abs_data_dir, log_path)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let lock = check_daemon_running(&abs_data_dir);
        ServiceStatus {
            name,
            installed: false,
            running: lock.running,
            pid: lock.pid,
            log_path,
            detail: "background service management is supported on macOS and Windows".to_string(),
        }
    }
}

fn print_service_status(target: ServiceTargetArgs) -> Result<(), String> {
    let data_dir = target.data_dir.unwrap_or_else(default_data_dir);
    let abs_data_dir = absolutize_or_keep(&data_dir);
    let status = query_service_status(target.name.as_deref(), &abs_data_dir);

    println!("Service name:       {}", status.name);
    println!(
        "Installed:          {}",
        if status.installed { "yes" } else { "no" }
    );
    println!(
        "Running:            {}",
        if status.running { "yes" } else { "no" }
    );
    if let Some(pid) = status.pid {
        println!("PID:                {pid}");
    }
    println!("Data dir:           {}", display_clean_path(&abs_data_dir));
    println!("Log file:           {}", display_clean_path(&status.log_path));
    if !status.detail.is_empty() {
        println!("Detail:             {}", status.detail);
    }
    Ok(())
}

fn install_service(args: ServiceInstallArgs) -> Result<(), String> {
    let data_dir = absolutize_or_keep(&args.data_dir.unwrap_or_else(default_data_dir));
    ensure_data_dir(&data_dir)?;

    let logs_dir = data_dir.join("logs");
    fs::create_dir_all(&logs_dir)
        .map_err(|e| format!("failed to create logs directory {}: {e}", logs_dir.display()))?;

    let mut cfg = load_config(&data_dir)?;
    if let Some(raw_server) = args.server {
        let normalized = normalize_server_url(&raw_server)?;
        if cfg.server_url.as_deref() != Some(normalized.as_str()) {
            cfg.server_url = Some(normalized);
            save_config(&data_dir, &cfg)?;
        }
    }
    if cfg.server_url.is_none() {
        eprintln!(
            "Warning: no server_url is configured in {}/config.toml yet.",
            display_clean_path(&data_dir)
        );
        eprintln!("         Pass `--server <URL>` to `aoc service install` or run `aoc run --server <URL>` first.");
    }

    let name = args
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| default_service_name().to_string());

    #[cfg(target_os = "macos")]
    {
        let bin = resolve_macos_service_bin(args.bin)?;
        install_macos_launch_agent(&name, &bin, &data_dir)
    }

    #[cfg(windows)]
    {
        let bin = resolve_windows_service_bin(args.bin)?;
        install_windows_scheduled_task(&name, &bin, &data_dir)
    }

    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (name, args.bin);
        Err("`aoc service install` is supported on macOS (LaunchAgent) and Windows (Scheduled Task)".to_string())
    }
}

fn remove_service(target: ServiceTargetArgs) -> Result<(), String> {
    let data_dir = absolutize_or_keep(&target.data_dir.unwrap_or_else(default_data_dir));
    let name = target
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| default_service_name().to_string());

    #[cfg(target_os = "macos")]
    {
        remove_macos_launch_agent(&name, &data_dir)
    }

    #[cfg(windows)]
    {
        remove_windows_scheduled_task(&name, &data_dir)
    }

    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (name, data_dir);
        Err("`aoc service remove` is supported on macOS and Windows".to_string())
    }
}

fn absolutize_or_keep(path: &Path) -> PathBuf {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    if abs.exists() {
        let canon = fs::canonicalize(&abs).unwrap_or(abs);
        strip_verbatim_prefix(canon)
    } else {
        abs
    }
}

fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path
    }
}

fn wait_for_daemon_exit(data_dir: &Path, timeout: Duration) -> bool {
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        if !check_daemon_running(data_dir).running {
            return true;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    !check_daemon_running(data_dir).running
}

fn xml_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// macOS LaunchAgent implementation
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
fn resolve_macos_service_bin(explicit: Option<PathBuf>) -> Result<PathBuf, String> {
    if let Some(p) = explicit {
        let abs = absolutize_or_keep(&p);
        if !abs.exists() {
            return Err(format!("specified binary does not exist: {}", abs.display()));
        }
        return Ok(abs);
    }
    if let Ok(bin_dir) = default_bin_dir() {
        let installed = bin_dir.join("aoc");
        if installed.exists() {
            return Ok(fs::canonicalize(&installed).unwrap_or(installed));
        }
    }
    let exe = env::current_exe().map_err(|e| format!("failed to resolve current exe: {e}"))?;
    Ok(fs::canonicalize(&exe).unwrap_or(exe))
}

#[cfg(target_os = "macos")]
fn macos_plist_path(label: &str) -> Result<PathBuf, String> {
    let home = crate::core::platform::user_home_dir()
        .ok_or_else(|| "could not determine HOME directory".to_string())?;
    Ok(home
        .join("Library")
        .join("LaunchAgents")
        .join(format!("{label}.plist")))
}

#[cfg(target_os = "macos")]
fn macos_uid() -> Result<String, String> {
    let out = hidden_command("/usr/bin/id")
        .arg("-u")
        .output()
        .map_err(|e| format!("failed to invoke `id -u`: {e}"))?;
    if !out.status.success() {
        return Err("`id -u` failed".to_string());
    }
    let uid = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if uid.is_empty() {
        return Err("`id -u` returned empty uid".to_string());
    }
    Ok(uid)
}

#[cfg(target_os = "macos")]
fn render_launchd_plist(label: &str, bin: &Path, data_dir: &Path, log_path: &Path) -> String {
    let home_str = crate::core::platform::user_home_dir()
        .map(|h| h.to_string_lossy().into_owned())
        .unwrap_or_default();
    let path_env = if home_str.is_empty() {
        "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin".to_string()
    } else {
        format!(
            "{home_str}/.local/bin:{home_str}/.aoc/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
        )
    };

    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{label}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{bin}</string>
    <string>run</string>
    <string>--data-dir</string>
    <string>{data_dir}</string>
  </array>
  <key>WorkingDirectory</key>
  <string>{data_dir}</string>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <dict>
    <key>SuccessfulExit</key>
    <false/>
  </dict>
  <key>ThrottleInterval</key>
  <integer>10</integer>
  <key>ProcessType</key>
  <string>Interactive</string>
  <key>StandardOutPath</key>
  <string>{log_path}</string>
  <key>StandardErrorPath</key>
  <string>{log_path}</string>
  <key>EnvironmentVariables</key>
  <dict>
    <key>PATH</key>
    <string>{path_env}</string>{grok_home}
  </dict>
</dict>
</plist>
"#,
        label = xml_escape(label),
        bin = xml_escape(&bin.to_string_lossy()),
        data_dir = xml_escape(&data_dir.to_string_lossy()),
        log_path = xml_escape(&log_path.to_string_lossy()),
        path_env = xml_escape(&path_env),
        grok_home = std::env::var("GROK_HOME").ok()
            .filter(|p| Path::new(p).is_absolute())
            .map(|p| format!("\n    <key>GROK_HOME</key>\n    <string>{}</string>", xml_escape(&p)))
            .unwrap_or_default(),
    )
}

#[cfg(target_os = "macos")]
fn install_macos_launch_agent(label: &str, bin: &Path, data_dir: &Path) -> Result<(), String> {
    let plist_path = macos_plist_path(label)?;
    if let Some(parent) = plist_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
    }

    let log_path = log_file_path(data_dir);
    let uid = macos_uid()?;
    let gui_target = format!("gui/{uid}/{label}");
    let user_target = format!("user/{uid}/{label}");

    // Unload any previously installed instance before rewriting the plist.
    let _ = hidden_command("/bin/launchctl")
        .args(["bootout", &gui_target])
        .output();
    let _ = hidden_command("/bin/launchctl")
        .args(["bootout", &user_target])
        .output();
    wait_for_daemon_exit(data_dir, Duration::from_secs(3));

    let plist_xml = render_launchd_plist(label, bin, data_dir, &log_path);
    fs::write(&plist_path, plist_xml.as_bytes())
        .map_err(|e| format!("failed to write {}: {e}", plist_path.display()))?;

    let gui_domain = format!("gui/{uid}");
    let bootstrap = hidden_command("/bin/launchctl")
        .args(["bootstrap", &gui_domain])
        .arg(&plist_path)
        .output()
        .map_err(|e| format!("failed to invoke launchctl bootstrap: {e}"))?;

    let active_domain = if bootstrap.status.success() {
        gui_domain
    } else {
        // Fallback for headless SSH sessions without an active Aqua GUI login session.
        let user_domain = format!("user/{uid}");
        let fallback = hidden_command("/bin/launchctl")
            .args(["bootstrap", &user_domain])
            .arg(&plist_path)
            .output()
            .map_err(|e| format!("failed to invoke launchctl bootstrap fallback: {e}"))?;
        if fallback.status.success() {
            user_domain
        } else {
            let err_gui = String::from_utf8_lossy(&bootstrap.stderr).trim().to_string();
            let err_user = String::from_utf8_lossy(&fallback.stderr).trim().to_string();
            return Err(format!(
                "launchctl bootstrap failed (gui: {err_gui}; user: {err_user})"
            ));
        }
    };

    // Wait briefly so the initial status reflects the spawned process.
    std::thread::sleep(Duration::from_millis(400));
    let status = query_macos_launch_agent(label, data_dir, log_path.clone());

    println!("Installed macOS LaunchAgent '{label}' ({active_domain})");
    println!("Plist:              {}", plist_path.display());
    println!("Binary:             {}", bin.display());
    println!("Data dir:           {}", data_dir.display());
    println!("Log file:           {}", log_path.display());
    println!(
        "Running:            {}{}",
        if status.running { "yes" } else { "starting / check logs" },
        status
            .pid
            .map(|p| format!(" (pid {p})"))
            .unwrap_or_default()
    );
    Ok(())
}

#[cfg(target_os = "macos")]
fn remove_macos_launch_agent(label: &str, data_dir: &Path) -> Result<(), String> {
    let plist_path = macos_plist_path(label)?;
    let uid = macos_uid()?;

    let gui_target = format!("gui/{uid}/{label}");
    let user_target = format!("user/{uid}/{label}");

    let out_gui = hidden_command("/bin/launchctl")
        .args(["bootout", &gui_target])
        .output();
    let out_user = hidden_command("/bin/launchctl")
        .args(["bootout", &user_target])
        .output();

    let unloaded = out_gui.map(|o| o.status.success()).unwrap_or(false)
        || out_user.map(|o| o.status.success()).unwrap_or(false);
    if unloaded {
        wait_for_daemon_exit(data_dir, Duration::from_secs(3));
    }

    let removed_file = if plist_path.exists() {
        fs::remove_file(&plist_path)
            .map_err(|e| format!("failed to remove {}: {e}", plist_path.display()))?;
        true
    } else {
        false
    };

    if unloaded || removed_file {
        println!(
            "Removed macOS LaunchAgent '{label}' (unloaded: {}, plist removed: {})",
            if unloaded { "yes" } else { "was not loaded" },
            if removed_file { "yes" } else { "not present" }
        );
    } else {
        println!("macOS LaunchAgent '{label}' is not installed; nothing to remove.");
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn query_macos_launch_agent(label: &str, data_dir: &Path, log_path: PathBuf) -> ServiceStatus {
    let plist_path = macos_plist_path(label).ok();
    let installed = plist_path.as_ref().map(|p| p.exists()).unwrap_or(false);

    let mut launchd_running = false;
    let mut launchd_pid: Option<u32> = None;
    let mut domain_found: Option<String> = None;

    if let Ok(uid) = macos_uid() {
        for domain in [format!("gui/{uid}"), format!("user/{uid}")] {
            let target = format!("{domain}/{label}");
            if let Ok(out) = hidden_command("/bin/launchctl")
                .args(["print", &target])
                .output()
            {
                if out.status.success() {
                    let stdout = String::from_utf8_lossy(&out.stdout);
                    domain_found = Some(domain);
                    for line in stdout.lines() {
                        let trimmed = line.trim();
                        if let Some(rest) = trimmed.strip_prefix("pid = ") {
                            if let Ok(p) = rest.trim().parse::<u32>() {
                                launchd_pid = Some(p);
                            }
                        } else if let Some(rest) = trimmed.strip_prefix("state = ") {
                            if rest.trim() == "running" {
                                launchd_running = true;
                            }
                        }
                    }
                    break;
                }
            }
        }
    }

    let lock = check_daemon_running(data_dir);
    let running = launchd_running || launchd_pid.is_some() || lock.running;
    let pid = launchd_pid.or(lock.pid);

    let detail = match (installed, domain_found) {
        (true, Some(dom)) => format!(
            "launchd loaded in {dom} ({})",
            plist_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default()
        ),
        (true, None) => format!(
            "plist present at {} (not currently loaded)",
            plist_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default()
        ),
        (false, Some(dom)) => format!("loaded in {dom} without plist file"),
        (false, None) => "not installed".to_string(),
    };

    ServiceStatus {
        name: label.to_string(),
        installed,
        running,
        pid,
        log_path,
        detail,
    }
}

// ---------------------------------------------------------------------------
// Windows Scheduled Task implementation (using windowless `aocw.exe`)
// ---------------------------------------------------------------------------

#[cfg(windows)]
fn resolve_windows_service_bin(explicit: Option<PathBuf>) -> Result<PathBuf, String> {
    if let Some(p) = explicit {
        let abs = absolutize_or_keep(&p);
        if !abs.exists() {
            return Err(format!("specified binary does not exist: {}", abs.display()));
        }
        return Ok(abs);
    }

    if let Ok(bin_dir) = default_bin_dir() {
        let installed = bin_dir.join("aocw.exe");
        if installed.exists() {
            return Ok(strip_verbatim_prefix(
                fs::canonicalize(&installed).unwrap_or(installed),
            ));
        }
    }

    let exe = env::current_exe().map_err(|e| format!("failed to resolve current exe: {e}"))?;
    let exe = strip_verbatim_prefix(fs::canonicalize(&exe).unwrap_or(exe));
    if let Some(parent) = exe.parent() {
        let sibling = parent.join("aocw.exe");
        if sibling.exists() {
            return Ok(sibling);
        }
    }

    Err(format!(
        "windowless launcher `aocw.exe` not found in ~/.aoc/bin or next to {}. Build `aocw` (`cargo build --release -p aoc-observer`) and run `aoc install` (or pass `--bin <path-to-aocw.exe>`).",
        display_clean_path(&exe)
    ))
}

#[cfg(windows)]
fn windows_current_user() -> Result<String, String> {
    if let Ok(out) = hidden_command("whoami").output() {
        if out.status.success() {
            let user = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !user.is_empty() {
                return Ok(user);
            }
        }
    }
    env::var("USERNAME")
        .map(|u| u.trim().to_string())
        .ok()
        .filter(|u| !u.is_empty())
        .ok_or_else(|| "failed to determine current Windows user via whoami/USERNAME".to_string())
}

/// The time trigger brings the observer back if it dies: Task Scheduler's own
/// `RestartOnFailure` ignores a process that was killed. `IgnoreNew` makes it a no-op while
/// the observer runs.
#[cfg(windows)]
fn render_windows_task_xml(user_id: &str, bin: &Path, data_dir: &Path, log_path: &Path) -> String {
    let bin_str = display_clean_path(bin);
    let data_dir_str = display_clean_path(data_dir);
    let log_str = display_clean_path(log_path);
    let args = format!("run --data-dir \"{data_dir_str}\" --log-file \"{log_str}\"");

    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Agent Operations Center observer daemon (outbound-only, windowless)</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{user_id}</UserId>
    </LogonTrigger>
    <TimeTrigger>
      <Repetition>
        <Interval>PT1M</Interval>
      </Repetition>
      <StartBoundary>2020-01-01T00:00:00</StartBoundary>
      <Enabled>true</Enabled>
    </TimeTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user_id}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>true</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>4</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{command}</Command>
      <Arguments>{arguments}</Arguments>
      <WorkingDirectory>{workdir}</WorkingDirectory>
    </Exec>
  </Actions>
</Task>
"#,
        user_id = xml_escape(user_id),
        command = xml_escape(&bin_str),
        arguments = xml_escape(&args),
        workdir = xml_escape(&data_dir_str),
    )
}

#[cfg(windows)]
fn encode_utf16le_with_bom(s: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(2 + s.len() * 2);
    bytes.push(0xFF);
    bytes.push(0xFE);
    for unit in s.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes
}

#[cfg(windows)]
fn install_windows_scheduled_task(
    task_name: &str,
    bin: &Path,
    data_dir: &Path,
) -> Result<(), String> {
    let user_id = windows_current_user()?;
    let log_path = log_file_path(data_dir);
    let xml = render_windows_task_xml(&user_id, bin, data_dir, &log_path);

    let xml_path = data_dir.join(format!("service-task-{}.xml", std::process::id()));
    fs::write(&xml_path, encode_utf16le_with_bom(&xml))
        .map_err(|e| format!("failed to write task XML {}: {e}", xml_path.display()))?;

    // Best-effort stop any existing running instance of this task before replacing it.
    let _ = stop_windows_task_and_wait(task_name, data_dir);

    let create_out = hidden_command("schtasks")
        .args(["/Create", "/TN", task_name, "/XML"])
        .arg(&xml_path)
        .arg("/F")
        .output();
    let _ = fs::remove_file(&xml_path);

    let create_out = create_out.map_err(|e| format!("failed to invoke schtasks /Create: {e}"))?;
    if !create_out.status.success() {
        let stderr = String::from_utf8_lossy(&create_out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&create_out.stdout).trim().to_string();
        return Err(format!(
            "schtasks /Create failed for '{task_name}': {} {}",
            stderr, stdout
        ));
    }

    // Start the task immediately so the observer comes online right away.
    let run_out = hidden_command("schtasks")
        .args(["/Run", "/TN", task_name])
        .output()
        .map_err(|e| format!("failed to invoke schtasks /Run: {e}"))?;
    if !run_out.status.success() {
        let stderr = String::from_utf8_lossy(&run_out.stderr).trim().to_string();
        eprintln!(
            "Warning: task '{task_name}' installed, but `schtasks /Run` returned: {stderr}"
        );
    }

    std::thread::sleep(Duration::from_millis(600));
    let status = query_windows_scheduled_task(task_name, data_dir, log_path.clone());

    println!("Installed Windows Scheduled Task '{task_name}' (at logon, restarted within a minute if it stops, windowless)");
    println!("Launcher:           {}", display_clean_path(bin));
    println!("Data dir:           {}", display_clean_path(data_dir));
    println!("Log file:           {}", display_clean_path(&log_path));
    println!(
        "Running:            {}{}",
        if status.running { "yes" } else { "starting / check logs" },
        status
            .pid
            .map(|p| format!(" (pid {p})"))
            .unwrap_or_default()
    );
    Ok(())
}

#[cfg(windows)]
fn stop_windows_task_and_wait(task_name: &str, data_dir: &Path) -> bool {
    let end_out = hidden_command("schtasks")
        .args(["/End", "/TN", task_name])
        .output();
    let ended = end_out.map(|o| o.status.success()).unwrap_or(false);
    if !wait_for_daemon_exit(data_dir, Duration::from_secs(3)) {
        // Fallback: if Task Scheduler hasn't finished terminating the windowless daemon yet,
        // terminate the locked daemon PID directly so the lock is released cleanly.
        let lock = check_daemon_running(data_dir);
        if lock.running {
            if let Some(pid) = lock.pid {
                let _ = hidden_command("taskkill")
                    .args(["/PID", &pid.to_string(), "/T", "/F"])
                    .output();
                let _ = wait_for_daemon_exit(data_dir, Duration::from_secs(2));
            }
        }
    }
    ended
}

#[cfg(windows)]
fn remove_windows_scheduled_task(task_name: &str, data_dir: &Path) -> Result<(), String> {
    let query = hidden_command("schtasks")
        .args(["/Query", "/TN", task_name])
        .output()
        .map_err(|e| format!("failed to invoke schtasks /Query: {e}"))?;

    if !query.status.success() {
        println!("Windows Scheduled Task '{task_name}' is not installed; nothing to remove.");
        return Ok(());
    }

    // Or the time trigger could start it again before the task is gone.
    let _ = hidden_command("schtasks")
        .args(["/Change", "/TN", task_name, "/DISABLE"])
        .output();
    let stopped = stop_windows_task_and_wait(task_name, data_dir);

    let del_out = hidden_command("schtasks")
        .args(["/Delete", "/TN", task_name, "/F"])
        .output()
        .map_err(|e| format!("failed to invoke schtasks /Delete: {e}"))?;
    if !del_out.status.success() {
        let stderr = String::from_utf8_lossy(&del_out.stderr).trim().to_string();
        return Err(format!(
            "schtasks /Delete failed for '{task_name}': {stderr}"
        ));
    }

    println!(
        "Removed Windows Scheduled Task '{task_name}' (stopped: {})",
        if stopped { "yes" } else { "was not running" }
    );
    Ok(())
}

#[cfg(windows)]
fn query_windows_scheduled_task(
    task_name: &str,
    data_dir: &Path,
    log_path: PathBuf,
) -> ServiceStatus {
    let lock = check_daemon_running(data_dir);

    let out = match hidden_command("schtasks")
        .args(["/Query", "/TN", task_name, "/FO", "LIST", "/V"])
        .output()
    {
        Ok(o) => o,
        Err(err) => {
            return ServiceStatus {
                name: task_name.to_string(),
                installed: false,
                running: lock.running,
                pid: lock.pid,
                log_path,
                detail: format!("failed to invoke schtasks: {err}"),
            };
        }
    };

    if !out.status.success() {
        return ServiceStatus {
            name: task_name.to_string(),
            installed: false,
            running: lock.running,
            pid: lock.pid,
            log_path,
            detail: "not installed".to_string(),
        };
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut task_status = String::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if let Some((key, val)) = trimmed.split_once(':') {
            if key.trim().eq_ignore_ascii_case("Status") {
                task_status = val.trim().to_string();
                break;
            }
        }
    }

    let task_running = task_status.eq_ignore_ascii_case("Running");
    let running = task_running || lock.running;
    let detail = if task_status.is_empty() {
        "Scheduled Task registered".to_string()
    } else {
        format!("Scheduled Task status: {task_status}")
    };

    ServiceStatus {
        name: task_name.to_string(),
        installed: true,
        running,
        pid: lock.pid,
        log_path,
        detail,
    }
}
