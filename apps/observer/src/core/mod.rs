//! Observer core: identity, config, enrollment, signing, transport, metrics, locking,
//! binary installation, background service management, and status (Lane C).

pub mod accounts;
pub mod config;
pub mod daemon;
pub mod enroll;
pub mod fleet;
pub mod identity;
pub mod install;
pub mod lock;
pub mod log;
pub mod messages;
pub mod metrics;
pub mod platform;
pub mod quota;
pub mod rustdesk;
pub mod service;
pub mod status;
pub mod tokens;

use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::Duration;

use aoc_protocol::ObserverRole;
use clap::Args;

pub use crate::core::install::InstallArgs;
pub use crate::core::service::ServiceArgs;

use crate::core::config::{effective_audience, load_config, normalize_server_url, save_config};
use crate::core::daemon::run_telemetry_loop;
use crate::core::enroll::{ensure_enrolled, EnrollmentOutcome};
use crate::core::identity::{
    db_path, ensure_data_dir, load_or_generate_signing_key, rotate_signing_key,
};
use crate::core::install::run_install;
use crate::core::lock::acquire_daemon_lock;
use crate::core::metrics::MetricsCollector;
use crate::core::service::run_service;
use crate::core::status::print_status;
use crate::outbox::api::default_data_dir;
use crate::outbox::schema::{open_db, META_ENROLLMENT_STATE, META_REGISTRATION_ID};
use crate::outbox::store::{
    clear_and_bind_token_state_server, ensure_installation_id, ensure_stream_id, meta_get, meta_set,
    reset_enrollment_and_stream,
};

const MAX_LOG_FILE_BYTES: u64 = 5 * 1024 * 1024;

#[derive(Debug, Args)]
pub struct RunArgs {
    /// AOC server base URL (persisted to config.toml; omit on subsequent runs)
    #[arg(long)]
    pub server: Option<String>,
    /// Override local data directory (defaults to ~/.aoc or AOC_DATA_DIR)
    #[arg(long)]
    pub data_dir: Option<PathBuf>,
    /// Explicitly clear rejected/revoked enrollment state and request fresh enrollment
    #[arg(long)]
    pub re_enroll: bool,
    /// Optional log file path (used by background services; logs append with startup rotation)
    #[arg(long)]
    pub log_file: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct StatusArgs {
    /// Override local data directory (defaults to ~/.aoc or AOC_DATA_DIR)
    #[arg(long)]
    pub data_dir: Option<PathBuf>,
}

/// Initialize tracing to append to `log_path` (creating parent dirs and rotating once > 5 MiB).
pub fn init_file_logging(log_path: &Path) -> Result<(), String> {
    if let Some(parent) = log_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create log directory {}: {e}", parent.display()))?;
        }
    }

    if let Ok(meta) = fs::metadata(log_path) {
        if meta.len() > MAX_LOG_FILE_BYTES {
            let mut rotated_os = log_path.as_os_str().to_os_string();
            rotated_os.push(".1");
            let rotated = PathBuf::from(rotated_os);
            let _ = fs::remove_file(&rotated);
            let _ = fs::rename(log_path, &rotated);
        }
    }

    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)
        .map_err(|e| format!("failed to open log file {}: {e}", log_path.display()))?;

    crate::core::log::init_file(file);

    Ok(())
}

pub fn run(args: RunArgs) -> Result<(), String> {
    run_as(args, ObserverRole::Machine)
}

fn run_as(args: RunArgs, role: ObserverRole) -> Result<(), String> {
    platform::raise_process_priority();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("failed to start tokio runtime: {e}"))?;
    let result = rt.block_on(run_async(args, role));
    quota::shutdown();
    result
}

pub fn status(args: StatusArgs) -> Result<(), String> {
    let data_dir = args.data_dir.unwrap_or_else(default_data_dir);
    print_status(&data_dir)
}

pub fn install(args: InstallArgs) -> Result<(), String> {
    run_install(args)
}

pub fn service(args: ServiceArgs) -> Result<(), String> {
    run_service(args)
}

async fn run_async(args: RunArgs, role: ObserverRole) -> Result<(), String> {
    let data_dir = args.data_dir.unwrap_or_else(default_data_dir);
    ensure_data_dir(&data_dir)?;

    // Acquire exclusive per-data-dir daemon lock before opening SQLite or contacting the server.
    // Released automatically by the OS kernel on exit or crash.
    let _daemon_lock = acquire_daemon_lock(&data_dir)?;

    let db_file = db_path(&data_dir);
    let conn = open_db(&db_file)
        .map_err(|e| format!("failed to open observer database {}: {e}", db_file.display()))?;

    let prev_state = meta_get(&conn, META_ENROLLMENT_STATE)?;
    // Older registrations have no marker and were always machines. Never reuse their
    // signing key or resume their pending request in collector mode (or vice versa).
    let expected = match role {
        ObserverRole::Machine => "machine",
        ObserverRole::Collector => "collector",
    };
    let saved = meta_get(&conn, "observer_role")?;
    let registered = prev_state.is_some() || meta_get(&conn, META_REGISTRATION_ID)?.is_some();
    if (registered || saved.is_some()) && saved.as_deref().unwrap_or("machine") != expected {
        return Err("use a separate AOC_DATA_DIR for the account collector".into());
    }
    meta_set(&conn, "observer_role", expected)?;

    // Start priming host metrics immediately so CPU deltas are ready by the first snapshot.
    let metrics = (role == ObserverRole::Machine).then(|| MetricsCollector::new(&data_dir));

    let mut cfg = load_config(&data_dir)?;
    if role == ObserverRole::Collector {
        if let Ok(audience) = std::env::var("AOC_AUDIENCE") {
            cfg.audience = Some(audience);
        }
        cfg.rustdesk_id = None;
    }
    let previous_server = cfg.server_url.clone();

    let server_url = match args.server {
        Some(raw) => {
            let normalized = normalize_server_url(&raw)?;
            if cfg.server_url.as_deref() != Some(normalized.as_str()) {
                cfg.server_url = Some(normalized.clone());
                save_config(&data_dir, &cfg)?;
                tracing::info!(server_url = %normalized, "saved server_url to config.toml");
            }
            normalized
        }
        None => match cfg.server_url.as_deref() {
            Some(saved) => normalize_server_url(saved)?,
            None => {
                return Err(
                    "no server URL configured. Supply `--server <URL>` on first start"
                        .to_string(),
                );
            }
        },
    };

    let switched_server = previous_server
        .as_deref()
        .map(|prev| prev.trim_end_matches('/') != server_url.as_str())
        .unwrap_or(false);

    // The config may already point at the new server (e.g. `aoc service install --server`
    // saved it before the daemon started), so also compare against the server that issued
    // the current registration.
    let registered_server = meta_get(&conn, crate::outbox::schema::META_REGISTERED_SERVER)?;
    let switched_server = switched_server
        || registered_server
            .as_deref()
            .map(|reg| reg.trim_end_matches('/') != server_url.as_str())
            .unwrap_or(false);

    let signing_key = if args.re_enroll && prev_state.as_deref() == Some("revoked") {
        // Spec §5.6: replacing a revoked registration requires a fresh keypair.
        reset_enrollment_and_stream(&conn)?;
        if switched_server {
            clear_and_bind_token_state_server(&conn, &server_url)?;
        }
        rotate_signing_key(&data_dir)?
    } else if args.re_enroll || switched_server {
        if switched_server {
            tracing::info!(
                previous = ?previous_server,
                current = %server_url,
                "server URL changed; resetting registration for explicit re-enrollment"
            );
        }
        reset_enrollment_and_stream(&conn)?;
        if switched_server {
            clear_and_bind_token_state_server(&conn, &server_url)?;
        }
        load_or_generate_signing_key(&data_dir)?
    } else {
        load_or_generate_signing_key(&data_dir)?
    };

    let installation_id = ensure_installation_id(&conn)?;
    let _stream_id = ensure_stream_id(&conn)?;
    let audience = effective_audience(&cfg, &server_url);

    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .user_agent(format!("aoc-observer/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| format!("failed to build HTTP client: {e}"))?;

    // Poll shutdown first and keep the same listener across every enrollment
    // request, retry sleep and the handoff to telemetry.
    let shutdown = platform::shutdown_signal();
    tokio::pin!(shutdown);
    let outcome = tokio::select! {
        biased;
        _ = &mut shutdown => EnrollmentOutcome::Interrupted,
        result = ensure_enrolled(
            &conn, &http, &server_url, &audience, &cfg, role, &installation_id, &signing_key,
        ) => result?,
    };

    match outcome {
        EnrollmentOutcome::Approved(reg) => {
            run_telemetry_loop(
                &conn,
                &http,
                &data_dir,
                &server_url,
                &audience,
                &installation_id,
                &reg.registration_id,
                &signing_key,
                metrics,
                shutdown,
            )
            .await
        }
        EnrollmentOutcome::Rejected | EnrollmentOutcome::Revoked => Ok(()),
        EnrollmentOutcome::Interrupted => {
            tracing::info!("interrupted during enrollment");
            Ok(())
        }
    }
}
