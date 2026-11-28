//! Observer core: identity, config, enrollment, signing, transport, and status (Lane C).

pub mod config;
pub mod daemon;
pub mod enroll;
pub mod identity;
pub mod platform;
pub mod status;

use std::path::PathBuf;
use std::time::Duration;

use clap::Args;

use crate::core::config::{effective_audience, load_config, normalize_server_url, save_config};
use crate::core::daemon::run_telemetry_loop;
use crate::core::enroll::{ensure_enrolled, EnrollmentOutcome};
use crate::core::identity::{
    db_path, ensure_data_dir, load_or_generate_signing_key, rotate_signing_key,
};
use crate::core::status::print_status;
use crate::outbox::api::default_data_dir;
use crate::outbox::schema::{open_db, META_ENROLLMENT_STATE};
use crate::outbox::store::{
    ensure_installation_id, ensure_stream_id, meta_get, reset_enrollment_and_stream,
};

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
}

#[derive(Debug, Args)]
pub struct StatusArgs {
    /// Override local data directory (defaults to ~/.aoc or AOC_DATA_DIR)
    #[arg(long)]
    pub data_dir: Option<PathBuf>,
}

pub fn run(args: RunArgs) -> Result<(), String> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("failed to start tokio runtime: {e}"))?;
    rt.block_on(run_async(args))
}

pub fn status(args: StatusArgs) -> Result<(), String> {
    let data_dir = args.data_dir.unwrap_or_else(default_data_dir);
    print_status(&data_dir)
}

async fn run_async(args: RunArgs) -> Result<(), String> {
    let data_dir = args.data_dir.unwrap_or_else(default_data_dir);
    ensure_data_dir(&data_dir)?;

    let mut cfg = load_config(&data_dir)?;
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
                    "no server URL configured; run `aoc run --server <URL>` on first start"
                        .to_string(),
                );
            }
        },
    };

    let switched_server = previous_server
        .as_deref()
        .map(|prev| prev.trim_end_matches('/') != server_url.as_str())
        .unwrap_or(false);

    let db_file = db_path(&data_dir);
    let conn = open_db(&db_file)
        .map_err(|e| format!("failed to open observer database {}: {e}", db_file.display()))?;

    let prev_state = meta_get(&conn, META_ENROLLMENT_STATE)?;

    let signing_key = if args.re_enroll && prev_state.as_deref() == Some("revoked") {
        // Spec §5.6: replacing a revoked registration requires a fresh keypair.
        reset_enrollment_and_stream(&conn)?;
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

    let outcome = ensure_enrolled(
        &conn,
        &http,
        &server_url,
        &audience,
        &cfg,
        &installation_id,
        &signing_key,
    )
    .await?;

    match outcome {
        EnrollmentOutcome::Approved(reg) => {
            run_telemetry_loop(
                &conn,
                &http,
                &server_url,
                &audience,
                &installation_id,
                &reg.registration_id,
                &signing_key,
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
