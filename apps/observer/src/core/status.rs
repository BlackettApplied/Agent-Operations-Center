//! `aoc status` command: local read-only view of enrollment, outbox, drops, and last send.

use std::path::Path;

use crate::core::config::load_config;
use crate::core::identity::{db_path, key_fingerprint, load_existing_signing_key};
use crate::core::lock::check_daemon_running;
use crate::outbox::schema::{
    open_db, META_ENROLLMENT_CODE, META_ENROLLMENT_EXPIRES_AT, META_ENROLLMENT_FINGERPRINT,
    META_ENROLLMENT_REQUEST_ID, META_ENROLLMENT_STATE, META_INSTALLATION_ID, META_MACHINE_ID,
    META_REGISTRATION_ID,
};
use crate::outbox::store::{meta_get, outbox_stats};

pub fn print_status(data_dir: &Path) -> Result<(), String> {
    let cfg = load_config(data_dir)?;
    let server = cfg.server_url.as_deref().unwrap_or("(not configured)");

    let local_key = load_existing_signing_key(data_dir)?;
    let local_fingerprint = local_key
        .as_ref()
        .map(|k| key_fingerprint(&k.verifying_key()));

    let daemon = check_daemon_running(data_dir);
    let daemon_desc = match (daemon.running, daemon.pid) {
        (true, Some(pid)) => format!("running (pid {pid})"),
        (true, None) => "running".to_string(),
        (false, _) => "stopped".to_string(),
    };

    let db_file = db_path(data_dir);
    if !db_file.exists() {
        println!("Server:             {server}");
        println!("Data dir:           {}", data_dir.display());
        println!("Daemon:             {daemon_desc}");
        println!("Enrollment state:   not enrolled");
        if let Some(fp) = local_fingerprint {
            println!("Key fingerprint:    {fp}");
        }
        println!("Registration ID:    (none)");
        println!("Outbox depth:       0");
        println!("Dropped count:      0");
        println!("Last send:          never");
        return Ok(());
    }

    let conn = open_db(&db_file).map_err(|e| format!("failed to open {}: {e}", db_file.display()))?;

    let install_id = meta_get(&conn, META_INSTALLATION_ID)?;
    let reg_id = meta_get(&conn, META_REGISTRATION_ID)?;
    let machine_id = meta_get(&conn, META_MACHINE_ID)?;
    let req_id = meta_get(&conn, META_ENROLLMENT_REQUEST_ID)?;
    let stored_state = meta_get(&conn, META_ENROLLMENT_STATE)?;
    let code = meta_get(&conn, META_ENROLLMENT_CODE)?;
    let stored_fp = meta_get(&conn, META_ENROLLMENT_FINGERPRINT)?;
    let expires_at = meta_get(&conn, META_ENROLLMENT_EXPIRES_AT)?;
    let stats = outbox_stats(&conn)?;

    let state = stored_state.as_deref().unwrap_or_else(|| {
        if reg_id.is_some() {
            "approved"
        } else {
            "not enrolled"
        }
    });

    let fingerprint = stored_fp.or(local_fingerprint);

    println!("Server:             {server}");
    println!("Data dir:           {}", data_dir.display());
    println!("Daemon:             {daemon_desc}");
    if let Some(id) = install_id {
        println!("Installation ID:    {id}");
    }
    println!("Enrollment state:   {state}");

    if state == "pending" {
        if let Some(rid) = req_id {
            println!("Request ID:         {rid}");
        }
        if let Some(c) = code {
            println!("Verification code:  {c}");
        }
        if let Some(ref fp) = fingerprint {
            println!("Key fingerprint:    {fp}");
        }
        if let Some(exp) = expires_at {
            println!("Expires at:         {exp}");
        }
    } else if let Some(ref fp) = fingerprint {
        println!("Key fingerprint:    {fp}");
    }

    println!(
        "Registration ID:    {}",
        reg_id.as_deref().unwrap_or("(none)")
    );
    if let Some(mid) = machine_id {
        println!("Machine ID:         {mid}");
    }
    if stats.quarantined > 0 {
        println!(
            "Outbox depth:       {} (quarantined: {})",
            stats.depth, stats.quarantined
        );
    } else {
        println!("Outbox depth:       {}", stats.depth);
    }
    println!(
        "Dropped count:      {} (inbox: {}, outbox: {})",
        stats.dropped_total(),
        stats.inbox_dropped,
        stats.outbox_dropped
    );
    println!(
        "Last send:          {}",
        stats.last_send_at.as_deref().unwrap_or("never")
    );

    Ok(())
}
