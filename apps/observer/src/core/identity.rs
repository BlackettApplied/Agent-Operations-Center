//! Persistent Ed25519 observer identity stored outside SQLite (`<data_dir>/key`).
//!
//! File permissions:
//! - Unix: created with mode `0600` (owner read/write only).
//! - Windows: best-effort user-only ACL via `icacls` (`/inheritance:r /grant:r <user>:(R,W)`).

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use aoc_protocol::signing::{
    encode_pubkey, generate_signing_key, SigningKey, VerifyingKey,
};

pub fn key_path(data_dir: &Path) -> PathBuf {
    data_dir.join("key")
}

pub fn db_path(data_dir: &Path) -> PathBuf {
    data_dir.join("aoc.db")
}

pub fn ensure_data_dir(data_dir: &Path) -> Result<(), String> {
    fs::create_dir_all(data_dir)
        .map_err(|e| format!("failed to create data directory {}: {e}", data_dir.display()))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(data_dir, fs::Permissions::from_mode(0o700));
    }

    Ok(())
}

/// Load existing Ed25519 signing key without creating one (used by read-only `aoc status`).
pub fn load_existing_signing_key(data_dir: &Path) -> Result<Option<SigningKey>, String> {
    let path = key_path(data_dir);
    if !path.exists() {
        return Ok(None);
    }
    read_signing_key(&path).map(Some)
}

/// Load existing Ed25519 signing key or generate and persist a fresh one on first run.
pub fn load_or_generate_signing_key(data_dir: &Path) -> Result<SigningKey, String> {
    ensure_data_dir(data_dir)?;
    let path = key_path(data_dir);
    if path.exists() {
        return read_signing_key(&path);
    }
    let key = generate_signing_key();
    write_signing_key(&path, &key)?;
    tracing::info!(
        path = %path.display(),
        fingerprint = %key_fingerprint(&key.verifying_key()),
        "generated new observer Ed25519 keypair"
    );
    Ok(key)
}

/// Generate a fresh Ed25519 signing keypair and replace `<data_dir>/key` (for `--re-enroll` after revocation).
pub fn rotate_signing_key(data_dir: &Path) -> Result<SigningKey, String> {
    ensure_data_dir(data_dir)?;
    let path = key_path(data_dir);
    let key = generate_signing_key();
    write_signing_key(&path, &key)?;
    tracing::info!(
        path = %path.display(),
        fingerprint = %key_fingerprint(&key.verifying_key()),
        "rotated observer Ed25519 keypair"
    );
    Ok(key)
}

/// Public key fingerprint, identical to what the server shows on the Pending page.
pub fn key_fingerprint(verifying_key: &VerifyingKey) -> String {
    aoc_protocol::signing::key_fingerprint(verifying_key)
}

/// Unpadded base64url encoding of the raw 32-byte Ed25519 public key.
pub fn pubkey_b64url(signing_key: &SigningKey) -> String {
    encode_pubkey(&signing_key.verifying_key())
}

fn read_signing_key(path: &Path) -> Result<SigningKey, String> {
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("failed to read key file {}: {e}", path.display()))?;
    let seed = decode_hex_32(raw.trim())
        .map_err(|e| format!("invalid key file {}: {e}", path.display()))?;
    Ok(SigningKey::from_bytes(&seed))
}

fn write_signing_key(path: &Path, key: &SigningKey) -> Result<(), String> {
    let hex = encode_hex(&key.to_bytes());
    let contents = format!("{hex}\n");

    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut file = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
            .map_err(|e| format!("failed to create key file {}: {e}", path.display()))?;
        file.write_all(contents.as_bytes())
            .map_err(|e| format!("failed to write key file {}: {e}", path.display()))?;
        file.sync_all()
            .map_err(|e| format!("failed to sync key file {}: {e}", path.display()))?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("failed to chmod 0600 on {}: {e}", path.display()))?;
    }

    #[cfg(windows)]
    {
        let mut file = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(path)
            .map_err(|e| format!("failed to create key file {}: {e}", path.display()))?;
        file.write_all(contents.as_bytes())
            .map_err(|e| format!("failed to write key file {}: {e}", path.display()))?;
        file.sync_all()
            .map_err(|e| format!("failed to sync key file {}: {e}", path.display()))?;
        drop(file);
        apply_windows_user_only_acl(path);
    }

    #[cfg(not(any(unix, windows)))]
    {
        fs::write(path, contents)
            .map_err(|e| format!("failed to write key file {}: {e}", path.display()))?;
    }

    Ok(())
}

#[cfg(windows)]
pub(super) fn windows_principal() -> Option<String> {
    use crate::core::platform::hidden_command;

    // Prefer `whoami` over %USERDOMAIN%\%USERNAME%: in OpenSSH/workgroup sessions,
    // USERDOMAIN can be "WORKGROUP" which icacls cannot map to a SID.
    hidden_command("whoami")
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            std::env::var("USERNAME")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
}

#[cfg(windows)]
fn apply_windows_user_only_acl(path: &Path) {
    use crate::core::platform::hidden_command;

    let Some(principal) = windows_principal() else {
        return;
    };

    let grant_arg = format!("{principal}:(R,W)");
    match hidden_command("icacls")
        .arg(path)
        .arg("/inheritance:r")
        .arg("/grant:r")
        .arg(&grant_arg)
        .output()
    {
        Ok(out) if out.status.success() => {
            tracing::debug!(path = %path.display(), principal = %principal, "applied user-only ACL on key file");
        }
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr);
            tracing::warn!(
                path = %path.display(),
                status = ?out.status.code(),
                stderr = %stderr.trim(),
                "best-effort icacls ACL on key file did not succeed"
            );
        }
        Err(err) => {
            tracing::warn!(
                path = %path.display(),
                error = %err,
                "failed to invoke icacls for best-effort key file ACL"
            );
        }
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn decode_hex_32(hex: &str) -> Result<[u8; 32], String> {
    if hex.len() != 64 {
        return Err(format!(
            "expected 64 hex chars for 32-byte Ed25519 seed, got {}",
            hex.len()
        ));
    }
    let mut out = [0u8; 32];
    for i in 0..32 {
        out[i] = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16)
            .map_err(|e| format!("invalid hex byte at offset {}: {e}", i * 2))?;
    }
    Ok(out)
}
