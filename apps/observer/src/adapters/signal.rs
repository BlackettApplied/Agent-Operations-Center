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
    let ancestry = agent_ancestry();
    let resolved = resolve_with_ancestry(&ancestry);

    if !args.clear {
        let parent = ancestry.launcher.map(provider_label).or_else(|| {
            resolved
                .provider
                .as_deref()
                .and_then(|p| parent_agent(p, resolved.session_id.as_deref(), &EnvLookup))
        });
        if let Some(parent) = parent {
            // Exit 0 so the agent doesn't retry; the message tells it what to do instead.
            println!(
                "signal not sent: this run was started by {parent}, which reads your results. Report this in your reply to it instead of signaling the human."
            );
            return Ok(());
        }
    }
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
        let signal_id = match (&resolved.provider, &resolved.session_id) {
            (Some(p), Some(sid)) => session_signal_id(p, sid, kind, &clean_msg),
            _ => generate_signal_id(),
        };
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
    resolve_with_ancestry(&agent_ancestry())
}

fn resolve_with_ancestry(ancestry: &AgentAncestry) -> ResolvedSession {
    let claude_env = read_nonempty_env("CLAUDE_CODE_SESSION_ID");
    let codex_env =
        read_nonempty_env("CODEX_THREAD_ID").or_else(|| read_nonempty_env("CODEX_SESSION_ID"));

    if let Some(nearest) = ancestry.nearest {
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

/// What the process tree says about who is running this command.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct AgentAncestry {
    /// Nearest agent process above us (`claude_code`, `codex`, `antigravity`).
    pub nearest: Option<&'static str>,
    /// An agent further up that started the nearest one from its shell (`claude -p` run by
    /// agy run by Claude, `codex exec` from Claude, ...). Its run reports to that agent.
    pub launcher: Option<&'static str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AncestorKind {
    /// `gui`: the main executable of a desktop app bundle, never a launcher.
    Agent { provider: &'static str, gui: bool },
    Shell,
    Other,
}

/// Nearest agent, then the first agent above it with a shell in between. Agents nest through
/// their shell tool; a wrapper (`node codex` -> native `codex`, an app-server daemon pair) or an
/// app spawning its CLI sits directly above, so it is never mistaken for a launcher.
fn scan_ancestry(chain: impl IntoIterator<Item = AncestorKind>) -> AgentAncestry {
    let mut out = AgentAncestry::default();
    let mut shell_since_nearest = false;
    for kind in chain {
        match (out.nearest, kind) {
            (None, AncestorKind::Agent { provider, .. }) => out.nearest = Some(provider),
            (Some(_), AncestorKind::Shell) => shell_since_nearest = true,
            (Some(_), AncestorKind::Agent { provider, gui: false }) if shell_since_nearest => {
                out.launcher = Some(provider);
                break;
            }
            _ => {}
        }
    }
    out
}

pub(crate) fn agent_ancestry() -> AgentAncestry {
    let mut sys = System::new();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing()
            .with_cmd(UpdateKind::OnlyIfNotSet)
            .with_exe(UpdateKind::OnlyIfNotSet),
    );

    let mut chain = Vec::new();
    let mut cur_pid = Pid::from_u32(std::process::id());
    let mut visited = HashSet::new();
    for _ in 0..64 {
        let Some(parent_pid) = sys.process(cur_pid).and_then(|p| p.parent()) else {
            break;
        };
        if !visited.insert(parent_pid) {
            break;
        }
        let Some(parent) = sys.process(parent_pid) else {
            break;
        };
        chain.push(ancestor_kind(parent));
        cur_pid = parent_pid;
    }
    scan_ancestry(chain)
}

fn ancestor_kind(proc_info: &sysinfo::Process) -> AncestorKind {
    if let Some(provider) = classify_process(proc_info) {
        let gui = proc_info
            .exe()
            .map(|e| e.to_string_lossy().contains(".app/Contents/MacOS/"))
            .unwrap_or(false);
        return AncestorKind::Agent { provider, gui };
    }
    let name_raw = proc_info.name().to_string_lossy().to_ascii_lowercase();
    let name = name_raw.strip_suffix(".exe").unwrap_or(&name_raw);
    let name = name.strip_prefix('-').unwrap_or(name); // login shells: `-zsh`
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    if matches!(
        base,
        "sh" | "bash" | "zsh" | "dash" | "fish" | "ksh" | "tcsh" | "csh" | "nu" | "pwsh"
            | "powershell" | "cmd"
    ) {
        AncestorKind::Shell
    } else {
        AncestorKind::Other
    }
}

fn provider_label(provider: &str) -> &'static str {
    match provider {
        "claude_code" => "Claude Code",
        "codex" => "Codex",
        "antigravity" => "Antigravity",
        _ => "another agent",
    }
}

fn classify_process(proc_info: &sysinfo::Process) -> Option<&'static str> {
    let name_raw = proc_info.name().to_string_lossy().to_ascii_lowercase();
    let name = name_raw.strip_suffix(".exe").unwrap_or(&name_raw);

    if name == "claude" || name == "claude-code" || name.starts_with("claude-") {
        return Some("claude_code");
    }
    if name == "agy" {
        return Some("antigravity");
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

/// Hook-side fallback for `aoc signal` (M2 dogfood finding).
///
/// Agent sandboxes can stop `aoc signal` from reaching the inbox: Codex `workspace-write` on
/// macOS makes `~/.aoc` read-only, and the Codex Windows sandbox can fail to start child
/// processes at all (`0xC0000142`). Hooks run outside the sandbox, so when a terminal tool hook
/// shows a shell command that invoked `aoc signal` without the success line `run_signal` prints,
/// `aoc emit` records the signal for that exact hook session instead.
///
/// The command text is only inspected here, locally; only the parsed kind and the sanitized
/// message are stored (as `aoc signal` itself would).
pub fn hook_fallback_record(
    provider: &str,
    event: &str,
    obj: &serde_json::Map<String, serde_json::Value>,
    received_at_ms: i64,
) -> Option<InboxRecord> {
    hook_fallback_record_with_env(provider, event, obj, received_at_ms, &EnvLookup)
}

fn hook_fallback_record_with_env(
    provider: &str,
    event: &str,
    obj: &serde_json::Map<String, serde_json::Value>,
    received_at_ms: i64,
    env: &dyn Env,
) -> Option<InboxRecord> {
    if !matches!(event, "PostToolUse" | "PostToolUseFailure") {
        return None;
    }
    let tool_name = obj
        .get("tool_name")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !SHELL_TOOL_NAMES.contains(&tool_name.as_str()) {
        return None;
    }
    let command = obj
        .get("tool_input")
        .and_then(|v| v.get("command"))
        .and_then(serde_json::Value::as_str)?;
    let intent = parse_signal_invocation(command)?;

    // Cheap skip when the CLI visibly succeeded. Correctness does not depend on it: a raise
    // for a resolved session uses the same deterministic signal id as the CLI, so a CLI write
    // plus a hook write collapse into one condition server-side.
    let response = match obj.get("tool_response") {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
        None => String::new(),
    };
    if response.contains("signal raised (") || response.contains("signal cleared (") {
        return None;
    }

    let session_id = obj
        .get("session_id")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if matches!(intent, SignalIntent::Raise { .. })
        && (parent_agent(provider, session_id.as_deref(), env).is_some()
            || env.launcher_agent().is_some())
    {
        return None; // a sub-run's findings belong to the agent that started it
    }
    let provider = session_id.as_ref().map(|_| provider.to_string());

    let (event_name, fields) = match intent {
        SignalIntent::Clear => (
            "signal.cleared",
            SignalInboxFields {
                provider,
                session_id,
                kind: None,
                message: None,
                signal_id: None,
            },
        ),
        SignalIntent::Raise { needs, message } => {
            let kind = parse_signal_kind(&needs).ok()?;
            let message = sanitize_signal_message(&message);
            if message.is_empty() {
                return None;
            }
            let signal_id = match (&provider, &session_id) {
                (Some(p), Some(sid)) => session_signal_id(p, sid, kind, &message),
                _ => generate_signal_id(),
            };
            (
                "signal.raised",
                SignalInboxFields {
                    provider,
                    session_id,
                    kind: Some(kind),
                    message: Some(message),
                    signal_id: Some(signal_id),
                },
            )
        }
    };

    Some(InboxRecord {
        provider: SIGNAL_PROVIDER_TAG.to_string(),
        event: event_name.to_string(),
        fields_json: serde_json::to_string(&fields).ok()?,
        corr_hash: None,
        received_at_ms,
    })
}

/// Environment access, abstracted so the nested-run rule is testable.
trait Env {
    fn get(&self, name: &str) -> Option<String>;
    /// An agent that started this run from its shell, per the process tree.
    fn launcher_agent(&self) -> Option<&'static str> {
        None
    }
}

struct EnvLookup;

impl Env for EnvLookup {
    fn get(&self, name: &str) -> Option<String> {
        read_nonempty_env(name)
    }
    fn launcher_agent(&self) -> Option<&'static str> {
        agent_ancestry().launcher
    }
}

/// Was this agent run started by another agent (a reviewer or worker spawned with
/// `codex exec` / `claude -p` from an agent's shell)? Then its findings go back to that agent,
/// not to the human, so it must not raise signals.
///
/// Evidence is inherited environment: Claude Code sets `CLAUDECODE=1` and
/// `CLAUDE_CODE_SESSION_ID` on every command it runs; Codex sets `CODEX_THREAD_ID` /
/// `CODEX_SESSION_ID`. A run of one provider that sees the other's markers was started by it.
/// A run that sees its own provider's id with a *different* value than its own session was
/// started by another session of the same agent (only checkable where the own id is known
/// independently, i.e. in hooks).
fn parent_agent(provider: &str, own_session_id: Option<&str>, env: &dyn Env) -> Option<&'static str> {
    let claude_parent_id = env.get("CLAUDE_CODE_SESSION_ID");
    let claude_marker = env.get("CLAUDECODE").as_deref() == Some("1") || claude_parent_id.is_some();
    let codex_parent_id = env.get("CODEX_THREAD_ID").or_else(|| env.get("CODEX_SESSION_ID"));
    let differs = |inherited: &Option<String>| match (inherited, own_session_id) {
        (Some(inh), Some(own)) => inh != own,
        _ => false,
    };
    match provider {
        "codex" if claude_marker => Some("Claude Code"),
        "codex" if differs(&codex_parent_id) => Some("another Codex session"),
        "claude_code" if codex_parent_id.is_some() => Some("Codex"),
        "claude_code" if differs(&claude_parent_id) => Some("another Claude Code session"),
        _ => None,
    }
}

/// The session that launched this run, from inherited agent env: `(provider, session id)`.
/// Same rules as [`parent_agent`], but only where the parent's id is known.
pub(crate) fn parent_session(provider: &str, own_session_id: Option<&str>) -> Option<(&'static str, String)> {
    parent_session_with_env(provider, own_session_id, &EnvLookup)
}

fn parent_session_with_env(
    provider: &str,
    own_session_id: Option<&str>,
    env: &dyn Env,
) -> Option<(&'static str, String)> {
    let claude_parent_id = env.get("CLAUDE_CODE_SESSION_ID");
    let codex_parent_id = env.get("CODEX_THREAD_ID").or_else(|| env.get("CODEX_SESSION_ID"));
    let differs = |inh: &str| own_session_id.is_some_and(|own| own != inh);
    match provider {
        "codex" => {
            if let Some(id) = claude_parent_id {
                return Some(("claude_code", id));
            }
            codex_parent_id.filter(|id| differs(id)).map(|id| ("codex", id))
        }
        "claude_code" => {
            if let Some(id) = codex_parent_id {
                return Some(("codex", id));
            }
            claude_parent_id.filter(|id| differs(id)).map(|id| ("claude_code", id))
        }
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SignalIntent {
    Raise { needs: String, message: String },
    Clear,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ShellToken {
    Word(String),
    Sep,
}

/// Shell-running tool names (Claude `Bash`/`PowerShell`, Codex `Bash`/`shell`/`exec_command`).
const SHELL_TOOL_NAMES: &[&str] = &[
    "bash",
    "powershell",
    "shell",
    "exec_command",
    "local_shell",
    "shell_command",
];

/// Shell launchers whose inline-command argument is unwrapped one level.
const SHELL_LAUNCHERS: &[&str] = &["bash", "sh", "zsh", "dash", "pwsh", "powershell", "cmd"];

/// Signal id shared by the CLI and the hook fallback for the same session signal, so both
/// paths land on one condition (`signal:<session>:<signal_id>` server-side). Re-raising the
/// same message later reopens that condition, which is the behavior we want.
fn session_signal_id(provider: &str, session_id: &str, kind: SignalKind, message: &str) -> String {
    use sha2::{Digest, Sha256};
    let kind_json = serde_json::to_string(&kind).unwrap_or_default();
    let mut hasher = Sha256::new();
    for part in [provider, session_id, kind_json.as_str(), message] {
        hasher.update(part.as_bytes());
        hasher.update([0u8]);
    }
    let digest = hasher.finalize();
    let mut s = String::from("sig_");
    for b in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

/// Find the first `aoc signal …` (or `…\aoc.exe signal …`) invocation in a shell command line.
/// `aoc` must be in command position (start of a command segment; PowerShell's `&` call operator
/// counts as a separator). Inline commands of known shell launchers (`bash -lc "…"`,
/// `powershell -Command "…"`, `cmd /c "…"`) are unwrapped one level. Text that merely mentions
/// `aoc signal` (echo/printf/grep arguments, docs) never matches.
fn parse_signal_invocation(command: &str) -> Option<SignalIntent> {
    parse_signal_invocation_depth(command, 0)
}

fn parse_signal_invocation_depth(command: &str, depth: u8) -> Option<SignalIntent> {
    if !command.to_ascii_lowercase().contains("signal") {
        return None;
    }
    let tokens = tokenize_shell(command);
    let mut at_command_start = true;
    for (i, tok) in tokens.iter().enumerate() {
        let word = match tok {
            ShellToken::Sep => {
                at_command_start = true;
                continue;
            }
            ShellToken::Word(w) => w,
        };
        if !at_command_start {
            continue;
        }
        at_command_start = false;
        if is_aoc_program(word) {
            if matches!(tokens.get(i + 1), Some(ShellToken::Word(w)) if w == "signal") {
                return parse_signal_args(&tokens[i + 2..]);
            }
            continue;
        }
        if depth == 0 && is_shell_launcher(word) {
            if let Some(inline) = launcher_inline_command(&tokens[i + 1..]) {
                if let Some(intent) = parse_signal_invocation_depth(inline, 1) {
                    return Some(intent);
                }
            }
        }
    }
    None
}

fn program_base(word: &str) -> String {
    let base = word.rsplit(['/', '\\']).next().unwrap_or(word).to_ascii_lowercase();
    base.strip_suffix(".exe").map(str::to_string).unwrap_or(base)
}

fn is_aoc_program(word: &str) -> bool {
    program_base(word) == "aoc"
}

fn is_shell_launcher(word: &str) -> bool {
    SHELL_LAUNCHERS.contains(&program_base(word).as_str())
}

/// The argument after `-c`/`-lc`/`-Command`/`/c` in a launcher's argv (same segment only).
fn launcher_inline_command(args: &[ShellToken]) -> Option<&str> {
    let mut iter = args.iter();
    while let Some(ShellToken::Word(w)) = iter.next() {
        let flag = w.to_ascii_lowercase();
        let takes_command = flag == "/c"
            || flag == "-command"
            || flag == "-c"
            || (flag.starts_with('-') && !flag.starts_with("--") && flag.ends_with('c') && flag.len() <= 4);
        if takes_command {
            return match iter.next() {
                Some(ShellToken::Word(cmd)) => Some(cmd.as_str()),
                _ => None,
            };
        }
    }
    None
}

fn parse_signal_args(tokens: &[ShellToken]) -> Option<SignalIntent> {
    let mut needs: Option<String> = None;
    let mut clear = false;
    let mut message: Vec<String> = Vec::new();
    let mut iter = tokens.iter();
    while let Some(ShellToken::Word(word)) = iter.next() {
        if word == "--needs" {
            if let Some(ShellToken::Word(v)) = iter.next() {
                needs = Some(v.clone());
            }
        } else if let Some(v) = word.strip_prefix("--needs=") {
            needs = Some(v.to_string());
        } else if word == "--clear" {
            clear = true;
        } else if word == "--data-dir" {
            iter.next();
        } else if word.starts_with("--data-dir=") || word == "--" {
        } else if let Some(bare) = redirect_operator(word) {
            // `2>&1`, `2>$null`, `> out.txt`: shell plumbing, not part of the message.
            if bare && matches!(iter.clone().next(), Some(ShellToken::Word(_))) {
                iter.next();
            }
        } else {
            message.push(word.clone());
        }
    }
    match (clear, needs) {
        (true, None) => Some(SignalIntent::Clear),
        (false, Some(needs)) => Some(SignalIntent::Raise {
            needs,
            message: message.join(" "),
        }),
        _ => None,
    }
}

/// A redirection word (`>`, `2>`, `>>`, `*>`, `<`, `2>/dev/null`, `2>$null`): `Some(true)` when
/// it is the bare operator, so its target is the next word.
fn redirect_operator(word: &str) -> Option<bool> {
    let rest = word.trim_start_matches(|c: char| c.is_ascii_digit() || c == '*');
    if !(rest.starts_with('>') || rest.starts_with('<')) {
        return None;
    }
    Some(rest.trim_start_matches(['>', '<']).is_empty())
}

fn tokenize_shell(input: &str) -> Vec<ShellToken> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut chars = input.chars().peekable();
    let flush = |cur: &mut String, in_word: &mut bool, out: &mut Vec<ShellToken>| {
        if *in_word {
            out.push(ShellToken::Word(std::mem::take(cur)));
            *in_word = false;
        }
    };
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_word = true;
                for q in chars.by_ref() {
                    if q == '\'' {
                        break;
                    }
                    cur.push(q);
                }
            }
            '"' => {
                in_word = true;
                while let Some(q) = chars.next() {
                    match q {
                        '"' => break,
                        '\\' if matches!(chars.peek(), Some('"') | Some('\\')) => {
                            cur.push(chars.next().unwrap_or('\\'));
                        }
                        _ => cur.push(q),
                    }
                }
            }
            // `2>&1` / `<&3` duplicate a descriptor: the `&` belongs to the redirect.
            '&' if in_word && (cur.ends_with('>') || cur.ends_with('<')) => cur.push(c),
            ';' | '|' | '&' | '\n' | '\r' | '(' | ')' => {
                flush(&mut cur, &mut in_word, &mut out);
                if out.last() != Some(&ShellToken::Sep) {
                    out.push(ShellToken::Sep);
                }
            }
            c if c.is_whitespace() => flush(&mut cur, &mut in_word, &mut out),
            _ => {
                in_word = true;
                cur.push(c);
            }
        }
    }
    flush(&mut cur, &mut in_word, &mut out);
    out
}

#[cfg(test)]
mod hook_fallback_tests {
    use super::*;
    use serde_json::json;

    fn raise(needs: &str, message: &str) -> Option<SignalIntent> {
        Some(SignalIntent::Raise {
            needs: needs.to_string(),
            message: message.to_string(),
        })
    }

    #[test]
    fn parses_common_shapes() {
        assert_eq!(
            parse_signal_invocation("aoc signal --needs review 'mul fixed, take a look'"),
            raise("review", "mul fixed, take a look")
        );
        assert_eq!(
            parse_signal_invocation(r#"& "C:\Users\me\.aoc\bin\aoc.exe" signal --needs=playtest "ready to try""#),
            raise("playtest", "ready to try")
        );
        assert_eq!(
            parse_signal_invocation("cd x && aoc signal --needs input pick a name; echo done"),
            raise("input", "pick a name")
        );
        assert_eq!(
            parse_signal_invocation(r#"/bin/bash -lc "aoc signal --needs auth 'log in'""#),
            raise("auth", "log in")
        );
        assert_eq!(
            parse_signal_invocation(r#"powershell.exe -NoProfile -Command "aoc signal --needs review 'ok'""#),
            raise("review", "ok")
        );
        assert_eq!(
            parse_signal_invocation(r#"aoc signal --needs review "PR #5050 ready" 2>&1"#),
            raise("review", "PR #5050 ready")
        );
        assert_eq!(
            parse_signal_invocation(r#"aoc signal --needs review "ready" 2>$null"#),
            raise("review", "ready")
        );
        assert_eq!(
            parse_signal_invocation("aoc signal --needs playtest 'try it' > /dev/null 2>&1"),
            raise("playtest", "try it")
        );
        assert_eq!(parse_signal_invocation("aoc signal --clear"), Some(SignalIntent::Clear));
        assert_eq!(parse_signal_invocation("echo aoc signal --clear"), None);
        assert_eq!(
            parse_signal_invocation(r"printf '%s\n' 'aoc signal --needs input note'"),
            None
        );
        assert_eq!(parse_signal_invocation("grep -r 'aoc signal --clear' docs"), None);
        assert_eq!(parse_signal_invocation("grep -r signal src"), None);
    }

    struct FakeEnv(Vec<(&'static str, &'static str)>);
    impl Env for FakeEnv {
        fn get(&self, name: &str) -> Option<String> {
            self.0.iter().find(|(k, _)| *k == name).map(|(_, v)| v.to_string())
        }
    }

    fn fallback_no_env(
        provider: &str,
        event: &str,
        obj: &serde_json::Map<String, serde_json::Value>,
        at: i64,
    ) -> Option<InboxRecord> {
        hook_fallback_record_with_env(provider, event, obj, at, &FakeEnv(vec![]))
    }

    #[test]
    fn launcher_needs_a_shell_between_agents() {
        use AncestorKind::*;
        let agent = |provider| Agent { provider, gui: false };
        // The incident: aoc <- zsh <- claude -p <- bash (agy's script) <- agy <- zsh <- claude.
        let incident = [Shell, agent("claude_code"), Shell, agent("antigravity"), Shell, agent("claude_code")];
        assert_eq!(
            scan_ancestry(incident),
            AgentAncestry { nearest: Some("claude_code"), launcher: Some("antigravity") }
        );
        // A human's session in an editor terminal: no agent above.
        assert_eq!(
            scan_ancestry([Shell, agent("claude_code"), Other, Other]),
            AgentAncestry { nearest: Some("claude_code"), launcher: None }
        );
        // Wrapper / app-server pair: agent directly above agent is not a launcher.
        assert_eq!(scan_ancestry([Shell, agent("codex"), agent("codex"), Other]).launcher, None);
        // A desktop app's main executable never launches, even via a login shell.
        let app = Agent { provider: "claude_code", gui: true };
        assert_eq!(scan_ancestry([Shell, agent("claude_code"), Shell, app]).launcher, None);
        // An Antigravity run started by Claude.
        assert_eq!(
            scan_ancestry([Shell, agent("antigravity"), Shell, agent("claude_code")]).launcher,
            Some("claude_code")
        );
        assert_eq!(scan_ancestry([Shell, Other]), AgentAncestry::default());
    }

    #[test]
    fn hook_fallback_skips_raises_with_a_launcher() {
        struct Launched;
        impl Env for Launched {
            fn get(&self, _: &str) -> Option<String> {
                None
            }
            fn launcher_agent(&self) -> Option<&'static str> {
                Some("antigravity")
            }
        }
        let obj = json!({
            "tool_name": "Bash",
            "session_id": "c1",
            "tool_input": {"command": "aoc signal --needs input 'which region?'"},
            "tool_response": "signal not sent: this run was started by Antigravity"
        });
        let obj = obj.as_object().unwrap();
        assert!(hook_fallback_record_with_env("claude_code", "PostToolUse", obj, 1, &Launched).is_none());
        assert!(fallback_no_env("claude_code", "PostToolUse", obj, 1).is_some());
    }

    #[test]
    fn nested_runs_are_detected() {
        let from_claude = FakeEnv(vec![("CLAUDECODE", "1"), ("CLAUDE_CODE_SESSION_ID", "c1")]);
        assert_eq!(parent_agent("codex", Some("x1"), &from_claude), Some("Claude Code"));
        let from_codex = FakeEnv(vec![("CODEX_THREAD_ID", "p1")]);
        assert_eq!(parent_agent("claude_code", Some("c9"), &from_codex), Some("Codex"));
        assert_eq!(parent_agent("codex", Some("x1"), &from_codex), Some("another Codex session"));
        // A session's own id in env is not evidence of a parent.
        let own = FakeEnv(vec![("CODEX_THREAD_ID", "x1")]);
        assert_eq!(parent_agent("codex", Some("x1"), &own), None);
        assert_eq!(parent_agent("codex", None, &own), None);
        let own_claude = FakeEnv(vec![("CLAUDECODE", "1"), ("CLAUDE_CODE_SESSION_ID", "c1")]);
        assert_eq!(parent_agent("claude_code", Some("c1"), &own_claude), None);
        assert_eq!(parent_agent("codex", Some("x1"), &FakeEnv(vec![])), None);
        // Parent links carry the parent's session id.
        assert_eq!(
            parent_session_with_env("codex", Some("x1"), &from_claude),
            Some(("claude_code", "c1".to_string()))
        );
        assert_eq!(
            parent_session_with_env("claude_code", Some("c9"), &from_codex),
            Some(("codex", "p1".to_string()))
        );
        assert_eq!(parent_session_with_env("codex", Some("x1"), &own), None);
        assert_eq!(parent_session_with_env("claude_code", Some("c1"), &own_claude), None);
    }

    #[test]
    fn fallback_only_when_cli_did_not_succeed() {
        let failed = json!({
            "session_id": "s1",
            "tool_name": "Bash",
            "tool_input": {"command": "aoc signal --needs review 'look'"},
            "tool_response": "Error: database is read-only"
        });
        let rec = fallback_no_env("codex", "PostToolUse", failed.as_object().unwrap(), 1)
            .expect("fallback record");
        assert_eq!(rec.provider, SIGNAL_PROVIDER_TAG);
        assert_eq!(rec.event, "signal.raised");
        assert!(rec.fields_json.contains("\"session_id\":\"s1\""));
        assert!(rec.fields_json.contains("\"provider\":\"codex\""));

        let ok = json!({
            "session_id": "s1",
            "tool_name": "Bash",
            "tool_input": {"command": "aoc signal --needs review 'look'"},
            "tool_response": {"stdout": "signal raised (review, codex session s1, id=sig_1)\n"}
        });
        assert!(fallback_no_env("claude_code", "PostToolUse", ok.as_object().unwrap(), 1).is_none());
        assert!(fallback_no_env("codex", "PreToolUse", failed.as_object().unwrap(), 1).is_none());

        let patch = json!({
            "session_id": "s1",
            "tool_name": "apply_patch",
            "tool_input": {"command": "aoc signal --needs review 'look'"},
            "tool_response": ""
        });
        assert!(fallback_no_env("codex", "PostToolUse", patch.as_object().unwrap(), 1).is_none());

        // Same session + kind + message -> same id as the CLI would mint.
        assert!(rec.fields_json.contains(&session_signal_id(
            "codex",
            "s1",
            SignalKind::Review,
            "look"
        )));
    }
}
