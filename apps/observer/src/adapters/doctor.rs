//! Full `aoc doctor` diagnostic command (M2).
//!
//! Strictly read-only inspection of:
//! 1. Per-provider hooks (`claude_code` and `codex`)
//! 2. Data dir and hook-to-daemon inbox match (BL #9)
//! 3. Server reachability (`GET /api/v1/health`)
//! 4. Clock skew against the server's HTTP `Date` header (fallback: health JSON `serverTime`)
//! 5. Registration state and identity key presence
//! 6. Background service installation and running state (LaunchAgent / Scheduled Task / daemon PID)
//! 7. SQLite `hook_inbox` depth, `outbox` depth, quarantine depth, drops, and per-provider last event

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OpenFlags};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use crate::core::config::{load_config, normalize_server_url, split_server_url};
use crate::core::identity::{key_fingerprint, load_existing_signing_key};
use crate::outbox::schema::{
    META_ENROLLMENT_CODE, META_ENROLLMENT_EXPIRES_AT, META_ENROLLMENT_FINGERPRINT,
    META_ENROLLMENT_STATE, META_INBOX_DROPPED, META_INSTALLATION_ID, META_LAST_EVENT_AT_CLAUDE,
    META_LAST_EVENT_AT_CODEX, META_LAST_EVENT_AT_GROK, META_LAST_SEND_AT, META_LAST_SNAPSHOT_AT, META_MACHINE_ID,
    META_NEXT_SEQ, META_OUTBOX_DROPPED, META_RECONCILED_THROUGH_SEQ, META_REGISTRATION_ID,
    META_STREAM_ID,
};

use super::cli::DoctorArgs;
use super::hooks::{
    absolutize_path, check_claude_hooks_status, check_codex_hooks_status, ProviderHooksStatus,
};
use super::store;

const CLOCK_SKEW_WARN_SECS: f64 = 5.0;
const HEALTH_TIMEOUT_SECS: u64 = 5;

/// Entry point for `aoc doctor`.
pub fn run_doctor(args: DoctorArgs) -> Result<(), String> {
    let data_dir = absolutize_path(&store::resolve_data_dir(args.data_dir));
    let db_path = data_dir.join("aoc.db");
    let key_path = data_dir.join("key");

    let claude_status = check_claude_hooks_status(args.claude_settings.as_deref(), &data_dir);
    let codex_status = check_codex_hooks_status(args.codex_hooks.as_deref(), &data_dir);

    let grok = super::hooks::grok_status(&data_dir);
    let cfg = load_config(&data_dir).unwrap_or_default();
    let effective_server = args
        .server
        .as_deref()
        .or(cfg.server_url.as_deref())
        .and_then(|s| normalize_server_url(s).ok());

    let local_fingerprint = load_existing_signing_key(&data_dir)
        .ok()
        .flatten()
        .map(|k| key_fingerprint(&k.verifying_key()));

    // Single source of truth for service state: lane C's OS-level query.
    let svc = crate::core::service::query_service_status(None, &data_dir);

    println!("AOC Observer Doctor");
    println!("-------------------");

    // 1. Per-provider hooks (read-only)
    print_hooks_line("claude_code hooks", &claude_status);
    print_hooks_line("codex hooks      ", &codex_status);

    if let Some(status) = &grok {
        print_hooks_line("Grok hooks       ", status);
    }

    // 2. Data dir, inbox match (BL #9), and identity key
    println!(
        "data dir          : {} ({})",
        data_dir.display(),
        if data_dir.exists() { "exists" } else { "missing" }
    );
    print_inbox_match_line(&data_dir, &claude_status, &codex_status, grok.as_ref());
    println!(
        "identity key      : {}",
        match (&key_path.exists(), &local_fingerprint) {
            (true, Some(fp)) => format!("present ({fp})"),
            (true, None) => "present (unreadable)".to_string(),
            (false, _) => "missing (run `aoc run` to generate)".to_string(),
        }
    );

    // 3 & 4. Server reachability + Clock skew against HTTP `Date` header
    match effective_server.as_deref() {
        Some(server_url) => {
            let probe = probe_server_health(server_url);
            match probe {
                Ok(res) => {
                    println!(
                        "server            : reachable ({}, HTTP {}, {} ms)",
                        server_url, res.status_code, res.rtt_ms
                    );
                    match res.clock_skew_secs {
                        Some((skew, source)) => {
                            let dir_label = if skew.abs() < 0.5 {
                                "in sync".to_string()
                            } else if skew > 0.0 {
                                format!("+{:.1}s ahead of server", skew)
                            } else {
                                format!("{:.1}s behind server", skew)
                            };
                            let severity = if skew.abs() > CLOCK_SKEW_WARN_SECS {
                                "WARN: >5s skew (signing window is ±60s)"
                            } else {
                                "OK"
                            };
                            println!("clock skew        : {dir_label} [{source}] ({severity})");
                        }
                        None => {
                            println!("clock skew        : unavailable (no Date header or serverTime)");
                        }
                    }
                }
                Err(err) => {
                    println!("server            : UNREACHABLE ({server_url}) — {err}");
                    println!("clock skew        : unknown (server unreachable)");
                }
            }
        }
        None => {
            println!("server            : not configured (run `aoc run --server <URL>`)");
            println!("clock skew        : skipped (no server configured)");
        }
    }

    // 5. Service status (OS state + running daemon check)
    println!(
        "service           : {}",
        if !svc.installed {
            format!("not installed (run `aoc service install`) [{}]", svc.name)
        } else if svc.running {
            format!(
                "installed ({}), running{}",
                svc.name,
                svc.pid.map(|p| format!(" (pid {p})")).unwrap_or_default()
            )
        } else {
            format!("installed ({}), NOT running: {}", svc.name, svc.detail)
        }
    );

    println!("messages          : {}", crate::core::messages::describe(&data_dir));

    // 6 & 7. Registration, outbox, drops, and per-provider last events (read-only SQLite)
    if !db_path.exists() {
        println!("database          : not initialized ({})", db_path.display());
        println!("registration      : not enrolled");
        println!("inbox / outbox    : inbox=0 outbox=0 quarantine=0");
        println!("dropped events    : inbox=0 outbox=0");
        let extra = if grok.is_some() { " Grok=never" } else { "" };
        println!("last events       : claude_code=never codex=never{extra}");
        return Ok(());
    }

    let stats = read_db_stats_readonly(&db_path)?;
    let reg_state = format_registration_state(&stats.meta);
    let inbox_dropped = parse_u64_meta(&stats.meta, META_INBOX_DROPPED);
    let outbox_dropped = parse_u64_meta(&stats.meta, META_OUTBOX_DROPPED);
    let stream_id = get_meta(&stats.meta, META_STREAM_ID).unwrap_or("-");
    let next_seq = get_meta(&stats.meta, META_NEXT_SEQ).unwrap_or("-");
    let reconciled = get_meta(&stats.meta, META_RECONCILED_THROUGH_SEQ).unwrap_or("0");
    let last_send = get_meta(&stats.meta, META_LAST_SEND_AT).unwrap_or("never");
    let last_snap = get_meta(&stats.meta, META_LAST_SNAPSHOT_AT).unwrap_or("never");
    let claude_last = get_meta(&stats.meta, META_LAST_EVENT_AT_CLAUDE).unwrap_or("never");
    let codex_last = get_meta(&stats.meta, META_LAST_EVENT_AT_CODEX).unwrap_or("never");

    let grok_last = get_meta(&stats.meta, META_LAST_EVENT_AT_GROK).unwrap_or("never");
    println!("database          : {}", db_path.display());
    println!("registration      : {reg_state}");
    println!("stream / seq      : {stream_id} (next={next_seq}, reconciled={reconciled})");
    println!(
        "inbox / outbox    : inbox={} outbox={} quarantine={}",
        stats.inbox_depth, stats.outbox_depth, stats.quarantine_depth
    );
    println!("dropped events    : inbox={inbox_dropped} outbox={outbox_dropped}");
    println!("last send / snap  : send={last_send} snapshot={last_snap}");
    let extra = grok.map(|_| format!(" Grok={grok_last}")).unwrap_or_default();
    println!("last events       : claude_code={claude_last} codex={codex_last}{extra}");

    Ok(())
}

fn print_hooks_line(label: &str, status: &ProviderHooksStatus) {
    if let Some(err) = &status.parse_error {
        println!(
            "{label} : ERROR ({err}) [{}]",
            status.settings_path.display()
        );
    } else if !status.settings_exists {
        println!(
            "{label} : not installed (file not found: {})",
            status.settings_path.display()
        );
    } else if status.installed_events == status.total_events {
        let suffix = if status.data_dir_mismatches > 0 {
            " — WARN: data-dir mismatch"
        } else {
            ""
        };
        println!(
            "{label} : installed ({}/{}){} [{}]",
            status.installed_events,
            status.total_events,
            suffix,
            status.settings_path.display()
        );
    } else if status.installed_events == 0 {
        println!(
            "{label} : not installed (0/{}) [{}]",
            status.total_events,
            status.settings_path.display()
        );
    } else {
        println!(
            "{label} : partial ({}/{}; missing: {}) [{}]",
            status.installed_events,
            status.total_events,
            status.missing_events.join(", "),
            status.settings_path.display()
        );
    }
}

fn print_inbox_match_line(
    expected_data_dir: &Path,
    claude: &ProviderHooksStatus,
    codex: &ProviderHooksStatus,
    grok: Option<&ProviderHooksStatus>,
) {
    let mut parts: Vec<String> = Vec::new();
    let mut any_installed = false;
    let mut any_mismatch = false;

    for st in [claude, codex].into_iter().chain(grok) {
        if st.installed_events == 0 {
            continue;
        }
        any_installed = true;
        if st.data_dir_mismatches > 0 {
            any_mismatch = true;
            let targets: Vec<String> = st
                .targeted_data_dirs
                .iter()
                .map(|p| p.display().to_string())
                .collect();
            parts.push(format!(
                "{} MISMATCH (hooks target {}, daemon uses {})",
                st.provider,
                targets.join(", "),
                expected_data_dir.display()
            ));
        } else {
            parts.push(format!("{} OK", st.provider));
        }
    }

    if !any_installed {
        println!("inbox match       : n/a (no AOC hooks installed)");
    } else if any_mismatch {
        println!("inbox match       : WARN — {}", parts.join("; "));
    } else {
        println!("inbox match       : OK ({})", parts.join(", "));
    }
}

fn format_registration_state(meta: &HashMap<String, String>) -> String {
    let state = get_meta(meta, META_ENROLLMENT_STATE);
    let reg_id = get_meta(meta, META_REGISTRATION_ID);
    let machine_id = get_meta(meta, META_MACHINE_ID);
    let install_id = get_meta(meta, META_INSTALLATION_ID);

    match (state, reg_id) {
        (Some("revoked"), _) => "revoked (run `aoc run --re-enroll`)".to_string(),
        (Some("rejected"), _) => "rejected (run `aoc run --re-enroll`)".to_string(),
        (_, Some(rid)) => match machine_id {
            Some(mid) => format!("approved (registration={rid}, machine={mid})"),
            None => format!("approved (registration={rid})"),
        },
        (Some("pending"), None) => {
            let code = get_meta(meta, META_ENROLLMENT_CODE).unwrap_or("-");
            let exp = get_meta(meta, META_ENROLLMENT_EXPIRES_AT).unwrap_or("-");
            let fp = get_meta(meta, META_ENROLLMENT_FINGERPRINT).unwrap_or("-");
            format!("pending approval (code={code}, fp={fp}, expires={exp})")
        }
        (_, None) => match install_id {
            Some(iid) => format!("not approved (installation={iid})"),
            None => "not enrolled".to_string(),
        },
    }
}

fn get_meta<'a>(meta: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    meta.get(key).map(String::as_str).filter(|s| !s.is_empty())
}

fn parse_u64_meta(meta: &HashMap<String, String>, key: &str) -> u64 {
    get_meta(meta, key)
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Server reachability & HTTP Date clock-skew probe
// ---------------------------------------------------------------------------

struct HealthProbeResult {
    status_code: u16,
    rtt_ms: u64,
    /// `(local_minus_server_secs, source_label)`
    clock_skew_secs: Option<(f64, &'static str)>,
}

fn probe_server_health(server_url: &str) -> Result<HealthProbeResult, String> {
    let (origin, base_path) = split_server_url(server_url);
    let url = format!("{origin}{base_path}/api/v1/health");

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("init runtime: {e}"))?;

    rt.block_on(async move {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(HEALTH_TIMEOUT_SECS))
            .timeout(Duration::from_secs(HEALTH_TIMEOUT_SECS))
            .user_agent(format!("aoc-observer/{}", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| format!("build http client: {e}"))?;

        let t0 = SystemTime::now();
        let resp = client
            .get(&url)
            .send()
            .await
            .map_err(|e| format!("GET {url}: {e}"))?;
        let t1 = SystemTime::now();

        let status = resp.status();
        let date_header = resp
            .headers()
            .get(reqwest::header::DATE)
            .and_then(|v| v.to_str().ok())
            .map(String::from);
        let body_text = resp.text().await.unwrap_or_default();

        if !status.is_success() {
            return Err(format!("HTTP {}", status.as_u16()));
        }

        let t0_ms = to_epoch_ms(t0);
        let t1_ms = to_epoch_ms(t1);
        let rtt_ms = t1_ms.saturating_sub(t0_ms) as u64;
        let local_mid_secs = ((t0_ms + t1_ms) as f64) / 2000.0;

        // Prefer HTTP `Date` header per M2.md; fall back to JSON `serverTime` if Date header absent.
        let clock_skew_secs = if let Some(ref date_str) = date_header {
            parse_http_date_epoch_secs(date_str).map(|srv_s| (local_mid_secs - srv_s as f64, "Date header"))
        } else {
            None
        }
        .or_else(|| {
            serde_json::from_str::<serde_json::Value>(&body_text)
                .ok()
                .and_then(|v| v.get("serverTime").and_then(|s| s.as_str()).map(String::from))
                .and_then(|iso| parse_rfc3339_epoch_secs(&iso))
                .map(|srv_s| (local_mid_secs - srv_s, "health serverTime"))
        });

        Ok(HealthProbeResult {
            status_code: status.as_u16(),
            rtt_ms,
            clock_skew_secs,
        })
    })
}

fn to_epoch_ms(t: SystemTime) -> i64 {
    t.duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Parse RFC 7231 IMF-fixdate (e.g. `"Fri, 27 Nov 2026 23:10:00 GMT"`) into Unix epoch seconds.
pub fn parse_http_date_epoch_secs(raw: &str) -> Option<i64> {
    let parts: Vec<&str> = raw.split_whitespace().collect();
    // IMF-fixdate: ["Fri,", "27", "Nov", "2026", "23:10:00", "GMT"]
    if parts.len() < 6 {
        return None;
    }
    let day: u32 = parts[1].parse().ok()?;
    let month: u32 = match parts[2] {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    };
    let year: i64 = parts[3].parse().ok()?;
    let hms: Vec<&str> = parts[4].split(':').collect();
    if hms.len() != 3 {
        return None;
    }
    let hour: i64 = hms[0].parse().ok()?;
    let min: i64 = hms[1].parse().ok()?;
    let sec: i64 = hms[2].parse().ok()?;
    if !(1..=31).contains(&day) || hour > 23 || min > 59 || sec > 60 {
        return None;
    }
    let days = days_from_civil(year, month, day);
    Some(days * 86_400 + hour * 3_600 + min * 60 + sec)
}

/// Minimal RFC3339 UTC parser (`YYYY-MM-DDTHH:MM:SS(.sss)?Z`) returning Unix epoch seconds as f64.
fn parse_rfc3339_epoch_secs(raw: &str) -> Option<f64> {
    let s = raw.trim().strip_suffix('Z')?;
    let (date_part, time_part) = s.split_once('T')?;
    let mut dp = date_part.split('-');
    let year: i64 = dp.next()?.parse().ok()?;
    let month: u32 = dp.next()?.parse().ok()?;
    let day: u32 = dp.next()?.parse().ok()?;

    let (hms_part, frac_part) = match time_part.split_once('.') {
        Some((h, f)) => (h, Some(f)),
        None => (time_part, None),
    };
    let mut tp = hms_part.split(':');
    let hour: i64 = tp.next()?.parse().ok()?;
    let min: i64 = tp.next()?.parse().ok()?;
    let sec: i64 = tp.next()?.parse().ok()?;

    let frac: f64 = match frac_part {
        Some(f) if !f.is_empty() => format!("0.{f}").parse::<f64>().unwrap_or(0.0),
        _ => 0.0,
    };
    let days = days_from_civil(year, month, day);
    Some((days * 86_400 + hour * 3_600 + min * 60 + sec) as f64 + frac)
}

/// Howard Hinnant's civil-from-days inverse: UTC calendar date -> days since 1970-01-01.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400) as u64;
    let m = month as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + (day as u64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

// ---------------------------------------------------------------------------
// Background service & running daemon inspection (read-only OS state)
// ---------------------------------------------------------------------------

struct ServiceProbe {
    installed_name: Option<String>,
    service_loaded: bool,
    running_pids: Vec<u32>,
}

impl ServiceProbe {
    fn summary(&self) -> String {
        let pid_desc = if self.running_pids.is_empty() {
            "not running".to_string()
        } else {
            let pids: Vec<String> = self.running_pids.iter().map(u32::to_string).collect();
            format!("running (pid {})", pids.join(", "))
        };

        match &self.installed_name {
            Some(name) => {
                let loaded_note = if self.service_loaded && self.running_pids.is_empty() {
                    ", loaded"
                } else {
                    ""
                };
                format!("installed ({name}{loaded_note}), {pid_desc}")
            }
            None => {
                if self.running_pids.is_empty() {
                    "not installed, not running".to_string()
                } else {
                    format!("not installed (foreground daemon {pid_desc})")
                }
            }
        }
    }
}

fn probe_service_status() -> ServiceProbe {
    let running_pids = find_running_observer_pids();
    let (installed_name, service_loaded) = probe_os_service_registration();
    ServiceProbe {
        installed_name,
        service_loaded,
        running_pids,
    }
}

fn find_running_observer_pids() -> Vec<u32> {
    let mut sys = System::new();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_cmd(UpdateKind::OnlyIfNotSet),
    );

    let self_pid = std::process::id();
    let mut pids = Vec::new();

    for (pid, proc_info) in sys.processes() {
        let pid_u32 = pid.as_u32();
        if pid_u32 == self_pid {
            continue;
        }
        let name_raw = proc_info.name().to_string_lossy().to_ascii_lowercase();
        let name = name_raw.strip_suffix(".exe").unwrap_or(&name_raw);
        let is_aoc_bin = matches!(name, "aoc" | "aoc-daemon" | "aoc-service" | "aoc-launcher");
        if !is_aoc_bin {
            continue;
        }
        let cmd: Vec<String> = proc_info
            .cmd()
            .iter()
            .map(|a| a.to_string_lossy().to_ascii_lowercase())
            .collect();
        let is_run_cmd = cmd.iter().skip(1).any(|a| a == "run")
            || matches!(name, "aoc-daemon" | "aoc-service" | "aoc-launcher");
        if is_run_cmd {
            pids.push(pid_u32);
        }
    }

    pids.sort_unstable();
    pids
}

#[cfg(target_os = "macos")]
fn probe_os_service_registration() -> (Option<String>, bool) {
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;

    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return (None, false);
    };
    let agents_dir = home.join("Library").join("LaunchAgents");
    let Ok(entries) = fs::read_dir(&agents_dir) else {
        return (None, false);
    };

    let mut found_label: Option<String> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("plist") {
            continue;
        }
        let fname = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !fname.contains("aoc") {
            continue;
        }
        if let Ok(content) = fs::read_to_string(&path) {
            if content.contains("aoc") {
                let label = extract_plist_label(&content).unwrap_or_else(|| {
                    path.file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("aoc")
                        .to_string()
                });
                found_label = Some(label);
                break;
            }
        }
    }

    let Some(label) = found_label else {
        return (None, false);
    };

    let loaded = Command::new("launchctl")
        .arg("list")
        .arg(&label)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);

    (Some(label), loaded)
}

#[cfg(target_os = "macos")]
fn extract_plist_label(plist_xml: &str) -> Option<String> {
    let idx = plist_xml.find("<key>Label</key>")?;
    let after = &plist_xml[idx + "<key>Label</key>".len()..];
    let s_start = after.find("<string>")? + "<string>".len();
    let s_end = after[s_start..].find("</string>")?;
    let val = after[s_start..s_start + s_end].trim();
    if val.is_empty() {
        None
    } else {
        Some(val.to_string())
    }
}

#[cfg(target_os = "windows")]
fn probe_os_service_registration() -> (Option<String>, bool) {
    use std::process::Command;

    // Query user-visible scheduled tasks in CSV form and look for AOC observer task.
    let Ok(out) = Command::new("schtasks")
        .args(["/Query", "/FO", "CSV", "/NH"])
        .output()
    else {
        return (None, false);
    };
    if !out.status.success() {
        return (None, false);
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    for line in stdout.lines() {
        let lower = line.to_ascii_lowercase();
        if !(lower.contains("aoc") && (lower.contains("observer") || lower.contains("\\aoc"))) {
            continue;
        }
        // CSV columns: "TaskName","Next Run Time","Status"
        let cols: Vec<&str> = line
            .split("\",\"")
            .map(|c| c.trim_matches('"'))
            .collect();
        if let Some(name) = cols.first() {
            let status_loaded = cols
                .get(2)
                .map(|s| {
                    let sl = s.to_ascii_lowercase();
                    sl.contains("running") || sl.contains("ready")
                })
                .unwrap_or(false);
            return (Some(name.trim_start_matches('\\').to_string()), status_loaded);
        }
    }
    (None, false)
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn probe_os_service_registration() -> (Option<String>, bool) {
    use std::path::PathBuf;
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return (None, false);
    };
    let unit = home
        .join(".config")
        .join("systemd")
        .join("user")
        .join("aoc-observer.service");
    if unit.exists() {
        (Some("aoc-observer.service".to_string()), false)
    } else {
        (None, false)
    }
}

// ---------------------------------------------------------------------------
// Read-only SQLite stats
// ---------------------------------------------------------------------------

struct DbStats {
    inbox_depth: u64,
    outbox_depth: u64,
    quarantine_depth: u64,
    meta: HashMap<String, String>,
}

fn read_db_stats_readonly(db_path: &Path) -> Result<DbStats, String> {
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("open {} read-only: {e}", db_path.display()))?;
    let _ = conn.busy_timeout(Duration::from_millis(250));

    let inbox_depth: u64 = conn
        .query_row("SELECT COUNT(*) FROM hook_inbox", [], |r| r.get::<_, i64>(0))
        .unwrap_or(0)
        .max(0) as u64;

    let outbox_depth: u64 = conn
        .query_row("SELECT COUNT(*) FROM outbox", [], |r| r.get::<_, i64>(0))
        .unwrap_or(0)
        .max(0) as u64;

    let quarantine_depth: u64 = conn
        .query_row("SELECT COUNT(*) FROM outbox_quarantine", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap_or(0)
        .max(0) as u64;

    let mut meta = HashMap::new();
    if let Ok(mut stmt) = conn.prepare("SELECT k, v FROM meta") {
        if let Ok(rows) = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        }) {
            for r in rows.flatten() {
                meta.insert(r.0, r.1);
            }
        }
    }

    Ok(DbStats {
        inbox_depth,
        outbox_depth,
        quarantine_depth,
        meta,
    })
}
