//! Observer configuration stored in `~/.aoc/config.toml` (`%USERPROFILE%\.aoc\config.toml`).

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ObserverConfig {
    pub server_url: Option<String>,
    /// Optional explicit signing audience override; defaults to normalized `server_url`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audience: Option<String>,
    /// Optional local RustDesk ID reported during enrollment inventory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rustdesk_id: Option<String>,
}

pub fn config_path(data_dir: &Path) -> PathBuf {
    data_dir.join("config.toml")
}

pub fn load_config(data_dir: &Path) -> Result<ObserverConfig, String> {
    let path = config_path(data_dir);
    if !path.exists() {
        return Ok(ObserverConfig::default());
    }
    let raw = fs::read_to_string(&path)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    toml::from_str(&raw).map_err(|e| format!("failed to parse {}: {e}", path.display()))
}

pub fn save_config(data_dir: &Path, cfg: &ObserverConfig) -> Result<(), String> {
    fs::create_dir_all(data_dir)
        .map_err(|e| format!("failed to create {}: {e}", data_dir.display()))?;
    let path = config_path(data_dir);
    let content = toml::to_string_pretty(cfg)
        .map_err(|e| format!("failed to serialize config.toml: {e}"))?;
    fs::write(&path, content)
        .map_err(|e| format!("failed to write {}: {e}", path.display()))
}

/// Validate and normalize a server URL (strips whitespace and trailing slashes).
pub fn normalize_server_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err(format!(
            "invalid server URL '{raw}': must start with http:// or https://"
        ));
    }
    let after_scheme = trimmed
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or("");
    if after_scheme.is_empty() || after_scheme.starts_with('/') {
        return Err(format!("invalid server URL '{raw}': missing host"));
    }
    Ok(trimmed.to_string())
}

/// Split a normalized server URL into `(origin, base_path)` with no trailing slash.
/// Example: `"http://127.0.0.1:3001"` -> `("http://127.0.0.1:3001", "")`.
pub fn split_server_url(server: &str) -> (String, String) {
    let trimmed = server.trim().trim_end_matches('/');
    if let Some(scheme_end) = trimmed.find("://") {
        let rest_start = scheme_end + 3;
        if let Some(slash_rel) = trimmed[rest_start..].find('/') {
            let split = rest_start + slash_rel;
            return (trimmed[..split].to_string(), trimmed[split..].to_string());
        }
    }
    (trimmed.to_string(), String::new())
}

/// Resolve the signing audience (never derived from forwarded headers).
pub fn effective_audience(cfg: &ObserverConfig, normalized_server_url: &str) -> String {
    if let Some(ref aud) = cfg.audience {
        let trimmed = aud.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    normalized_server_url.trim_end_matches('/').to_string()
}
