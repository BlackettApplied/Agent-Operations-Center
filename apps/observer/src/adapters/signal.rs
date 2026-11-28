//! Explicit local attention signal command (`aoc signal`, `plans/protocol-v0.md` §3, §6).
//!
//! Writes provider-agnostic signal records into `hook_inbox` via `outbox::api::inbox_insert`
//! (`provider = "signal"`, `event = "signal.raised" | "signal.cleared"`), so `aoc signal`
//! strictly uses the frozen outbox seam without opening SQLite directly. The daemon's
//! `adapters::process_inbox` normalizes those rows into `WireEvent::SignalRaised` /
//! `WireEvent::SignalCleared` and enqueues them via `outbox_enqueue`.

use std::collections::HashSet;

use aoc_protocol::wire::{
    SignalClearScope, SignalClearedPayload, SignalKind, SignalRaisedPayload, WireEvent,
};
use rand::RngCore;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use super::cli::SignalArgs;
use super::emit::now_epoch_ms;
use super::store::{self, EnqueueMeta, InboxRecord, InboxRow};

pub const SIGNAL_PROVIDER_TAG: &str = "signal";
const SIGNAL_BUSY_TIMEOUT_MS: u64 = 1_500;
const MAX_SIGNAL_MESSAGE_CHARS: usize = 240;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSession {
    pub provider: Option<String>,
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SignalInboxFields {
    #[serde(skip_serializing_if = "Option::is_none")]
    provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<SignalKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    signal_id: Option<String>,
}

/// Entry point for `aoc signal`.
pub fn run_signal(args: SignalArgs) -> Result<(), String> {
    if args.clear && args.needs.is_some() {
        return Err("cannot specify both --needs and --clear".to_string());
    }
    if !args.clear && args.needs.is_none() {
        return Err(
            "specify either --needs <playtest|review|auth|input> \"message\" or --clear"
                .to_string(),
        );
    }

    let data_dir = store::resolve_data_dir(args.data_dir);
    let db_path = data_dir.join("aoc.db");
    let resolved = resolve_calling_session();
    let now_ms = now_epoch_ms();

    let (event_name, fields, summary) = if args.clear {
        let fields = SignalInboxFields {
            provider: resolved.provider.clone(),
            session_id: resolved.session_id.clone(),
            kind: None,
            message: None,
            signal_id: None,
        };
        let scope_desc = format_scope(&resolved);
        (
            "signal.cleared".to_string(),
            fields,
            format!("signal cleared ({scope_desc})"),
        )
    } else {
        let kind_str = args.needs.as_deref().unwrap_or_default();
        let kind = parse_signal_kind(kind_str)?;
        let raw_msg = args.message.join(" ");
        let clean_msg = sanitize_signal_message(&raw_msg);
        if clean_msg.is_empty() {
            return Err(
                "signal message is required with --needs (e.g. aoc signal --needs playtest \"...\")"
                    .to_string(),
            );
        }
        let signal_id = generate_signal_id();
        let scope_desc = format_scope(&resolved);
        let fields = SignalInboxFields {
            provider: resolved.provider.clone(),
            session_id: resolved.session_id.clone(),
            kind: Some(kind),
            message: Some(clean_msg),
            signal_id: Some(signal_id.clone()),
        };
        (
            "signal.raised".to_string(),
            fields,
            format!("signal raised ({}, {scope_desc}, id={signal_id})", kind_str.to_ascii_lowercase()),
        )
    };

    let fields_json =
        serde_json::to_string(&fields).map_err(|e| format!("serialize signal fields: {e}"))?;
    let record = InboxRecord {
        provider: SIGNAL_PROVIDER_TAG.to_string(),
        event: event_name,
        fields_json,
        corr_hash: None,
        received_at_ms: now_ms,
    };

    store::inbox_insert(&db_path, SIGNAL_BUSY_TIMEOUT_MS, &record)?;
    println!("{summary}");
    Ok(())
}

/// Normalize one `"signal"` inbox row inside `adapters::process_inbox` and enqueue it to outbox.
pub fn normalize_and_enqueue(conn: &Connection, row: &InboxRow) -> Result<usize, String> {
    let fields: SignalInboxFields = serde_json::from_str(&row.record.fields_json)
        .map_err(|e| format!("parse signal inbox row {}: {e}", row.id))?;

    let wire_event = match row.record.event.as_str() {
        "signal.raised" => {
            let Some(kind) = fields.kind else {
                return Ok(0);
            };
            let Some(message) = fields.message else {
                return Ok(0);
            };
            let signal_id = fields.signal_id.unwrap_or_else(generate_signal_id);
            WireEvent::SignalRaised(SignalRaisedPayload {
                kind,
                message: sanitize_signal_message(&message),
                signal_id,
            })
        }
        "signal.cleared" => WireEvent::SignalCleared(SignalClearedPayload {
            scope: SignalClearScope::Session,
        }),
        other => {
            tracing::debug!(row_id = row.id, event = other, "ignoring unknown signal event");
            return Ok(0);
        }
    };

    let meta = EnqueueMeta {
        source_kind: "signal".to_string(),
        provider: fields.provider,
        provider_version: None,
        session_id: fields.session_id,
        turn_id: None,
        occurred_at_ms: row.record.received_at_ms,
    };

    store::outbox_enqueue(conn, wire_event, meta)?;
    Ok(1)
}

/// Resolve the calling agent session per `plans/protocol-v0.md` §6:
/// 1. Walk process ancestry to the nearest `claude`/`codex` process.
/// 2. Use ONLY that provider's session env var (`CLAUDE_CODE_SESSION_ID` or `CODEX_THREAD_ID`/`CODEX_SESSION_ID`).
/// 3. If no ancestor matches, only accept env vars when unambiguous (never pick when both are present).
/// 4. Otherwise fall back to machine-scoped (`session: null`).
pub fn resolve_calling_session() -> ResolvedSession {
    let claude_env = read_nonempty_env("CLAUDE_CODE_SESSION_ID");
    let codex_env =
        read_nonempty_env("CODEX_THREAD_ID").or_else(|| read_nonempty_env("CODEX_SESSION_ID"));

    if let Some(nearest) = find_nearest_agent_ancestor() {
        return match nearest {
            "claude_code" => match claude_env {
                Some(id) => ResolvedSession {
                    provider: Some("claude_code".to_string()),
                    session_id: Some(id),
                },
                None => machine_scoped(),
            },
            "codex" => match codex_env {
                Some(id) => ResolvedSession {
                    provider: Some("codex".to_string()),
                    session_id: Some(id),
                },
                None => machine_scoped(),
            },
            _ => machine_scoped(),
        };
    }

    // No agent process in ancestry: only use env var when unambiguous (protocol-v0 §6 rule 3).
    match (claude_env, codex_env) {
        (Some(id), None) => ResolvedSession {
            provider: Some("claude_code".to_string()),
            session_id: Some(id),
        },
        (None, Some(id)) => ResolvedSession {
            provider: Some("codex".to_string()),
            session_id: Some(id),
        },
        _ => machine_scoped(),
    }
}

fn find_nearest_agent_ancestor() -> Option<&'static str> {
    let mut sys = System::new();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_cmd(UpdateKind::OnlyIfNotSet),
    );

    let mut cur_pid = Pid::from_u32(std::process::id());
    let mut visited = HashSet::new();

    for _ in 0..64 {
        let proc_info = sys.process(cur_pid)?;
        let parent_pid = proc_info.parent()?;
        if !visited.insert(parent_pid) {
            break;
        }
        let Some(parent) = sys.process(parent_pid) else {
            break;
        };

        if let Some(provider) = classify_process(parent) {
            return Some(provider);
        }
        cur_pid = parent_pid;
    }

    None
}

fn classify_process(proc_info: &sysinfo::Process) -> Option<&'static str> {
    let name_raw = proc_info.name().to_string_lossy().to_ascii_lowercase();
    let name = name_raw.strip_suffix(".exe").unwrap_or(&name_raw);

    if name == "claude" || name == "claude-code" || name.starts_with("claude-") {
        return Some("claude_code");
    }
    if name == "codex"
        || name == "codex-cli"
        || name.starts_with("codex-")
        || name.starts_with("codex ")
    {
        return Some("codex");
    }

    // Handle JS-wrapped launches (`node .../claude`, `node .../codex`, `bun ...`).
    if matches!(name, "node" | "bun" | "deno") {
        for arg in proc_info.cmd().iter().skip(1).take(3) {
            let a = arg.to_string_lossy().to_ascii_lowercase();
            let base = a
                .rsplit(|c| c == '/' || c == '\\')
                .next()
                .unwrap_or(&a);
            let base = base.strip_suffix(".js").unwrap_or(base);
            let base = base.strip_suffix(".mjs").unwrap_or(base);
            let base = base.strip_suffix(".cjs").unwrap_or(base);
            if base == "claude" || base == "claude-code" || a.contains("@anthropic-ai/claude-code") {
                return Some("claude_code");
            }
            if base == "codex" || base == "codex-cli" || a.contains("@openai/codex") {
                return Some("codex");
            }
        }
    }

    None
}

fn machine_scoped() -> ResolvedSession {
    ResolvedSession {
        provider: None,
        session_id: None,
    }
}

fn read_nonempty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn format_scope(res: &ResolvedSession) -> String {
    match (&res.provider, &res.session_id) {
        (Some(p), Some(s)) => format!("session={p}:{s}"),
        _ => "scope=machine".to_string(),
    }
}

pub fn parse_signal_kind(raw: &str) -> Result<SignalKind, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "playtest" => Ok(SignalKind::Playtest),
        "review" => Ok(SignalKind::Review),
        "auth" => Ok(SignalKind::Auth),
        "input" => Ok(SignalKind::Input),
        other => Err(format!(
            "invalid --needs kind '{other}'; expected one of: playtest, review, auth, input"
        )),
    }
}

/// Sanitize a signal message: collapse whitespace, redact obvious secret patterns,
/// and enforce the <= 240 char limit (`plans/protocol-v0.md` §3).
pub fn sanitize_signal_message(raw: &str) -> String {
    // Collapse newlines/tabs/multiple spaces into single spaces.
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let redacted = redact_secrets(&collapsed);
    redacted.chars().take(MAX_SIGNAL_MESSAGE_CHARS).collect()
}

/// Basic local redaction of obvious secrets (tokens, API keys, passwords, auth headers, URL creds).
pub fn redact_secrets(input: &str) -> String {
    let words: Vec<&str> = input.split_whitespace().collect();
    let mut out: Vec<String> = Vec::with_capacity(words.len());
    let mut redact_next = false;

    for word in words {
        if redact_next {
            out.push("[REDACTED]".to_string());
            redact_next = false;
            continue;
        }

        let lower = word.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "bearer" | "basic" | "authorization:" | "x-api-key:"
        ) {
            out.push(word.to_string());
            redact_next = true;
            continue;
        }

        // Redact URL credentials: scheme://user:pass@host -> scheme://[REDACTED]@host
        if let Some(redacted_url) = redact_url_credentials(word) {
            out.push(redacted_url);
            continue;
        }

        // Redact key=value / key:value secret assignments
        if let Some(redacted_kv) = redact_kv_secret(word) {
            out.push(redacted_kv);
            continue;
        }

        // Redact standalone token patterns (stripping surrounding quotes/punctuation)
        if looks_like_secret_token(word) {
            out.push("[REDACTED]".to_string());
            continue;
        }

        out.push(word.to_string());
    }

    out.join(" ")
}

fn redact_url_credentials(word: &str) -> Option<String> {
    let scheme_idx = word.find("://")?;
    let after_scheme = &word[scheme_idx + 3..];
    let at_idx = after_scheme.find('@')?;
    let creds = &after_scheme[..at_idx];
    if creds.contains(':') && !creds.contains('/') {
        let prefix = &word[..scheme_idx + 3];
        let rest = &after_scheme[at_idx..];
        return Some(format!("{prefix}[REDACTED]{rest}"));
    }
    None
}

fn redact_kv_secret(word: &str) -> Option<String> {
    let sep_idx = word.find('=').or_else(|| word.find(':'))?;
    let sep = &word[sep_idx..sep_idx + 1];
    let key_raw = &word[..sep_idx];
    let val_raw = &word[sep_idx + 1..];
    if val_raw.is_empty() {
        return None;
    }

    let key = key_raw
        .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
        .to_ascii_lowercase();

    let is_secret_key = matches!(
        key.as_str(),
        "token"
            | "access_token"
            | "refresh_token"
            | "auth_token"
            | "api_key"
            | "apikey"
            | "api-key"
            | "x-api-key"
            | "secret"
            | "client_secret"
            | "secret_key"
            | "password"
            | "passwd"
            | "pwd"
            | "authorization"
            | "bearer"
            | "private_key"
            | "session_token"
    ) || key.ends_with("_token")
        || key.ends_with("_secret")
        || key.ends_with("_api_key")
        || key.ends_with("_password");

    if is_secret_key || looks_like_secret_token(val_raw) {
        return Some(format!("{key_raw}{sep}[REDACTED]"));
    }
    None
}

fn looks_like_secret_token(raw: &str) -> bool {
    let tok = raw.trim_matches(|c: char| {
        matches!(
            c,
            '"' | '\'' | '`' | ',' | ';' | '.' | ')' | '(' | '[' | ']' | '{' | '}' | '<' | '>'
        )
    });
    if tok.len() < 12 {
        return false;
    }

    // Known API key / token prefixes.
    const PREFIXES: &[&str] = &[
        "sk-ant-",
        "sk-proj-",
        "sk-live-",
        "sk-test-",
        "sk_live_",
        "sk_test_",
        "pk_live_",
        "pk_test_",
        "rk_live_",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "github_pat_",
        "glpat-",
        "xoxb-",
        "xoxp-",
        "xoxa-",
        "xoxr-",
        "xapp-",
        "npm_",
        "pypi-",
        "hf_",
        "AIza",
    ];
    if PREFIXES.iter().any(|p| tok.starts_with(p)) && tok.len() >= 16 {
        return true;
    }

    // OpenAI / generic `sk-` keys (>= 20 chars, alnum/-/_).
    if let Some(rest) = tok.strip_prefix("sk-") {
        if rest.len() >= 16
            && rest
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return true;
        }
    }

    // AWS Access Key ID: AKIA + 16 uppercase alphanumeric chars.
    if tok.len() == 20
        && tok.starts_with("AKIA")
        && tok[4..]
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    {
        return true;
    }

    // JWT: three base64url segments starting with `eyJ`.
    if tok.starts_with("eyJ") && tok.len() >= 30 {
        let parts: Vec<&str> = tok.split('.').collect();
        if parts.len() == 3
            && parts.iter().all(|p| {
                !p.is_empty()
                    && p.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            })
        {
            return true;
        }
    }

    false
}

fn generate_signal_id() -> String {
    let mut bytes = [0u8; 8];
    rand::thread_rng().fill_bytes(&mut bytes);
    let mut s = String::with_capacity(20);
    s.push_str("sig_");
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}
