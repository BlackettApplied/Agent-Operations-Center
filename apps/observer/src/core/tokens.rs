//! Per-account token usage from Claude Code, Codex and Grok.
//!
//! Transcript parsing rules ported from T3 Code (github.com/pingdotgg/t3code, MIT).
//!
//! Runs on a background thread (like `core/quota.rs`), reading appended complete JSONL lines from
//! `~/.claude/projects/**/*.jsonl` (honoring `CLAUDE_CONFIG_DIR`) and
//! `~/.codex/sessions/YYYY/MM/DD/*.jsonl` (honoring `CODEX_HOME`) within a per-pass byte budget.
//!
//! Grok rewrites a usage.json document per session. Its turn IDs survive forks.
//!
//! ## Account attribution
//! - **Grok**: credit each turn and model to the account signed in at read time.
//! - **Codex**: uses `creator_account_id` from the rollout's first `session_meta`, hashed with
//!   `quota::account_key("codex", id)`. Older rollouts without `creator_account_id` fall back to
//!   the currently signed-in account in `auth.json`.
//! - **Claude Code**: transcripts do not record which account made a request, so records are
//!   attributed at read time to the Claude Code account currently signed in on this machine
//!   (`quota::current_claude_account_key()`). With 60 s scans that matches use time for live
//!   sessions; initial backfill (up to 8 days) is attributed to the current account (accepted
//!   approximation).
//! - When no account is known, an empty account key `""` is emitted; the server reports those
//!   under `unattributed`.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use aoc_protocol::wire::{TokenUsageBucket, UsageSpeed, UsageTokensPayload, WireEvent};
use aoc_protocol::Provider;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::adapters::store::{self, EnqueueMeta};
use crate::core::identity::db_path;
use crate::core::quota;
use crate::outbox::schema::{
    open_db, META_TOKEN_BACKFILL_CUTOFF_MS, META_TOKEN_BACKFILL_DONE, META_TOKEN_DEFERRED_FILE,
};
use crate::outbox::store::{
    ensure_token_state_server, meta_delete, meta_get, meta_set, with_write_tx,
    TOKEN_BUCKET_RETRY_THROTTLE_MS,
};
use crate::outbox::time::{ms_to_rfc3339_utc, now_ms};

const SCAN_INTERVAL: Duration = Duration::from_secs(60);
/// Brief initial wait so the quota background thread can populate live profile cache first.
const INITIAL_DELAY: Duration = Duration::from_secs(2);
const BACKFILL_WINDOW_MS: i64 = 8 * 86_400_000;
const RETENTION_WINDOW_MS: i64 = 10 * 86_400_000;
/// Cap how many bytes one scan pass reads so large histories spread over multiple passes and
/// never stall the observer.
pub const DEFAULT_PASS_BYTE_BUDGET: u64 = 16 * 1024 * 1024;
/// Single lines larger than 64 MiB (e.g. giant tool outputs or huge unterminated lines) are
/// skipped by advancing past them without buffering in RAM.
const MAX_LINE_BYTES: usize = 64 * 1024 * 1024;
/// Leading bytes hashed to detect in-place file replacement across platforms (no Unix inodes).
const HEAD_SAMPLE_BYTES: usize = 256;
/// Trailing bytes just before the committed offset hashed to detect same-prefix file rewrites.
const TAIL_SAMPLE_BYTES: usize = 256;
/// Max buckets per `usage.tokens` outbox event.
const OUTBOX_BATCH_ROWS: usize = 500;
/// Claude Code uses this model for local placeholders that never reached the API.
const CLAUDE_SYNTHETIC_MODEL: &str = "<synthetic>";
/// Forks copy and restamp parent history in a burst (0-40ms gaps); genuine child usage follows
/// a model turn (5s+ observed).
const FORK_COPY_MAX_GAP_MS: i64 = 1_000;

/// Stop handle for the background token scanner thread. Dropping it signals shutdown.
pub struct TokenScannerHandle {
    stop: Arc<AtomicBool>,
}

impl Drop for TokenScannerHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Spawn the background token usage scanner thread for the observer daemon.
pub fn spawn_background_scanner(data_dir: PathBuf, server_url: String) -> TokenScannerHandle {
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let _ = std::thread::Builder::new()
        .name("tokens".into())
        .spawn(move || run_background_loop(data_dir, server_url, thread_stop));
    TokenScannerHandle { stop }
}

fn sleep_interruptible(total: Duration, stop: &AtomicBool) -> bool {
    let mut waited = Duration::ZERO;
    let step = Duration::from_millis(500);
    while waited < total {
        if stop.load(Ordering::Relaxed) {
            return true;
        }
        let chunk = (total - waited).min(step);
        std::thread::sleep(chunk);
        waited += chunk;
    }
    stop.load(Ordering::Relaxed)
}

/// Verify the token-state destination server (failing closed on error so we never scan or enqueue
/// into the wrong destination) and run one incremental scan pass.
fn run_background_pass(
    conn: &Connection,
    server_url: &str,
    server_checked: &mut bool,
    cfg: &ScanConfig,
) -> Result<ScanSummary, String> {
    if !*server_checked {
        let cleared = ensure_token_state_server(conn, server_url)?;
        if cleared {
            tracing::info!(
                server = %server_url,
                "server URL changed; cleared previous local token usage state"
            );
        }
        *server_checked = true;
    }
    scan_pass(conn, cfg)
}

fn run_background_loop(data_dir: PathBuf, server_url: String, stop: Arc<AtomicBool>) {
    crate::core::platform::lower_thread_priority();
    if sleep_interruptible(INITIAL_DELAY, &stop) {
        return;
    }
    let db_file = db_path(&data_dir);
    let mut server_checked = false;
    loop {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        match open_db(&db_file) {
            Ok(conn) => {
                let cfg = ScanConfig::from_env(now_ms());
                match run_background_pass(&conn, &server_url, &mut server_checked, &cfg) {
                    Ok(summary) => {
                        if summary.dirty_buckets_sent > 0 || summary.bytes_read > 0 {
                            tracing::debug!(
                                files_scanned = summary.files_scanned,
                                bytes_read = summary.bytes_read,
                                records_accepted = summary.records_accepted,
                                dirty_buckets_sent = summary.dirty_buckets_sent,
                                "token usage scan pass complete"
                            );
                        }
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "token usage scan pass failed");
                    }
                }
            }
            Err(err) => {
                tracing::warn!(error = %err, "token scanner failed to open observer DB");
            }
        }
        if sleep_interruptible(SCAN_INTERVAL, &stop) {
            return;
        }
    }
}

// ---------------------------------------------------------------------------
// Configuration & scan summary
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ScanConfig {
    pub claude_projects_dir: Option<PathBuf>,
    pub grok_home: Option<PathBuf>,
    pub codex_sessions_dir: Option<PathBuf>,
    pub claude_account: Option<String>,
    /// True when `.credentials.json` changed and the quota module has not yet resolved the
    /// account for the new credential generation; pauses Claude transcript scanning (without
    /// advancing cursors) while Codex scanning continues.
    pub claude_identity_unverified: bool,
    pub codex_fallback_account: Option<String>,
    pub now_ms: i64,
    pub byte_budget: u64,
    pub enqueue_outbox: bool,
}

impl ScanConfig {
    pub fn from_env(now_ms: i64) -> Self {
        let (claude_account, claude_identity_unverified) =
            match quota::current_claude_account_state() {
                quota::ClaudeAccountState::Resolved(acct) => (acct, false),
                quota::ClaudeAccountState::Unverified => (None, true),
            };
        Self {
            claude_projects_dir: claude_projects_dir(),
            grok_home: crate::core::platform::grok_home(),
            codex_sessions_dir: codex_sessions_dir(),
            claude_account,
            claude_identity_unverified,
            codex_fallback_account: quota::current_codex_account_key(),
            now_ms,
            byte_budget: DEFAULT_PASS_BYTE_BUDGET,
            enqueue_outbox: true,
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ScanSummary {
    pub files_scanned: usize,
    pub bytes_read: u64,
    pub records_accepted: usize,
    pub dirty_buckets_sent: usize,
    pub more_remaining: bool,
}

fn claude_projects_dir() -> Option<PathBuf> {
    let base = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| quota::home_dir().map(|h| h.join(".claude")))?;
    Some(base.join("projects"))
}

fn codex_sessions_dir() -> Option<PathBuf> {
    Some(quota::codex_home_dir()?.join("sessions"))
}

// ---------------------------------------------------------------------------
// Core scan orchestration
// ---------------------------------------------------------------------------

/// Run one incremental scan pass: discover recent transcripts, read up to `cfg.byte_budget`
/// bytes outside of any DB write lock, then commit cursors, dedupe updates, bucket totals, and
/// batched `usage.tokens` outbox events in a short SQLite transaction.
pub fn scan_pass(conn: &Connection, cfg: &ScanConfig) -> Result<ScanSummary, String> {
    scan_pass_with_max_line(conn, cfg, MAX_LINE_BYTES)
}

fn scan_pass_with_max_line(
    conn: &Connection,
    cfg: &ScanConfig,
    max_line_bytes: usize,
) -> Result<ScanSummary, String> {
    // Persist the initial backfill cutoff (first-run start minus 8 days) until the backlog is
    // fully read, so records near the 8-day boundary do not age out across multi-pass backfills.
    let backfill_done = meta_get(conn, META_TOKEN_BACKFILL_DONE)?.as_deref() == Some("1");
    let persisted_cutoff = if backfill_done {
        None
    } else {
        meta_get(conn, META_TOKEN_BACKFILL_CUTOFF_MS)?
            .and_then(|v| v.parse::<i64>().ok())
    };
    let cutoff_ms = persisted_cutoff.unwrap_or_else(|| cfg.now_ms.saturating_sub(BACKFILL_WINDOW_MS));
    let prune_cutoff_ms = cfg.now_ms.saturating_sub(RETENTION_WINDOW_MS).min(cutoff_ms);

    let claude_paused = cfg.claude_identity_unverified && cfg.claude_projects_dir.is_some();

    let mut files = Vec::new();
    if !cfg.claude_identity_unverified {
        if let Some(dir) = &cfg.claude_projects_dir {
            discover_files(dir, Provider::ClaudeCode, cutoff_ms, &mut files);
        }
    }
    if let Some(dir) = &cfg.codex_sessions_dir {
        discover_files(dir, Provider::Codex, cutoff_ms, &mut files);
    }
    let grok_account = cfg.grok_home.as_deref().and_then(quota::grok::account);
    if let (Some(home), Some(_)) = (&cfg.grok_home, &grok_account) {
        discover_files(&home.join("agent-host/sessions"), Provider::Grok, cutoff_ms, &mut files);
    }
    // Scan newest files first so live activity reports on pass 1 while backfill catches up.
    files.sort_by(|a, b| b.mtime_ms.cmp(&a.mtime_ms).then_with(|| a.path.cmp(&b.path)));

    // If the previous pass deferred a file because the pass byte budget ran out (e.g. a large
    // line > remaining budget), start this pass with that file so it can never be starved by
    // newer active files.
    if let Some(deferred_path) = meta_get(conn, META_TOKEN_DEFERRED_FILE)? {
        if let Some(pos) = files.iter().position(|f| path_key(&f.path) == deferred_path) {
            let prioritized = files.remove(pos);
            files.insert(0, prioritized);
        }
    }

    let cursors = load_cursors(conn)?;

    let mut remaining_budget = cfg.byte_budget;
    let mut outcomes = Vec::new();
    let mut summary = ScanSummary::default();
    let mut next_deferred_file: Option<String> = None;

    for file in &files {
        let key = path_key(&file.path);
        let existing = cursors.get(&key);
        if let Some(cur) = existing {
            if cur.caught_up && cur.file_size == file.size && cur.mtime_ms == file.mtime_ms {
                continue;
            }
        }
        if remaining_budget == 0 {
            summary.more_remaining = true;
            next_deferred_file = Some(key);
            break;
        }
        let pass_bytes_read = summary.bytes_read;
        match read_and_parse_file(
            file,
            existing,
            &mut remaining_budget,
            pass_bytes_read,
            max_line_bytes,
            cfg.now_ms,
        ) {
            FileReadResult::Skipped => {}
            FileReadResult::BudgetExhausted => {
                summary.more_remaining = true;
                next_deferred_file = Some(key);
                break;
            }
            FileReadResult::Scanned {
                outcome,
                bytes_read,
                budget_exhausted,
            } => {
                summary.bytes_read = summary.bytes_read.saturating_add(bytes_read);
                summary.files_scanned += 1;
                let file_caught_up = outcome.cursor.caught_up;
                if !file_caught_up || budget_exhausted {
                    summary.more_remaining = true;
                }
                outcomes.push(outcome);
                if budget_exhausted {
                    if !file_caught_up {
                        next_deferred_file = Some(key);
                        break;
                    }
                    // This file finished right at budget == 0; continue the loop so the next
                    // un-caught-up file (if any) becomes `next_deferred_file`.
                }
            }
        }
    }

    with_write_tx(conn, "aoc_token_scan", || {
        let claude_acct = cfg.claude_account.as_deref().unwrap_or("");
        let codex_fallback = cfg.codex_fallback_account.as_deref().unwrap_or("");

        for outcome in &outcomes {
            upsert_cursor(conn, &outcome.cursor)?;

            for rec in &outcome.records {
                if rec.timestamp_ms < cutoff_ms {
                    continue;
                }
                let account = match rec.provider {
                    Provider::Grok => grok_account.as_deref().expect("only signed-in Grok homes are scanned"),
                    Provider::ClaudeCode => claude_acct,
                    Provider::Codex => rec.account.as_deref().unwrap_or(codex_fallback),
                };
                if apply_record_to_db(conn, rec, account)? {
                    summary.records_accepted += 1;
                }
            }
        }

        if let Some(ref deferred) = next_deferred_file {
            meta_set(conn, META_TOKEN_DEFERRED_FILE, deferred)?;
        } else if !claude_paused {
            meta_delete(conn, META_TOKEN_DEFERRED_FILE)?;
        }

        if !backfill_done {
            if !summary.more_remaining && !claude_paused {
                meta_set(conn, META_TOKEN_BACKFILL_DONE, "1")?;
                meta_delete(conn, META_TOKEN_BACKFILL_CUTOFF_MS)?;
            } else if persisted_cutoff.is_none() {
                meta_set(conn, META_TOKEN_BACKFILL_CUTOFF_MS, &cutoff_ms.to_string())?;
            }
        }

        if cfg.enqueue_outbox {
            summary.dirty_buckets_sent = flush_dirty_buckets(conn, cfg.now_ms)?;
        }

        prune_old_state(conn, prune_cutoff_ms)?;
        Ok(())
    })?;

    Ok(summary)
}

// ---------------------------------------------------------------------------
// File discovery & incremental reading
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct DiscoveredFile {
    path: PathBuf,
    provider: Provider,
    size: u64,
    mtime_ms: i64,
}

fn discover_files(
    root: &Path,
    provider: Provider,
    cutoff_mtime_ms: i64,
    out: &mut Vec<DiscoveredFile>,
) {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            // Never follow symlinks (avoids loops and unintended reads).
            if ft.is_symlink() {
                continue;
            }
            let path = entry.path();
            if ft.is_dir() {
                if provider != Provider::Grok || dir == root {
                    stack.push(path);
                }
                continue;
            }
            let usage = if provider == Provider::Grok {
                dir != root && entry.file_name() == "usage.json"
            } else {
                path.extension().is_some_and(|e| e == "jsonl")
            };
            if ft.is_file() && usage {
                if let Ok(meta) = entry.metadata() {
                    let mtime_ms = metadata_mtime_ms(&meta);
                    if mtime_ms >= cutoff_mtime_ms {
                        out.push(DiscoveredFile {
                            path,
                            provider,
                            size: meta.len(),
                            mtime_ms,
                        });
                    }
                }
            }
        }
    }
}

fn metadata_mtime_ms(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn path_key(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[derive(Debug, Clone)]
struct FileCursor {
    path: String,
    provider: Provider,
    byte_offset: u64,
    file_size: u64,
    mtime_ms: i64,
    head_hash: Option<String>,
    head_len: u64,
    tail_hash: Option<String>,
    tail_len: u64,
    caught_up: bool,
    /// True while draining the remainder of an oversized (> `max_line_bytes`) line across passes
    /// so every pass remains strictly bounded and the tail is never parsed as JSON.
    skipping_line: bool,
    state_json: Option<String>,
    updated_at_ms: i64,
}

struct FileScanOutcome {
    cursor: FileCursor,
    records: Vec<ParsedRecord>,
}

enum FileReadResult {
    Skipped,
    BudgetExhausted,
    Scanned {
        outcome: FileScanOutcome,
        bytes_read: u64,
        budget_exhausted: bool,
    },
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn hash_tail_before_offset(f: &mut File, offset: u64) -> Option<(Option<String>, u64)> {
    if offset == 0 {
        return Some((None, 0));
    }
    let tail_len = offset.min(TAIL_SAMPLE_BYTES as u64) as usize;
    let start = offset - tail_len as u64;
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = [0u8; TAIL_SAMPLE_BYTES];
    let n = read_exact_or_eof(f, &mut buf[..tail_len]).ok()?;
    if n < tail_len {
        return Some((None, 0));
    }
    Some((Some(sha256_hex(&buf[..n])), n as u64))
}

fn read_and_parse_file(
    file: &DiscoveredFile,
    existing: Option<&FileCursor>,
    remaining_budget: &mut u64,
    pass_bytes_read: u64,
    max_line_bytes: usize,
    now_ms: i64,
) -> FileReadResult {
    let Ok(mut f) = File::open(&file.path) else {
        return FileReadResult::Skipped;
    };
    let Ok(meta) = f.metadata() else {
        return FileReadResult::Skipped;
    };
    if !meta.is_file() {
        return FileReadResult::Skipped;
    }
    let current_size = meta.len();
    let current_mtime = metadata_mtime_ms(&meta);

    // Grok rewrites a complete JSON document. A partial read cannot advance its cursor.
    if file.provider == Provider::Grok {
        if current_size > DEFAULT_PASS_BYTE_BUDGET {
            return FileReadResult::Skipped;
        }
        if current_size > *remaining_budget {
            return FileReadResult::BudgetExhausted;
        }
        let mut bytes = Vec::new();
        if f.take(current_size).read_to_end(&mut bytes).is_err() {
            return FileReadResult::Skipped;
        }
        *remaining_budget -= bytes.len() as u64;
        let Some(records) = parse_grok_usage(&bytes) else {
            return FileReadResult::Skipped;
        };
        let cursor = FileCursor {
            path: path_key(&file.path), provider: file.provider, byte_offset: current_size,
            file_size: current_size, mtime_ms: current_mtime, head_hash: None, head_len: 0,
            tail_hash: None, tail_len: 0, caught_up: true, skipping_line: false,
            state_json: None, updated_at_ms: now_ms,
        };
        return FileReadResult::Scanned {
            outcome: FileScanOutcome { cursor, records },
            bytes_read: bytes.len() as u64, budget_exhausted: *remaining_budget == 0,
        };
    }

    // Read leading bytes to detect replacement/truncation cross-platform.
    let mut head_buf = [0u8; HEAD_SAMPLE_BYTES];
    let Ok(head_read) = read_exact_or_eof(&mut f, &mut head_buf) else {
        return FileReadResult::Skipped;
    };
    let new_head_len = head_read as u64;
    let new_head_hash = if head_read > 0 {
        Some(sha256_hex(&head_buf[..head_read]))
    } else {
        None
    };

    let mut offset = 0u64;
    let mut skipping_line = false;
    let mut codex_state = CodexScanState::default();

    if let Some(cur) = existing {
        let same_head = if cur.head_len == 0 {
            cur.byte_offset == 0
        } else if (cur.head_len as usize) <= head_read {
            cur.head_hash.as_deref() == Some(sha256_hex(&head_buf[..cur.head_len as usize]).as_str())
        } else {
            false
        };
        // Also verify up-to-256 bytes just before the committed offset so a same-prefix rewrite
        // that grows past the old offset is treated as a replacement and rescanned from 0.
        let same_tail = if cur.byte_offset == 0 {
            true
        } else if current_size >= cur.byte_offset && cur.tail_len > 0 && cur.tail_hash.is_some() {
            let tail_len = (cur.tail_len as usize).min(TAIL_SAMPLE_BYTES);
            if cur.byte_offset >= tail_len as u64
                && f.seek(SeekFrom::Start(cur.byte_offset - tail_len as u64)).is_ok()
            {
                let mut tail_buf = [0u8; TAIL_SAMPLE_BYTES];
                match read_exact_or_eof(&mut f, &mut tail_buf[..tail_len]) {
                    Ok(n) if n == tail_len => {
                        cur.tail_hash.as_deref() == Some(sha256_hex(&tail_buf[..n]).as_str())
                    }
                    _ => false,
                }
            } else {
                false
            }
        } else {
            false
        };
        if current_size >= cur.byte_offset && same_head && same_tail {
            offset = cur.byte_offset;
            skipping_line = cur.skipping_line;
            if file.provider == Provider::Codex {
                if let Some(raw) = &cur.state_json {
                    if let Ok(parsed) = serde_json::from_str::<CodexScanState>(raw) {
                        codex_state = parsed;
                    } else {
                        // Corrupt cached state: re-read from 0 so carry-forward state is exact.
                        offset = 0;
                        skipping_line = false;
                    }
                }
            }
        }
    }

    if f.seek(SeekFrom::Start(offset)).is_err() {
        return FileReadResult::Skipped;
    }
    let mut reader = BufReader::with_capacity(64 * 1024, f);
    let mut line_buf = Vec::with_capacity(4096);
    let mut records = Vec::new();
    let mut bytes_consumed_this_file = 0u64;
    let mut caught_up = false;
    let mut budget_exhausted = false;
    let file_id_fallback = path_key(&file.path);

    loop {
        let total_pass_read = pass_bytes_read.saturating_add(bytes_consumed_this_file);
        if *remaining_budget == 0 && total_pass_read > 0 {
            budget_exhausted = true;
            break;
        }
        if skipping_line {
            let drain_limit = if total_pass_read == 0 {
                (*remaining_budget).max(1).min(max_line_bytes as u64) as usize
            } else {
                (*remaining_budget).min(max_line_bytes as u64) as usize
            };
            match drain_oversized_line(&mut reader, drain_limit) {
                Ok(DrainResult::Finished(raw_len)) => {
                    offset = offset.saturating_add(raw_len as u64);
                    let raw_u64 = raw_len as u64;
                    bytes_consumed_this_file = bytes_consumed_this_file.saturating_add(raw_u64);
                    *remaining_budget = remaining_budget.saturating_sub(raw_u64);
                    skipping_line = false;
                    if *remaining_budget == 0 {
                        budget_exhausted = true;
                        break;
                    }
                }
                Ok(DrainResult::Eof(raw_len)) => {
                    offset = offset.saturating_add(raw_len as u64);
                    let raw_u64 = raw_len as u64;
                    bytes_consumed_this_file = bytes_consumed_this_file.saturating_add(raw_u64);
                    *remaining_budget = remaining_budget.saturating_sub(raw_u64);
                    caught_up = true;
                    break;
                }
                Ok(DrainResult::BudgetReached(raw_len)) => {
                    offset = offset.saturating_add(raw_len as u64);
                    let raw_u64 = raw_len as u64;
                    bytes_consumed_this_file = bytes_consumed_this_file.saturating_add(raw_u64);
                    *remaining_budget = remaining_budget.saturating_sub(raw_u64);
                    budget_exhausted = true;
                    break;
                }
                Err(_) => {
                    break;
                }
            }
            continue;
        }

        // Strictly enforce the remaining budget once this pass has already made progress; when
        // 0 bytes have been read so far in the pass, allow one line up to `max_line_bytes`
        // (64 MiB — the only allowed budget overrun) so a deferred large line is always read first.
        let enforce_budget = total_pass_read > 0;
        let budget_limit = (*remaining_budget).min(max_line_bytes as u64) as usize;
        match read_complete_line(
            &mut reader,
            &mut line_buf,
            budget_limit,
            enforce_budget,
            max_line_bytes,
        ) {
            Ok(LineRead::Eof) | Ok(LineRead::Unterminated) => {
                caught_up = true;
                break;
            }
            Ok(LineRead::BudgetExceeded) => {
                budget_exhausted = true;
                break;
            }
            Ok(LineRead::TooLongPartial(raw_len)) => {
                tracing::debug!(
                    path = %file.path.display(),
                    offset,
                    bytes = raw_len,
                    max_line_bytes,
                    "skipping oversized or huge unterminated JSONL line in bounded chunks"
                );
                offset = offset.saturating_add(raw_len as u64);
                let raw_u64 = raw_len as u64;
                bytes_consumed_this_file = bytes_consumed_this_file.saturating_add(raw_u64);
                *remaining_budget = remaining_budget.saturating_sub(raw_u64);
                skipping_line = true;
                if *remaining_budget == 0 {
                    budget_exhausted = true;
                    break;
                }
            }
            Ok(LineRead::Line(raw_len)) => {
                offset = offset.saturating_add(raw_len as u64);
                let raw_u64 = raw_len as u64;
                bytes_consumed_this_file = bytes_consumed_this_file.saturating_add(raw_u64);
                *remaining_budget = remaining_budget.saturating_sub(raw_u64);

                match file.provider {
                    Provider::ClaudeCode => {
                        if contains_subslice(&line_buf, b"\"usage\"") {
                            if let Ok(line_str) = std::str::from_utf8(&line_buf) {
                                records.extend(parse_claude_line(line_str));
                            }
                        }
                    }
                    Provider::Grok => unreachable!("Grok usage is a single document"),
                    Provider::Codex => {
                        if has_codex_marker(&line_buf) {
                            if let Ok(line_str) = std::str::from_utf8(&line_buf) {
                                records.extend(parse_codex_line(
                                    line_str,
                                    &mut codex_state,
                                    &file_id_fallback,
                                ));
                            }
                        }
                    }
                }

                if *remaining_budget == 0 {
                    budget_exhausted = true;
                    break;
                }
            }
            Err(_) => {
                break;
            }
        }
    }

    // If we hit budget before reading even one byte from this file, leave its cursor untouched
    // and defer it to the next pass.
    if budget_exhausted && bytes_consumed_this_file == 0 {
        return FileReadResult::BudgetExhausted;
    }

    // If we stopped due to budget right at EOF, mark caught_up so unchanged files are skipped.
    if !caught_up && offset >= current_size {
        caught_up = true;
        budget_exhausted = false;
    }

    let mut f = reader.into_inner();
    let (new_tail_hash, new_tail_len) = hash_tail_before_offset(&mut f, offset).unwrap_or((None, 0));

    let state_json = if file.provider == Provider::Codex {
        serde_json::to_string(&codex_state).ok()
    } else {
        None
    };

    FileReadResult::Scanned {
        outcome: FileScanOutcome {
            cursor: FileCursor {
                path: file_id_fallback,
                provider: file.provider,
                byte_offset: offset,
                file_size: current_size,
                mtime_ms: current_mtime,
                head_hash: new_head_hash,
                head_len: new_head_len,
                tail_hash: new_tail_hash,
                tail_len: new_tail_len,
                caught_up,
                skipping_line,
                state_json,
                updated_at_ms: now_ms,
            },
            records,
        },
        bytes_read: bytes_consumed_this_file,
        budget_exhausted,
    }
}

fn read_exact_or_eof(f: &mut File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut total = 0;
    while total < buf.len() {
        let n = f.read(&mut buf[total..])?;
        if n == 0 {
            break;
        }
        total += n;
    }
    Ok(total)
}

enum DrainResult {
    Finished(usize),
    Eof(usize),
    BudgetReached(usize),
}

/// Drain up to `max_bytes` of an already-oversized line without buffering in RAM, stopping at
/// the terminating `\n`, EOF, or `max_bytes`.
fn drain_oversized_line(
    reader: &mut BufReader<File>,
    max_bytes: usize,
) -> std::io::Result<DrainResult> {
    let mut consumed = 0usize;
    while consumed < max_bytes {
        let avail = reader.fill_buf()?;
        if avail.is_empty() {
            return Ok(DrainResult::Eof(consumed));
        }
        let allowed = (max_bytes - consumed).min(avail.len());
        if let Some(nl) = avail[..allowed].iter().position(|&b| b == b'\n') {
            let take = nl + 1;
            reader.consume(take);
            return Ok(DrainResult::Finished(consumed + take));
        }
        reader.consume(allowed);
        consumed += allowed;
    }
    Ok(DrainResult::BudgetReached(consumed))
}

enum LineRead {
    Eof,
    Unterminated,
    BudgetExceeded,
    Line(usize),
    /// Line exceeded `max_line_bytes`; consumed exactly `raw_len` (<= `max_line_bytes`) bytes
    /// without buffering the rest, leaving the caller to continue draining in `skipping_line` mode.
    TooLongPartial(usize),
}

/// Read one complete `\n`-terminated line while enforcing both the pass byte budget and the
/// single-line ceiling (`max_line_bytes`, 64 MiB in production) inside the reader.
///
/// - When `enforce_budget` is true, any line longer than `budget_limit` is not read this pass
///   (`LineRead::BudgetExceeded`) so the caller leaves `offset` untouched and defers the file.
/// - Any single line (terminated or unterminated) longer than `max_line_bytes` stops immediately
///   at `max_line_bytes` (`LineRead::TooLongPartial(max_line_bytes)`) so no pass can ever overrun
///   the 64 MiB cap or blow memory; the remainder is drained in bounded chunks via `skipping_line`.
/// - A normal unterminated trailing line (`<= max_line_bytes`) at EOF is not consumed so it can
///   be read once completed.
fn read_complete_line(
    reader: &mut BufReader<File>,
    out: &mut Vec<u8>,
    budget_limit: usize,
    enforce_budget: bool,
    max_line_bytes: usize,
) -> std::io::Result<LineRead> {
    out.clear();
    let mut raw_len = 0usize;

    loop {
        let avail = reader.fill_buf()?;
        if avail.is_empty() {
            return Ok(if raw_len == 0 {
                LineRead::Eof
            } else {
                LineRead::Unterminated
            });
        }
        if let Some(nl) = avail.iter().position(|&b| b == b'\n') {
            let take = nl + 1;
            let total_line_len = raw_len.saturating_add(take);
            if enforce_budget && total_line_len > budget_limit {
                out.clear();
                return Ok(LineRead::BudgetExceeded);
            }
            if total_line_len > max_line_bytes {
                let step = max_line_bytes.saturating_sub(raw_len).min(avail.len());
                reader.consume(step);
                out.clear();
                return Ok(LineRead::TooLongPartial(raw_len.saturating_add(step)));
            }
            out.extend_from_slice(&avail[..nl]);
            reader.consume(take);
            if out.last() == Some(&b'\r') {
                out.pop();
            }
            return Ok(LineRead::Line(total_line_len));
        } else {
            let len = avail.len();
            let next_raw = raw_len.saturating_add(len);
            if enforce_budget && next_raw > budget_limit {
                out.clear();
                return Ok(LineRead::BudgetExceeded);
            }
            if next_raw > max_line_bytes {
                let step = max_line_bytes.saturating_sub(raw_len).min(len);
                reader.consume(step);
                out.clear();
                return Ok(LineRead::TooLongPartial(raw_len.saturating_add(step)));
            }
            out.extend_from_slice(avail);
            reader.consume(len);
            raw_len = next_raw;
        }
    }
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn has_codex_marker(line: &[u8]) -> bool {
    contains_subslice(line, b"\"token_count\"")
        || contains_subslice(line, b"\"token_usage_record\"")
        || contains_subslice(line, b"\"turn_context\"")
        || contains_subslice(line, b"\"thread_settings_applied\"")
        || contains_subslice(line, b"\"session_meta\"")
}

// ---------------------------------------------------------------------------
// Shared parsed record & channel math
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TokenChannels {
    pub uncached_input: u64,
    pub cache_read: u64,
    pub cache_write_5m: u64,
    pub cache_write_1h: u64,
    pub output: u64,
    pub reasoning: u64,
}

/// Raw per-record token maxima stored in `token_dedupe_keys`.
///
/// Storing `cache_creation_total` and `cache_creation_1h` raw (before deriving the 5m/1h split)
/// prevents double counting when an earlier Claude line reports only the total cache creation
/// count and a later line for the same key supplies `ephemeral_1h_input_tokens`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RawTokenCounts {
    pub requests: u32,
    /// The ledger's uncached_input column holds total input for Grok until after merging.
    pub input: u64,
    pub cache_read: u64,
    pub cache_creation_total: u64,
    pub cache_creation_1h: u64,
    pub output: u64,
    pub reasoning: u64,
}

impl RawTokenCounts {
    fn max_with(self, other: Self) -> Self {
        Self {
            requests: self.requests.max(other.requests),
            input: self.input.max(other.input),
            cache_read: self.cache_read.max(other.cache_read),
            cache_creation_total: self.cache_creation_total.max(other.cache_creation_total),
            cache_creation_1h: self.cache_creation_1h.max(other.cache_creation_1h),
            output: self.output.max(other.output),
            reasoning: self.reasoning.max(other.reasoning),
        }
    }

    pub fn to_channels(self, provider: Provider) -> TokenChannels {
        let cache_write_1h = self.cache_creation_1h.min(self.cache_creation_total);
        let cache_write_5m = self.cache_creation_total.saturating_sub(cache_write_1h);
        TokenChannels {
            uncached_input: if provider == Provider::Grok {
                self.input.saturating_sub(self.cache_read).saturating_sub(self.cache_creation_total)
            } else {
                self.input
            },
            cache_read: self.cache_read,
            cache_write_5m,
            cache_write_1h,
            output: self.output,
            reasoning: self.reasoning,
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct SignedChannelDelta {
    uncached_input: i64,
    cache_read: i64,
    cache_write_5m: i64,
    cache_write_1h: i64,
    output: i64,
    reasoning: i64,
}

impl SignedChannelDelta {
    fn diff(next: TokenChannels, prev: TokenChannels) -> Self {
        Self {
            uncached_input: (next.uncached_input as i64).saturating_sub(prev.uncached_input as i64),
            cache_read: (next.cache_read as i64).saturating_sub(prev.cache_read as i64),
            cache_write_5m: (next.cache_write_5m as i64).saturating_sub(prev.cache_write_5m as i64),
            cache_write_1h: (next.cache_write_1h as i64).saturating_sub(prev.cache_write_1h as i64),
            output: (next.output as i64).saturating_sub(prev.output as i64),
            reasoning: (next.reasoning as i64).saturating_sub(prev.reasoning as i64),
        }
    }

    fn from_channels(ch: TokenChannels) -> Self {
        Self {
            uncached_input: ch.uncached_input as i64,
            cache_read: ch.cache_read as i64,
            cache_write_5m: ch.cache_write_5m as i64,
            cache_write_1h: ch.cache_write_1h as i64,
            output: ch.output as i64,
            reasoning: ch.reasoning as i64,
        }
    }

    fn is_zero(self) -> bool {
        self.uncached_input == 0
            && self.cache_read == 0
            && self.cache_write_5m == 0
            && self.cache_write_1h == 0
            && self.output == 0
            && self.reasoning == 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedRecord {
    pub provider: Provider,
    pub timestamp_ms: i64,
    pub model: String,
    pub speed: UsageSpeed,
    /// Per-record account key when known from the transcript itself (Codex `session_meta`).
    pub account: Option<String>,
    pub raw: RawTokenCounts,
    pub dedupe_key: Option<String>,
}

/// Floor an epoch-millisecond timestamp to the start of its UTC minute.
pub fn floor_minute_ms(ts_ms: i64) -> i64 {
    ts_ms.div_euclid(60_000) * 60_000
}

fn token_count(value: Option<&Value>) -> u64 {
    let Some(v) = value else {
        return 0;
    };
    if let Some(u) = v.as_u64() {
        return u;
    }
    if let Some(f) = v.as_f64() {
        if f.is_finite() && f > 0.0 {
            return f.trunc() as u64;
        }
    }
    0
}

/// Parse an RFC 3339 timestamp (`Z`/`z` or `±HH:MM` offset, optional fractional seconds) to epoch ms.
pub fn parse_rfc3339_ms(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.len() < 20 {
        return None;
    }
    let (body, offset_secs) = if let Some(b) = s.strip_suffix('Z').or_else(|| s.strip_suffix('z')) {
        (b, 0i64)
    } else {
        let len = s.len();
        if len < 25 {
            return None;
        }
        let tz = &s[len - 6..];
        let sign = match tz.as_bytes()[0] {
            b'+' => 1i64,
            b'-' => -1i64,
            _ => return None,
        };
        if tz.as_bytes()[3] != b':' {
            return None;
        }
        let oh = parse_digits(&tz[1..3], 2)?;
        let om = parse_digits(&tz[4..6], 2)?;
        if oh > 23 || om > 59 {
            return None;
        }
        (&s[..len - 6], sign * (oh * 3_600 + om * 60))
    };

    let (date, time) = body.split_once('T').or_else(|| body.split_once('t'))?;
    let d: Vec<&str> = date.split('-').collect();
    let (hms, frac) = match time.split_once('.') {
        Some((h, f)) if !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()) => (h, f),
        Some(_) => return None,
        None => (time, ""),
    };
    let t: Vec<&str> = hms.split(':').collect();
    if d.len() != 3 || t.len() != 3 {
        return None;
    }
    let (year, month, day) = (
        parse_digits(d[0], 4)?,
        parse_digits(d[1], 2)?,
        parse_digits(d[2], 2)?,
    );
    let (h, m, sec) = (
        parse_digits(t[0], 2)?,
        parse_digits(t[1], 2)?,
        parse_digits(t[2], 2)?,
    );
    if year < 1970 || !(1..=12).contains(&month) || !(1..=31).contains(&day) || h > 23 || m > 59 || sec > 59 {
        return None;
    }
    let ms: i64 = format!("{:0<3}", &frac[..frac.len().min(3)]).parse().ok()?;
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let local_ms = ((days * 86_400 + h * 3_600 + m * 60 + sec) * 1_000) + ms;
    // Reject impossible calendar dates (e.g. Feb 31 rolls into March).
    if ms_to_rfc3339_utc(local_ms).get(..10) != Some(date) {
        return None;
    }
    Some(local_ms - offset_secs * 1_000)
}

fn parse_digits(part: &str, len: usize) -> Option<i64> {
    (part.len() == len && part.bytes().all(|b| b.is_ascii_digit()))
        .then(|| part.parse().ok())
        .flatten()
}

// ---------------------------------------------------------------------------
// Grok repeats the original turn ids in forks and resumed sessions.
fn parse_grok_usage(bytes: &[u8]) -> Option<Vec<ParsedRecord>> {
    let doc: Value = serde_json::from_slice(bytes).ok()?;
    let mut out = Vec::new();
    for turn in doc["turns"].as_array()? {
        let (Some(id), Some(timestamp_ms), Some(models)) = (
            turn["turnId"].as_str().filter(|id| !id.is_empty()),
            turn["endedAt"].as_str().and_then(parse_rfc3339_ms),
            turn["modelUsage"].as_object(),
        ) else {
            continue;
        };
        for (model, usage) in models {
            let Some(requests) = usage["modelCalls"].as_u64().and_then(|v| u32::try_from(v).ok()) else {
                continue;
            };
            if model.is_empty() || requests == 0 {
                continue;
            }
            let read = token_count(usage.get("cachedReadTokens"));
            let created = token_count(usage.get("cacheCreationTokens"));
            let output = token_count(usage.get("outputTokens"));
            out.push(ParsedRecord {
                provider: Provider::Grok,
                timestamp_ms,
                model: model.clone(),
                speed: UsageSpeed::Standard,
                account: None,
                dedupe_key: Some(format!("grok:{}:{id}:{model}", id.len())),
                raw: RawTokenCounts {
                    requests,
                    input: token_count(usage.get("inputTokens")),
                    cache_read: read,
                    cache_creation_total: created,
                    cache_creation_1h: 0,
                    output,
                    reasoning: token_count(usage.get("reasoningTokens")).min(output),
                },
            });
        }
    }
    Some(out)
}

// Claude Code parser (rules ported from T3 Code's claudeUsage.ts, MIT)
// ---------------------------------------------------------------------------

fn claude_raw_cache_creation(usage: &serde_json::Map<String, Value>) -> (u64, u64) {
    let total = token_count(usage.get("cache_creation_input_tokens"));
    let raw_1h = usage
        .get("cache_creation")
        .and_then(Value::as_object)
        .map(|split| token_count(split.get("ephemeral_1h_input_tokens")))
        .unwrap_or(0);
    (total, raw_1h)
}

/// Parse one Claude Code JSONL transcript line into 0 or more usage records.
///
/// Claude repeats a message's `dedupeKey` across assistant content blocks (and across files for
/// resumed sessions), with later lines carrying larger counts. Callers count each key once using
/// the maximum of each channel.
pub fn parse_claude_line(line: &str) -> Vec<ParsedRecord> {
    let Ok(parsed) = serde_json::from_str::<Value>(line) else {
        return Vec::new();
    };
    let Some(record) = parsed.as_object() else {
        return Vec::new();
    };
    if record.get("type").and_then(Value::as_str) != Some("assistant") {
        return Vec::new();
    }
    let Some(message) = record.get("message").and_then(Value::as_object) else {
        return Vec::new();
    };
    let Some(usage) = message.get("usage").and_then(Value::as_object) else {
        return Vec::new();
    };
    let Some(timestamp_ms) = record
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(parse_rfc3339_ms)
    else {
        return Vec::new();
    };
    let model = message
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("");
    if model.is_empty() || model == CLAUDE_SYNTHETIC_MODEL {
        return Vec::new();
    }

    let message_id = message.get("id").and_then(Value::as_str);
    let request_id = record.get("requestId").and_then(Value::as_str);
    let base_dedupe_key = match (message_id, request_id) {
        // TODO(review2 #8): assign a stable fallback dedupe identity for ID-less Claude records.
        (None, None) => None,
        (m, r) => Some(format!("claude:{}:{}", m.unwrap_or(""), r.unwrap_or(""))),
    };

    let speed = if usage.get("speed").and_then(Value::as_str) == Some("fast") {
        UsageSpeed::Fast
    } else {
        UsageSpeed::Standard
    };

    let (cache_creation_total, cache_creation_1h) = claude_raw_cache_creation(usage);
    let executor = ParsedRecord {
        provider: Provider::ClaudeCode,
        timestamp_ms,
        model: model.to_string(),
        speed,
        account: None,
        raw: RawTokenCounts {
            requests: 1,
            input: token_count(usage.get("input_tokens")),
            cache_read: token_count(usage.get("cache_read_input_tokens")),
            cache_creation_total,
            cache_creation_1h,
            output: token_count(usage.get("output_tokens")),
            // Anthropic folds thinking tokens into output and does not break them out.
            reasoning: 0,
        },
        dedupe_key: base_dedupe_key.clone(),
    };

    // Top-level `usage` is the executor's alone. Advisor calls run on another model at its own
    // rates and appear only in `iterations`, so each one is its own record under that model.
    let mut records = vec![executor];
    if let Some(iterations) = usage.get("iterations").and_then(Value::as_array) {
        for (index, item) in iterations.iter().enumerate() {
            let Some(advisor) = item.as_object() else {
                continue;
            };
            if advisor.get("type").and_then(Value::as_str) != Some("advisor_message") {
                continue;
            }
            let advisor_model = advisor.get("model").and_then(Value::as_str).unwrap_or("");
            if advisor_model.is_empty() || advisor_model == CLAUDE_SYNTHETIC_MODEL {
                continue;
            }
            let (adv_total, adv_1h) = claude_raw_cache_creation(advisor);
            records.push(ParsedRecord {
                provider: Provider::ClaudeCode,
                timestamp_ms,
                model: advisor_model.to_string(),
                speed,
                account: None,
                raw: RawTokenCounts {
                    requests: 1,
                    input: token_count(advisor.get("input_tokens")),
                    cache_read: token_count(advisor.get("cache_read_input_tokens")),
                    cache_creation_total: adv_total,
                    cache_creation_1h: adv_1h,
                    output: token_count(advisor.get("output_tokens")),
                    reasoning: 0,
                },
                dedupe_key: base_dedupe_key
                    .as_ref()
                    .map(|k| format!("{k}:advisor:{index}")),
            });
        }
    }

    records
}

// ---------------------------------------------------------------------------
// Codex parser (rules ported from T3 Code's codexUsage.ts, MIT)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct CodexTokenUsage {
    input_tokens: u64,
    cached_input_tokens: u64,
    cache_write_input_tokens: u64,
    output_tokens: u64,
    reasoning_output_tokens: u64,
    total_tokens: u64,
}

impl CodexTokenUsage {
    fn is_valid(self) -> bool {
        let Some(cache_sum) = self
            .cached_input_tokens
            .checked_add(self.cache_write_input_tokens)
        else {
            return false;
        };
        let Some(io_sum) = self.input_tokens.checked_add(self.output_tokens) else {
            return false;
        };
        cache_sum <= self.input_tokens
            && self.reasoning_output_tokens <= self.output_tokens
            && self.total_tokens >= io_sum
    }

    fn checked_add(self, other: Self) -> Option<Self> {
        let u = Self {
            input_tokens: self.input_tokens.checked_add(other.input_tokens)?,
            cached_input_tokens: self
                .cached_input_tokens
                .checked_add(other.cached_input_tokens)?,
            cache_write_input_tokens: self
                .cache_write_input_tokens
                .checked_add(other.cache_write_input_tokens)?,
            output_tokens: self.output_tokens.checked_add(other.output_tokens)?,
            reasoning_output_tokens: self
                .reasoning_output_tokens
                .checked_add(other.reasoning_output_tokens)?,
            total_tokens: self.total_tokens.checked_add(other.total_tokens)?,
        };
        u.is_valid().then_some(u)
    }

    fn checked_sub(self, other: Self) -> Option<Self> {
        let u = Self {
            input_tokens: self.input_tokens.checked_sub(other.input_tokens)?,
            cached_input_tokens: self
                .cached_input_tokens
                .checked_sub(other.cached_input_tokens)?,
            cache_write_input_tokens: self
                .cache_write_input_tokens
                .checked_sub(other.cache_write_input_tokens)?,
            output_tokens: self.output_tokens.checked_sub(other.output_tokens)?,
            reasoning_output_tokens: self
                .reasoning_output_tokens
                .checked_sub(other.reasoning_output_tokens)?,
            total_tokens: self.total_tokens.checked_sub(other.total_tokens)?,
        };
        u.is_valid().then_some(u)
    }

    fn any_field_less_than(self, other: Self) -> bool {
        self.input_tokens < other.input_tokens
            || self.cached_input_tokens < other.cached_input_tokens
            || self.cache_write_input_tokens < other.cache_write_input_tokens
            || self.output_tokens < other.output_tokens
            || self.reasoning_output_tokens < other.reasoning_output_tokens
            || self.total_tokens < other.total_tokens
    }

    fn diff_equals(self, prev: Self, expected: Self) -> bool {
        self.input_tokens.checked_sub(prev.input_tokens) == Some(expected.input_tokens)
            && self.cached_input_tokens.checked_sub(prev.cached_input_tokens)
                == Some(expected.cached_input_tokens)
            && self
                .cache_write_input_tokens
                .checked_sub(prev.cache_write_input_tokens)
                == Some(expected.cache_write_input_tokens)
            && self.output_tokens.checked_sub(prev.output_tokens) == Some(expected.output_tokens)
            && self
                .reasoning_output_tokens
                .checked_sub(prev.reasoning_output_tokens)
                == Some(expected.reasoning_output_tokens)
            && self.total_tokens.checked_sub(prev.total_tokens) == Some(expected.total_tokens)
    }

    fn to_raw_counts(self) -> RawTokenCounts {
        // Codex reports `input_tokens` inclusive of cached and cache-write tokens.
        // Reasoning tokens are already inside `output_tokens` and kept informational only.
        RawTokenCounts {
            requests: 1,
            input: self
                .input_tokens
                .saturating_sub(self.cached_input_tokens)
                .saturating_sub(self.cache_write_input_tokens),
            cache_read: self.cached_input_tokens,
            cache_creation_total: self.cache_write_input_tokens,
            cache_creation_1h: 0,
            output: self.output_tokens,
            reasoning: self.reasoning_output_tokens,
        }
    }
}

fn non_negative_int(v: &Value) -> Option<u64> {
    if let Some(u) = v.as_u64() {
        return Some(u);
    }
    if let Some(f) = v.as_f64() {
        if f.is_finite() && f >= 0.0 && f.fract() == 0.0 && f <= (u64::MAX as f64) {
            return Some(f as u64);
        }
    }
    None
}

fn read_codex_token_usage(value: Option<&Value>) -> Option<CodexTokenUsage> {
    let raw = value?.as_object()?;
    let input = non_negative_int(raw.get("input_tokens")?)?;
    let output = non_negative_int(raw.get("output_tokens")?)?;
    let opt = |key: &str, default: u64| -> Option<u64> {
        match raw.get(key) {
            None => Some(default),
            Some(v) => non_negative_int(v),
        }
    };
    let usage = CodexTokenUsage {
        input_tokens: input,
        cached_input_tokens: opt("cached_input_tokens", 0)?,
        cache_write_input_tokens: opt("cache_write_input_tokens", 0)?,
        output_tokens: output,
        reasoning_output_tokens: opt("reasoning_output_tokens", 0)?,
        total_tokens: opt("total_tokens", input.checked_add(output)?)?,
    };
    usage.is_valid().then_some(usage)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CodexUnreportedRequest {
    timestamp_ms: i64,
    model: String,
    speed: UsageSpeed,
    usage: CodexTokenUsage,
}

/// Per-file Codex rollout parser state persisted alongside the file cursor.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodexScanState {
    model: String,
    speed: UsageSpeed,
    session_id: String,
    /// Hashed account key from the first `session_meta`'s creator account, if present.
    account: Option<String>,
    last_usage_signature: Option<CodexTokenUsage>,
    last_cumulative_usage: Option<CodexTokenUsage>,
    sequence_start_signature: Option<(i64, CodexTokenUsage)>,
    latest_cumulative_at_ms: Option<i64>,
    #[serde(default)]
    unreported_requests: Vec<CodexUnreportedRequest>,
    #[serde(default)]
    request_ledger_active: bool,
    saw_session_meta: bool,
    suppressing_fork_copies: bool,
    fork_copy_anchor_ms: i64,
}

impl Default for CodexScanState {
    fn default() -> Self {
        Self {
            model: String::new(),
            speed: UsageSpeed::Standard,
            session_id: String::new(),
            account: None,
            last_usage_signature: None,
            last_cumulative_usage: None,
            sequence_start_signature: None,
            latest_cumulative_at_ms: None,
            unreported_requests: Vec::new(),
            request_ledger_active: false,
            saw_session_meta: false,
            suppressing_fork_copies: false,
            fork_copy_anchor_ms: 0,
        }
    }
}

fn date_codex_baseline(state: &mut CodexScanState, timestamp_ms: i64) {
    state.latest_cumulative_at_ms = Some(
        state
            .latest_cumulative_at_ms
            .map_or(timestamp_ms, |prev| prev.max(timestamp_ms)),
    );
}

fn rebase_codex_usage(state: &mut CodexScanState, cumulative: CodexTokenUsage, timestamp_ms: i64) {
    state.last_cumulative_usage = Some(cumulative);
    date_codex_baseline(state, timestamp_ms);
    state.unreported_requests.clear();
    if cumulative.input_tokens + cumulative.output_tokens == 0 {
        state.sequence_start_signature = None;
    }
}

fn advance_codex_usage(
    previous: Option<CodexTokenUsage>,
    last: CodexTokenUsage,
) -> Option<CodexTokenUsage> {
    match previous {
        Some(prev) => prev.checked_add(last),
        None => last.is_valid().then_some(last),
    }
}

/// An interrupted turn can end before a snapshot reports its last request. Bill those requests
/// only when the `token_usage_record`s since the previous snapshot explain the whole gap; `last`
/// is the final one.
fn unreported_requests(
    previous: Option<CodexTokenUsage>,
    cumulative: CodexTokenUsage,
    last: CodexTokenUsage,
    pending: &[CodexUnreportedRequest],
) -> Option<Vec<CodexUnreportedRequest>> {
    let prev = previous?;
    if pending.is_empty() {
        return None;
    }
    let mut sum = CodexTokenUsage {
        input_tokens: 0,
        cached_input_tokens: 0,
        cache_write_input_tokens: 0,
        output_tokens: 0,
        reasoning_output_tokens: 0,
        total_tokens: 0,
    };
    for req in pending {
        sum = sum.checked_add(req.usage)?;
    }
    if !cumulative.diff_equals(prev, sum) {
        return None;
    }
    let final_req = pending.last()?;
    let remainder = final_req.usage.checked_sub(last)?;
    let mut out = Vec::with_capacity(pending.len());
    for req in &pending[..pending.len() - 1] {
        if req.usage.input_tokens + req.usage.output_tokens > 0 {
            out.push(req.clone());
        }
    }
    if remainder.input_tokens + remainder.output_tokens > 0 {
        out.push(CodexUnreportedRequest {
            timestamp_ms: final_req.timestamp_ms,
            model: final_req.model.clone(),
            speed: final_req.speed,
            usage: remainder,
        });
    }
    Some(out)
}

fn is_forked_session_meta(payload: &serde_json::Map<String, Value>) -> bool {
    if payload
        .get("forked_from_id")
        .and_then(Value::as_str)
        .is_some()
    {
        return true;
    }
    payload
        .get("source")
        .and_then(Value::as_object)
        .and_then(|s| s.get("subagent"))
        .and_then(Value::as_object)
        .and_then(|s| s.get("thread_spawn"))
        .and_then(Value::as_object)
        .and_then(|s| s.get("parent_thread_id"))
        .and_then(Value::as_str)
        .is_some()
}

fn is_fork_copy(state: &mut CodexScanState, timestamp_ms: i64) -> bool {
    if !state.suppressing_fork_copies {
        return false;
    }
    if timestamp_ms - state.fork_copy_anchor_ms < FORK_COPY_MAX_GAP_MS {
        state.fork_copy_anchor_ms = timestamp_ms;
        return true;
    }
    state.suppressing_fork_copies = false;
    state.last_usage_signature = None;
    false
}

fn codex_speed(service_tier: Option<&str>) -> UsageSpeed {
    match service_tier {
        Some("priority") | Some("fast") => UsageSpeed::Fast,
        Some("ultrafast") => UsageSpeed::Ultrafast,
        _ => UsageSpeed::Standard,
    }
}

fn codex_snap_dedupe_key(
    session_key: &str,
    timestamp_ms: i64,
    usage: CodexTokenUsage,
    cumulative: Option<CodexTokenUsage>,
    tag: &str,
) -> String {
    match cumulative {
        Some(c) => format!(
            "codex:{tag}:{session_key}:{timestamp_ms}:{}:{}:{}:{}:{}:{}:{}",
            usage.input_tokens,
            usage.cached_input_tokens,
            usage.cache_write_input_tokens,
            usage.output_tokens,
            usage.reasoning_output_tokens,
            c.input_tokens,
            c.output_tokens,
        ),
        None => format!(
            "codex:{tag}:{session_key}:{timestamp_ms}:{}:{}:{}:{}:{}",
            usage.input_tokens,
            usage.cached_input_tokens,
            usage.cache_write_input_tokens,
            usage.output_tokens,
            usage.reasoning_output_tokens,
        ),
    }
}

fn codex_record(
    state: &CodexScanState,
    timestamp_ms: i64,
    model: String,
    speed: UsageSpeed,
    usage: CodexTokenUsage,
    dedupe_key: Option<String>,
) -> ParsedRecord {
    ParsedRecord {
        provider: Provider::Codex,
        timestamp_ms,
        model,
        speed,
        account: state.account.clone(),
        raw: usage.to_raw_counts(),
        dedupe_key,
    }
}

/// Parse one Codex rollout JSONL line, updating `state` in place.
pub fn parse_codex_line(
    line: &str,
    state: &mut CodexScanState,
    file_id_fallback: &str,
) -> Vec<ParsedRecord> {
    let Ok(parsed) = serde_json::from_str::<Value>(line) else {
        return Vec::new();
    };
    let Some(record) = parsed.as_object() else {
        return Vec::new();
    };
    let Some(payload) = record.get("payload").and_then(Value::as_object) else {
        return Vec::new();
    };
    let record_type = record.get("type").and_then(Value::as_str).unwrap_or("");
    let payload_type = payload.get("type").and_then(Value::as_str).unwrap_or("");

    if record_type == "session_meta" {
        // Only the first meta identifies this session; copied ancestor metas would misattribute
        // later records.
        if state.saw_session_meta {
            return Vec::new();
        }
        state.saw_session_meta = true;
        if let Some(id) = payload
            .get("id")
            .or_else(|| payload.get("session_id"))
            .and_then(Value::as_str)
        {
            state.session_id = id.to_string();
        }
        if let Some(creator) = payload
            .get("creator_account_id")
            .or_else(|| payload.get("account_id"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            state.account = Some(quota::account_key("codex", creator));
        }
        if let Some(meta_ts) = record
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(parse_rfc3339_ms)
        {
            if is_forked_session_meta(payload) {
                state.suppressing_fork_copies = true;
                state.fork_copy_anchor_ms = meta_ts;
            }
        }
        return Vec::new();
    }

    if record_type == "turn_context" {
        state.request_ledger_active = false;
        if let Some(model) = payload.get("model").and_then(Value::as_str) {
            state.model = model.to_string();
        }
        return Vec::new();
    }

    // Request ledgers include spending that context snapshots can omit.
    if record_type == "token_usage_record" {
        let Some(timestamp_ms) = record
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(parse_rfc3339_ms)
        else {
            return Vec::new();
        };
        let Some(usage) = read_codex_token_usage(payload.get("usage")) else {
            return Vec::new();
        };
        if state.model.is_empty() {
            return Vec::new();
        }
        if is_fork_copy(state, timestamp_ms) {
            return Vec::new();
        }
        if let Some(response_id) = payload
            .get("response_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            let pending = std::mem::take(&mut state.unreported_requests);
            state.request_ledger_active = true;
            for req in &pending {
                state.last_cumulative_usage =
                    advance_codex_usage(state.last_cumulative_usage, req.usage);
            }
            state.last_cumulative_usage = advance_codex_usage(state.last_cumulative_usage, usage);
            date_codex_baseline(state, timestamp_ms);

            let session_key = if state.session_id.is_empty() {
                file_id_fallback
            } else {
                state.session_id.as_str()
            };

            let mut out = Vec::with_capacity(pending.len() + 1);
            for (idx, req) in pending.into_iter().enumerate() {
                let dk = codex_snap_dedupe_key(
                    session_key,
                    req.timestamp_ms,
                    req.usage,
                    None,
                    &format!("pend{idx}"),
                );
                out.push(codex_record(
                    state,
                    req.timestamp_ms,
                    req.model,
                    req.speed,
                    req.usage,
                    Some(dk),
                ));
            }
            let dk = format!("codex:resp:{}:{response_id}", state.session_id);
            out.push(codex_record(
                state,
                timestamp_ms,
                state.model.clone(),
                state.speed,
                usage,
                Some(dk),
            ));
            return out;
        }
        state.request_ledger_active = false;
        state.unreported_requests.push(CodexUnreportedRequest {
            timestamp_ms,
            model: state.model.clone(),
            speed: state.speed,
            usage,
        });
        return Vec::new();
    }

    if payload_type == "thread_settings_applied" {
        if let Some(settings) = payload.get("thread_settings").and_then(Value::as_object) {
            state.speed = codex_speed(settings.get("service_tier").and_then(Value::as_str));
        }
        return Vec::new();
    }

    if payload_type != "token_count" {
        return Vec::new();
    }

    let Some(info) = payload.get("info").and_then(Value::as_object) else {
        return Vec::new();
    };
    let Some(timestamp_ms) = record
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(parse_rfc3339_ms)
    else {
        return Vec::new();
    };
    if state.model.is_empty() {
        return Vec::new();
    }

    let last = read_codex_token_usage(info.get("last_token_usage"));
    let raw_cumulative = info.get("total_token_usage");
    let has_cumulative = raw_cumulative.is_some_and(|v| !v.is_null());
    let cumulative = if has_cumulative {
        read_codex_token_usage(raw_cumulative)
    } else {
        None
    };

    if is_fork_copy(state, timestamp_ms) {
        // Copied history is already billed in the parent, but establishes the child's baseline.
        if let Some(cum) = cumulative {
            rebase_codex_usage(state, cum, timestamp_ms);
        } else if !has_cumulative {
            if let Some(l) = last {
                if state.last_usage_signature != Some(l) {
                    state.last_cumulative_usage =
                        advance_codex_usage(state.last_cumulative_usage, l);
                    date_codex_baseline(state, timestamp_ms);
                }
            }
        }
        state.last_usage_signature = last;
        return Vec::new();
    }

    // Context snapshots can rewind on resume and omit compaction spending; identified requests are
    // authoritative.
    // TODO(review #6): reconcile provisional `token_count` snapshots emitted before an identified
    // `token_usage_record` arrives in the same turn (deferred; measured zero on real data, shared with T3).
    if state.request_ledger_active {
        if let Some(cum) = cumulative {
            rebase_codex_usage(state, cum, timestamp_ms);
        }
        return Vec::new();
    }

    let previous = state.last_cumulative_usage;
    let latest_cumulative_at_ms = state.latest_cumulative_at_ms;
    let pending = state.unreported_requests.clone();
    // A valid snapshot remains the next baseline even when its paired request is malformed.
    if let Some(cum) = cumulative {
        rebase_codex_usage(state, cum, timestamp_ms);
    }
    let Some(last) = last else {
        return Vec::new();
    };
    if has_cumulative && cumulative.is_none() {
        return Vec::new();
    }

    // Zero-component counters report context size, not a request.
    if last.input_tokens + last.output_tokens == 0 {
        state.last_usage_signature = None;
        return Vec::new();
    }

    if cumulative.is_some() && previous.is_some() && cumulative == previous {
        return Vec::new();
    }

    if last.total_tokens != last.input_tokens + last.output_tokens {
        return Vec::new();
    }

    let mut unreported = Vec::new();
    if let Some(cum) = cumulative {
        let restarted = cum == last;
        let sequence_start = (timestamp_ms, last);
        if restarted && state.sequence_start_signature == Some(sequence_start) {
            state.last_cumulative_usage = previous;
            if latest_cumulative_at_ms.is_none() {
                state.latest_cumulative_at_ms = None;
            }
            return Vec::new();
        }
        let lowered = previous.is_some_and(|p| cum.any_field_less_than(p));
        let rewound = lowered && latest_cumulative_at_ms.is_some_and(|t| timestamp_ms > t);
        let reconciled = if previous.is_none() || rewound {
            cum.checked_sub(last).is_some()
        } else {
            cum.diff_equals(previous.unwrap(), last)
        };
        if !restarted && !reconciled {
            match unreported_requests(previous, cum, last, &pending) {
                Some(bridged) => unreported = bridged,
                None => {
                    let replayed = latest_cumulative_at_ms.is_some_and(|t| {
                        timestamp_ms < t
                            || (timestamp_ms == t
                                && lowered
                                && cum.input_tokens + cum.output_tokens > 0)
                    });
                    if replayed {
                        state.last_cumulative_usage = previous;
                        state.unreported_requests = pending;
                    }
                    return Vec::new();
                }
            }
        }
        if restarted {
            state.sequence_start_signature = Some(sequence_start);
        }
    } else {
        if state.last_usage_signature == Some(last) {
            return Vec::new();
        }
        let Some(advanced) = advance_codex_usage(previous, last) else {
            return Vec::new();
        };
        state.last_cumulative_usage = Some(advanced);
        date_codex_baseline(state, timestamp_ms);
    }
    state.last_usage_signature = Some(last);

    let session_key = if state.session_id.is_empty() {
        file_id_fallback
    } else {
        state.session_id.as_str()
    };

    let mut out = Vec::with_capacity(unreported.len() + 1);
    for (idx, req) in unreported.into_iter().enumerate() {
        let dk = codex_snap_dedupe_key(
            session_key,
            req.timestamp_ms,
            req.usage,
            None,
            &format!("bridge{idx}"),
        );
        out.push(codex_record(
            state,
            req.timestamp_ms,
            req.model,
            req.speed,
            req.usage,
            Some(dk),
        ));
    }
    let dk = codex_snap_dedupe_key(session_key, timestamp_ms, last, cumulative, "snap");
    out.push(codex_record(
        state,
        timestamp_ms,
        state.model.clone(),
        state.speed,
        last,
        Some(dk),
    ));
    out
}

// ---------------------------------------------------------------------------
// SQLite cursor, dedupe, bucket & outbox helpers
// ---------------------------------------------------------------------------

fn provider_str(p: Provider) -> &'static str {
    match p {
        Provider::ClaudeCode => "claude_code",
        Provider::Codex => "codex",
        Provider::Grok => "grok",
    }
}

fn parse_provider_str(s: &str) -> Option<Provider> {
    match s {
        "claude_code" => Some(Provider::ClaudeCode),
        "codex" => Some(Provider::Codex),
        "grok" => Some(Provider::Grok),
        _ => None,
    }
}

fn parse_speed_str(s: &str) -> UsageSpeed {
    match s {
        "fast" => UsageSpeed::Fast,
        "ultrafast" => UsageSpeed::Ultrafast,
        _ => UsageSpeed::Standard,
    }
}

fn load_cursors(conn: &Connection) -> Result<HashMap<String, FileCursor>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT path, provider, byte_offset, file_size, mtime_ms, head_hash, head_len, \
                    tail_hash, tail_len, caught_up, skipping_line, state_json, updated_at_ms \
             FROM token_file_cursors",
        )
        .map_err(|e| format!("load_cursors prepare failed: {e}"))?;

    let rows = stmt
        .query_map([], |row| {
            let prov_raw: String = row.get(1)?;
            Ok((
                row.get::<_, String>(0)?,
                prov_raw,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, Option<String>>(7)?,
                row.get::<_, i64>(8)?,
                row.get::<_, i64>(9)?,
                row.get::<_, i64>(10)?,
                row.get::<_, Option<String>>(11)?,
                row.get::<_, i64>(12)?,
            ))
        })
        .map_err(|e| format!("load_cursors query failed: {e}"))?;

    let mut map = HashMap::new();
    for r in rows {
        let (
            path,
            prov_raw,
            offset,
            size,
            mtime,
            head_hash,
            head_len,
            tail_hash,
            tail_len,
            caught_up,
            skipping_line,
            state_json,
            updated,
        ) = r.map_err(|e| format!("load_cursors row failed: {e}"))?;
        let Some(provider) = parse_provider_str(&prov_raw) else {
            continue;
        };
        map.insert(
            path.clone(),
            FileCursor {
                path,
                provider,
                byte_offset: offset.max(0) as u64,
                file_size: size.max(0) as u64,
                mtime_ms: mtime,
                head_hash,
                head_len: head_len.max(0) as u64,
                tail_hash,
                tail_len: tail_len.max(0) as u64,
                caught_up: caught_up != 0,
                skipping_line: skipping_line != 0,
                state_json,
                updated_at_ms: updated,
            },
        );
    }
    Ok(map)
}

fn upsert_cursor(conn: &Connection, cur: &FileCursor) -> Result<(), String> {
    conn.execute(
        "INSERT INTO token_file_cursors \
         (path, provider, byte_offset, file_size, mtime_ms, head_hash, head_len, \
          tail_hash, tail_len, caught_up, skipping_line, state_json, updated_at_ms) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13) \
         ON CONFLICT(path) DO UPDATE SET \
           provider = excluded.provider, \
           byte_offset = excluded.byte_offset, \
           file_size = excluded.file_size, \
           mtime_ms = excluded.mtime_ms, \
           head_hash = excluded.head_hash, \
           head_len = excluded.head_len, \
           tail_hash = excluded.tail_hash, \
           tail_len = excluded.tail_len, \
           caught_up = excluded.caught_up, \
           skipping_line = excluded.skipping_line, \
           state_json = excluded.state_json, \
           updated_at_ms = excluded.updated_at_ms",
        params![
            cur.path,
            provider_str(cur.provider),
            cur.byte_offset as i64,
            cur.file_size as i64,
            cur.mtime_ms,
            cur.head_hash,
            cur.head_len as i64,
            cur.tail_hash,
            cur.tail_len as i64,
            if cur.caught_up { 1i64 } else { 0i64 },
            if cur.skipping_line { 1i64 } else { 0i64 },
            cur.state_json,
            cur.updated_at_ms,
        ],
    )
    .map_err(|e| format!("upsert_cursor failed: {e}"))?;
    Ok(())
}

/// Apply one parsed record through the dedupe ledger into its per-minute bucket.
///
/// For keys already seen, raw channel maxima are merged and the derived 5m/1h cache-write split
/// (`5m = total - 1h`) is recomputed from the merged maxima, then the signed delta is applied to
/// the ORIGINAL bucket where the key was first counted (so growth across minute/account boundaries
/// or a delayed 1h cache-write breakdown never misattributes or double counts).
/// Returns `Ok(true)` if the record contributed a new request or channel change.
fn apply_record_to_db(conn: &Connection, rec: &ParsedRecord, account: &str) -> Result<bool, String> {
    let default_bucket_at_ms = floor_minute_ms(rec.timestamp_ms);
    let default_provider = provider_str(rec.provider).to_string();
    let default_speed = rec.speed.as_str().to_string();

    let (target_bucket_at_ms, target_provider, target_account, target_model, target_speed, delta, req_delta) =
        if let Some(key) = &rec.dedupe_key {
            let prev: Option<(i64, String, String, String, String, RawTokenCounts, i64)> = conn
                .query_row(
                    "SELECT bucket_at_ms, provider, account, model, speed, \
                            uncached_input, cache_read, cache_creation_total, cache_creation_1h, \
                            output, reasoning, seen_at_ms, requests \
                     FROM token_dedupe_keys WHERE dedupe_key = ?1",
                    params![key],
                    |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, String>(3)?,
                            row.get::<_, String>(4)?,
                            RawTokenCounts {
                                requests: row.get(12)?,
                                input: row.get::<_, i64>(5)?.max(0) as u64,
                                cache_read: row.get::<_, i64>(6)?.max(0) as u64,
                                cache_creation_total: row.get::<_, i64>(7)?.max(0) as u64,
                                cache_creation_1h: row.get::<_, i64>(8)?.max(0) as u64,
                                output: row.get::<_, i64>(9)?.max(0) as u64,
                                reasoning: row.get::<_, i64>(10)?.max(0) as u64,
                            },
                            row.get::<_, i64>(11)?,
                        ))
                    },
                )
                .optional()
                .map_err(|e| format!("dedupe query failed: {e}"))?;

            match prev {
                None => {
                    conn.execute(
                        "INSERT INTO token_dedupe_keys \
                         (dedupe_key, bucket_at_ms, provider, account, model, speed, \
                          uncached_input, cache_read, cache_creation_total, cache_creation_1h, \
                          output, reasoning, seen_at_ms, requests) \
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                        params![
                            key,
                            default_bucket_at_ms,
                            default_provider,
                            account,
                            rec.model,
                            default_speed,
                            rec.raw.input as i64,
                            rec.raw.cache_read as i64,
                            rec.raw.cache_creation_total as i64,
                            rec.raw.cache_creation_1h as i64,
                            rec.raw.output as i64,
                            rec.raw.reasoning as i64,
                            rec.timestamp_ms,
                            rec.raw.requests,
                        ],
                    )
                    .map_err(|e| format!("dedupe insert failed: {e}"))?;
                    (
                        default_bucket_at_ms,
                        default_provider,
                        account.to_string(),
                        rec.model.clone(),
                        default_speed,
                        SignedChannelDelta::from_channels(rec.raw.to_channels(rec.provider)),
                        i64::from(rec.raw.requests),
                    )
                }
                Some((
                    orig_bucket_at_ms,
                    orig_provider,
                    orig_account,
                    orig_model,
                    orig_speed,
                    prev_raw,
                    prev_seen,
                )) => {
                    let next_raw = prev_raw.max_with(rec.raw);
                    if next_raw == prev_raw {
                        // TODO(review #13): refresh last-seen time on unchanged duplicates to
                        // protect against restamped copies reappearing after dedupe expiry.
                        return Ok(false);
                    }
                    let delta =
                        SignedChannelDelta::diff(next_raw.to_channels(rec.provider), prev_raw.to_channels(rec.provider));
                    let requests = next_raw.requests - prev_raw.requests;
                    if delta.is_zero() && requests == 0 {
                        return Ok(false);
                    }
                    // Growth for a previously counted key updates ONLY its existing original
                    // bucket; if that bucket was already pruned/missing, ignore the growth rather
                    // than recreating a partial 0-request bucket that would overwrite complete
                    // totals on the server.
                    let updated = conn
                        .execute(
                            "UPDATE token_usage_buckets SET \
                               uncached_input = MAX(0, uncached_input + ?6), \
                               cache_read = MAX(0, cache_read + ?7), \
                               cache_write_5m = MAX(0, cache_write_5m + ?8), \
                               cache_write_1h = MAX(0, cache_write_1h + ?9), \
                               output = MAX(0, output + ?10), \
                               reasoning = MAX(0, reasoning + ?11), \
                               requests = requests + ?12, \
                               dirty = 1, \
                               revision = revision + 1 \
                             WHERE bucket_at_ms = ?1 AND provider = ?2 AND account = ?3 \
                               AND model = ?4 AND speed = ?5",
                            params![
                                orig_bucket_at_ms,
                                orig_provider,
                                orig_account,
                                orig_model,
                                orig_speed,
                                delta.uncached_input,
                                delta.cache_read,
                                delta.cache_write_5m,
                                delta.cache_write_1h,
                                delta.output,
                                delta.reasoning,
                                requests,
                            ],
                        )
                        .map_err(|e| format!("bucket growth update failed: {e}"))?;
                    if updated == 0 {
                        return Ok(false);
                    }
                    conn.execute(
                        "UPDATE token_dedupe_keys SET \
                           uncached_input = ?2, cache_read = ?3, cache_creation_total = ?4, \
                           cache_creation_1h = ?5, output = ?6, reasoning = ?7, seen_at_ms = ?8, requests = ?9 \
                         WHERE dedupe_key = ?1",
                        params![
                            key,
                            next_raw.input as i64,
                            next_raw.cache_read as i64,
                            next_raw.cache_creation_total as i64,
                            next_raw.cache_creation_1h as i64,
                            next_raw.output as i64,
                            next_raw.reasoning as i64,
                            prev_seen.max(rec.timestamp_ms),
                            next_raw.requests,
                        ],
                    )
                    .map_err(|e| format!("dedupe update failed: {e}"))?;
                    return Ok(true);
                }
            }
        } else {
            (
                default_bucket_at_ms,
                default_provider,
                account.to_string(),
                rec.model.clone(),
                default_speed,
                SignedChannelDelta::from_channels(rec.raw.to_channels(rec.provider)),
                i64::from(rec.raw.requests),
            )
        };

    conn.execute(
        "INSERT INTO token_usage_buckets \
         (bucket_at_ms, provider, account, model, speed, \
          uncached_input, cache_read, cache_write_5m, cache_write_1h, output, reasoning, requests, \
          dirty, revision) \
         VALUES (?1, ?2, ?3, ?4, ?5, \
                 MAX(0, ?6), MAX(0, ?7), MAX(0, ?8), MAX(0, ?9), MAX(0, ?10), MAX(0, ?11), ?12, \
                 1, 1) \
         ON CONFLICT(bucket_at_ms, provider, account, model, speed) DO UPDATE SET \
           uncached_input = MAX(0, token_usage_buckets.uncached_input + ?6), \
           cache_read = MAX(0, token_usage_buckets.cache_read + ?7), \
           cache_write_5m = MAX(0, token_usage_buckets.cache_write_5m + ?8), \
           cache_write_1h = MAX(0, token_usage_buckets.cache_write_1h + ?9), \
           output = MAX(0, token_usage_buckets.output + ?10), \
           reasoning = MAX(0, token_usage_buckets.reasoning + ?11), \
           requests = token_usage_buckets.requests + ?12, \
           dirty = 1, \
           revision = token_usage_buckets.revision + 1",
        params![
            target_bucket_at_ms,
            target_provider,
            target_account,
            target_model,
            target_speed,
            delta.uncached_input,
            delta.cache_read,
            delta.cache_write_5m,
            delta.cache_write_1h,
            delta.output,
            delta.reasoning,
            req_delta,
        ],
    )
    .map_err(|e| format!("bucket upsert failed: {e}"))?;

    Ok(true)
}

#[derive(Debug, Clone)]
struct DirtyBucketRow {
    bucket_at_ms: i64,
    provider_str: String,
    revision: i64,
    bucket: TokenUsageBucket,
}

fn flush_dirty_buckets(conn: &Connection, now_ms: i64) -> Result<usize, String> {
    // Safety net: if any in-flight carrier vanished from `outbox` without invoking its failure hook
    // (e.g. crash or external deletion), mark its buckets dirty again and throttle by 1 hour.
    let orphan_retry_at = now_ms.saturating_add(TOKEN_BUCKET_RETRY_THROTTLE_MS);
    conn.execute(
        "UPDATE token_usage_buckets SET \
           dirty = 1, \
           in_flight_event_id = NULL, \
           in_flight_revision = 0, \
           next_retry_at_ms = CASE WHEN next_retry_at_ms > ?1 THEN next_retry_at_ms ELSE ?1 END \
         WHERE in_flight_event_id IS NOT NULL \
           AND in_flight_event_id NOT IN (SELECT event_id FROM outbox)",
        params![orphan_retry_at],
    )
    .map_err(|e| format!("reconcile orphaned token carriers failed: {e}"))?;

    let mut stmt = conn
        .prepare(
            "SELECT bucket_at_ms, provider, account, model, speed, \
                    uncached_input, cache_read, cache_write_5m, cache_write_1h, output, reasoning, \
                    requests, revision \
             FROM token_usage_buckets \
             WHERE dirty = 1 \
               AND in_flight_event_id IS NULL \
               AND next_retry_at_ms <= ?1 \
             ORDER BY provider ASC, bucket_at_ms ASC, account ASC, model ASC, speed ASC",
        )
        .map_err(|e| format!("dirty bucket prepare failed: {e}"))?;

    let rows: Vec<DirtyBucketRow> = stmt
        .query_map(params![now_ms], |row| {
            let bucket_at_ms: i64 = row.get(0)?;
            let provider_raw: String = row.get(1)?;
            let account: String = row.get(2)?;
            let model: String = row.get(3)?;
            let speed_raw: String = row.get(4)?;
            let uncached_input = row.get::<_, i64>(5)?.max(0) as u64;
            let cache_read = row.get::<_, i64>(6)?.max(0) as u64;
            let cache_write_5m = row.get::<_, i64>(7)?.max(0) as u64;
            let cache_write_1h = row.get::<_, i64>(8)?.max(0) as u64;
            let output = row.get::<_, i64>(9)?.max(0) as u64;
            let reasoning = row.get::<_, i64>(10)?.max(0) as u64;
            let requests = row.get::<_, i64>(11)?.max(0) as u32;
            let revision: i64 = row.get(12)?;
            Ok((
                bucket_at_ms,
                provider_raw,
                account,
                model,
                speed_raw,
                uncached_input,
                cache_read,
                cache_write_5m,
                cache_write_1h,
                output,
                reasoning,
                requests,
                revision,
            ))
        })
        .map_err(|e| format!("dirty bucket query failed: {e}"))?
        .filter_map(|r| match r {
            Ok((
                bucket_at_ms,
                provider_str,
                account,
                model,
                speed_raw,
                uncached_input,
                cache_read,
                cache_write_5m,
                cache_write_1h,
                output,
                reasoning,
                requests,
                revision,
            )) => {
                let provider = parse_provider_str(&provider_str)?;
                Some(Ok(DirtyBucketRow {
                    bucket_at_ms,
                    provider_str,
                    revision,
                    bucket: TokenUsageBucket {
                        bucket_at: ms_to_rfc3339_utc(bucket_at_ms),
                        provider,
                        account,
                        model,
                        speed: parse_speed_str(&speed_raw),
                        uncached_input,
                        cache_read,
                        cache_write_5m,
                        cache_write_1h,
                        output,
                        reasoning,
                        requests,
                    },
                }))
            }
            Err(e) => Some(Err(format!("dirty bucket row failed: {e}"))),
        })
        .collect::<Result<Vec<_>, _>>()?;

    if rows.is_empty() {
        return Ok(0);
    }

    // Keep `dirty = 1` while the outbox carrier is in flight; `outbox_remove_acknowledged` marks
    // the bucket clean only after the server acknowledges the carrier event_id.
    let mut mark_in_flight = conn
        .prepare(
            "UPDATE token_usage_buckets \
             SET in_flight_event_id = ?1, in_flight_revision = ?2 \
             WHERE bucket_at_ms = ?3 AND provider = ?4 AND account = ?5 AND model = ?6 AND speed = ?7",
        )
        .map_err(|e| format!("mark in-flight prepare failed: {e}"))?;

    let mut sent = 0usize;
    // Rejection of one provider must not delay the others.
    for chunk in rows
        .chunk_by(|a, b| a.bucket.provider == b.bucket.provider)
        .flat_map(|group| group.chunks(OUTBOX_BATCH_ROWS))
    {
        let buckets: Vec<TokenUsageBucket> = chunk.iter().map(|r| r.bucket.clone()).collect();
        let meta = EnqueueMeta {
            source_kind: "observer".to_string(),
            provider: None,
            provider_version: None,
            session_id: None,
            turn_id: None,
            occurred_at_ms: now_ms,
        };
        let env = store::outbox_enqueue(
            conn,
            WireEvent::UsageTokens(UsageTokensPayload { buckets }),
            meta,
        )?;
        for r in chunk {
            mark_in_flight
                .execute(params![
                    env.event_id,
                    r.revision,
                    r.bucket_at_ms,
                    r.provider_str,
                    r.bucket.account,
                    r.bucket.model,
                    r.bucket.speed.as_str(),
                ])
                .map_err(|e| format!("mark in-flight execute failed: {e}"))?;
        }
        sent += chunk.len();
    }

    Ok(sent)
}

fn prune_old_state(conn: &Connection, prune_cutoff_ms: i64) -> Result<(), String> {
    // Prune dedupe keys strictly by their ORIGINAL `bucket_at_ms` (same 10-day horizon as
    // `token_usage_buckets`), never by last-seen time, so no key can outlive its original bucket.
    // TODO(review #13): track observation time separately from record timestamp so restamped
    // copies do not outlive dedupe retention.
    conn.execute(
        "DELETE FROM token_dedupe_keys WHERE bucket_at_ms < ?1",
        params![prune_cutoff_ms],
    )
    .map_err(|e| format!("prune dedupe keys failed: {e}"))?;
    conn.execute(
        "DELETE FROM token_usage_buckets \
         WHERE bucket_at_ms < ?1 AND dirty = 0 AND in_flight_event_id IS NULL",
        params![prune_cutoff_ms],
    )
    .map_err(|e| format!("prune token buckets failed: {e}"))?;
    conn.execute(
        "DELETE FROM token_file_cursors WHERE mtime_ms < ?1 AND updated_at_ms < ?1",
        params![prune_cutoff_ms],
    )
    .map_err(|e| format!("prune token cursors failed: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::io::Write;
    use aoc_protocol::wire::EventEnvelope;
    use crate::outbox::schema::open_db;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "aoc-tokens-{tag}-{}-{}",
                std::process::id(),
                crate::outbox::time::new_uuid_v4()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn grok_counts_each_model_once_across_forks_and_rewrites() {
        use serde_json::json;
        let dir = TempDir::new("grok");
        let conn = open_db(dir.path().join("aoc.db")).unwrap();
        let home = dir.path().join("grok");
        let root = home.join("agent-host/sessions");
        let a = root.join("one/usage.json");
        let b = root.join("fork/usage.json");
        std::fs::create_dir_all(a.parent().unwrap()).unwrap();
        std::fs::create_dir_all(b.parent().unwrap()).unwrap();
        let auth = home.join("auth.json");
        let turn = json!({
            "turnId":"one","endedAt":"2027-01-02T04:22:54.621355+00:00",
            "modelUsage":{
                "grok-4.7":{"inputTokens":42382,"outputTokens":264,"cachedReadTokens":29056,
                    "cacheCreationTokens":0,"reasoningTokens":208,"modelCalls":2},
                "other":{"inputTokens":30,"cachedReadTokens":9,"cacheCreationTokens":11,
                    "outputTokens":10,"modelCalls":1}
            }
        });
        let mut old = turn.clone();
        old["turnId"] = json!("old");
        old["endedAt"] = json!("2026-12-15T10:15:00Z");
        let doc = json!({"session":{"totalTokens":99999},"turns":[old,turn]});
        std::fs::write(&a, serde_json::to_string_pretty(&doc).unwrap()).unwrap();
        std::fs::write(&b, doc.to_string()).unwrap();
        std::fs::write(root.join("one/meta.json"), doc.to_string()).unwrap();
        let now = parse_rfc3339_ms("2027-01-02T05:00:00Z").unwrap();
        let touch = |p: &Path| {
            File::options()
                .write(true)
                .open(p)
                .unwrap()
                .set_modified(UNIX_EPOCH + Duration::from_millis(now as u64))
                .unwrap()
        };
        touch(&a);
        touch(&b);
        let mut cfg = ScanConfig {
            grok_home: Some(home),
            claude_projects_dir: None,
            codex_sessions_dir: None,
            claude_account: None,
            claude_identity_unverified: false,
            codex_fallback_account: None,
            now_ms: now,
            byte_budget: std::fs::metadata(&a).unwrap().len(),
            enqueue_outbox: true,
        };
        assert_eq!(scan_pass(&conn, &cfg).unwrap().files_scanned, 0);
        std::fs::write(&auth, r#"{"issuer":{"user_id":"fixture"}}"#).unwrap();
        // A partial rewrite must not commit a cursor, even if size and mtime stay the same.
        let original = std::fs::read(&b).unwrap();
        std::fs::write(&b, vec![b' '; original.len()]).unwrap();
        touch(&b);
        assert_eq!(scan_pass(&conn, &cfg).unwrap().files_scanned, 0);
        std::fs::write(&b, original).unwrap();
        touch(&b);
        let first = scan_pass(&conn, &cfg).unwrap();
        assert_eq!(first.records_accepted, 2);
        assert!(first.more_remaining);
        assert_eq!(scan_pass(&conn, &cfg).unwrap().records_accepted, 0);
        let buckets = read_buckets(&conn);
        assert_eq!(buckets.len(), 2);
        let m = &buckets[0];
        assert_eq!(m.provider, Provider::Grok);
        assert_eq!(m.account, quota::account_key("grok", "fixture"));
        assert_eq!(
            m.bucket_at,
            ms_to_rfc3339_utc(parse_rfc3339_ms("2027-01-02T04:22:00Z").unwrap())
        );
        assert_eq!(
            (m.uncached_input, m.cache_read, m.output, m.reasoning, m.requests),
            (13326, 29056, 264, 208, 2)
        );
        assert_eq!((buckets[1].uncached_input, buckets[1].cache_write_5m), (10, 11));
        let mut turn = turn;
        turn["endedAt"] = json!("2027-01-02T04:45:01Z");
        let rewrite = |turn: &Value| {
            std::fs::write(&a, json!({"turns":[turn]}).to_string()).unwrap();
            touch(&a);
            assert_eq!(scan_pass(&conn, &cfg).unwrap().records_accepted, 1);
        };
        turn["modelUsage"]["grok-4.7"]["cachedReadTokens"] = json!(30000);
        turn["modelUsage"]["grok-4.7"]["modelCalls"] = json!(3);
        rewrite(&turn);
        let corrected = &read_buckets(&conn)[0];
        assert_eq!(corrected.bucket_at, m.bucket_at);
        assert_eq!((corrected.uncached_input, corrected.cache_read, corrected.requests), (12382, 30000, 3));
        turn["modelUsage"]["grok-4.7"]["modelCalls"] = json!(10);
        rewrite(&turn);
        assert_eq!(read_buckets(&conn)[0].requests, 10);
        let mut next = turn.clone();
        next["endedAt"] = json!("2027-01-02T04:22:10Z");
        next["turnId"] = json!("two");
        std::fs::write(&a, json!({"turns":[turn,next]}).to_string()).unwrap();
        touch(&a);
        assert_eq!(scan_pass(&conn, &cfg).unwrap().records_accepted, 2);
        assert_eq!(read_buckets(&conn)[0].requests, 20);
        assert_eq!(scan_pass(&conn, &cfg).unwrap().files_scanned, 0);
        conn.execute(
            "UPDATE token_usage_buckets SET dirty=0, in_flight_event_id=NULL",
            [],
        )
        .unwrap();
        cfg.now_ms += RETENTION_WINDOW_MS + 60_000;
        scan_pass(&conn, &cfg).unwrap();
        assert!(read_buckets(&conn).is_empty());
    }

    #[test]
    fn upgrading_the_ledger_preserves_single_request_keys() {
        let dir = TempDir::new("v3");
        let path = dir.path().join("aoc.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(crate::outbox::schema::MIGRATION_V3).unwrap();
        conn.execute("INSERT INTO token_dedupe_keys VALUES ('key',0,'codex','a','m','standard',1,0,0,0,0,0,0)", []).unwrap();
        drop(conn);
        let conn = open_db(&path).unwrap();
        let calls: u32 = conn.query_row("SELECT requests FROM token_dedupe_keys", [], |r| r.get(0)).unwrap();
        assert_eq!(calls, 1);
    }

    fn read_buckets(conn: &Connection) -> Vec<TokenUsageBucket> {
        let mut stmt = conn
            .prepare(
                "SELECT bucket_at_ms, provider, account, model, speed, \
                        uncached_input, cache_read, cache_write_5m, cache_write_1h, output, reasoning, requests \
                 FROM token_usage_buckets \
                 ORDER BY bucket_at_ms ASC, provider ASC, account ASC, model ASC, speed ASC",
            )
            .unwrap();
        stmt.query_map([], |row| {
            let prov_raw: String = row.get(1)?;
            let speed_raw: String = row.get(4)?;
            Ok(TokenUsageBucket {
                bucket_at: ms_to_rfc3339_utc(row.get(0)?),
                provider: parse_provider_str(&prov_raw).unwrap(),
                account: row.get(2)?,
                model: row.get(3)?,
                speed: parse_speed_str(&speed_raw),
                uncached_input: row.get::<_, i64>(5)? as u64,
                cache_read: row.get::<_, i64>(6)? as u64,
                cache_write_5m: row.get::<_, i64>(7)? as u64,
                cache_write_1h: row.get::<_, i64>(8)? as u64,
                output: row.get::<_, i64>(9)? as u64,
                reasoning: row.get::<_, i64>(10)? as u64,
                requests: row.get::<_, i64>(11)? as u32,
            })
        })
        .unwrap()
        .map(|r| r.unwrap())
        .collect()
    }

    fn read_outbox_envelopes(conn: &Connection) -> Vec<EventEnvelope> {
        let mut stmt = conn
            .prepare("SELECT body FROM outbox ORDER BY seq ASC")
            .unwrap();
        stmt.query_map([], |row| {
            let body: String = row.get(0)?;
            Ok(serde_json::from_str::<EventEnvelope>(&body).unwrap())
        })
        .unwrap()
        .map(|r| r.unwrap())
        .collect()
    }

    fn write_file(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, content).unwrap();
    }

    #[test]
    fn claude_dedupe_max_cross_file_synthetic_and_advisor() {
        let tmp = TempDir::new("claude");
        let conn = open_db(tmp.path().join("aoc.db")).unwrap();
        let projects = tmp.path().join("claude_projects");
        let now = now_ms();
        let ts = ms_to_rfc3339_utc(now - 60_000);
        let expected_bucket_at = ms_to_rfc3339_utc(floor_minute_ms(now - 60_000));

        // File 1: repeated key with growing output + cache_creation split + synthetic + advisor.
        let file1 = projects.join("proj-a/session-1.jsonl");
        let lines1 = format!(
            concat!(
                r#"{{"type":"assistant","timestamp":"{ts}","requestId":"req_1","message":{{"id":"msg_1","model":"claude-sonnet-4-5","usage":{{"input_tokens":100,"cache_read_input_tokens":500,"cache_creation_input_tokens":1000,"cache_creation":{{"ephemeral_1h_input_tokens":600,"ephemeral_5m_input_tokens":400}},"output_tokens":10,"speed":"fast"}}}}}}"#, "\n",
                r#"{{"type":"assistant","timestamp":"{ts}","requestId":"req_1","message":{{"id":"msg_1","model":"claude-sonnet-4-5","usage":{{"input_tokens":100,"cache_read_input_tokens":500,"cache_creation_input_tokens":1000,"cache_creation":{{"ephemeral_1h_input_tokens":600,"ephemeral_5m_input_tokens":400}},"output_tokens":85,"speed":"fast","iterations":[{{"type":"advisor_message","model":"claude-opus-4-6","input_tokens":20,"cache_read_input_tokens":30,"cache_creation_input_tokens":50,"output_tokens":40}}]}}}}}}"#, "\n",
                r#"{{"type":"assistant","timestamp":"{ts}","requestId":"req_syn","message":{{"id":"msg_syn","model":"<synthetic>","usage":{{"input_tokens":999,"output_tokens":999}}}}}}"#, "\n",
                r#"{{"type":"assistant","timestamp":"{ts}","requestId":"req_nomodel","message":{{"id":"msg_nm","usage":{{"input_tokens":999,"output_tokens":999}}}}}}"#, "\n"
            ),
            ts = ts
        );
        write_file(&file1, &lines1);

        // File 2 (nested subagent / resumed copy): exact same msg_1:req_1, plus an even larger output.
        let file2 = projects.join("proj-a/subagents/session-1-copy.jsonl");
        let lines2 = format!(
            r#"{{"type":"assistant","timestamp":"{ts}","requestId":"req_1","message":{{"id":"msg_1","model":"claude-sonnet-4-5","usage":{{"input_tokens":100,"cache_read_input_tokens":500,"cache_creation_input_tokens":1000,"cache_creation":{{"ephemeral_1h_input_tokens":600}},"output_tokens":120,"speed":"fast","iterations":[{{"type":"advisor_message","model":"claude-opus-4-6","input_tokens":20,"cache_read_input_tokens":30,"cache_creation_input_tokens":50,"output_tokens":40}}]}}}}}}"#,
            ts = ts
        ) + "\n";
        write_file(&file2, &lines2);

        let cfg = ScanConfig {
            claude_projects_dir: Some(projects),
            grok_home: None,
            codex_sessions_dir: None,
            claude_account: Some("acct_claude_1".into()),
            claude_identity_unverified: false,
            codex_fallback_account: None,
            now_ms: now,
            byte_budget: DEFAULT_PASS_BYTE_BUDGET,
            enqueue_outbox: true,
        };
        let summary = scan_pass(&conn, &cfg).unwrap();
        assert_eq!(summary.files_scanned, 2);
        assert_eq!(summary.dirty_buckets_sent, 2);

        let buckets = read_buckets(&conn);
        assert_eq!(buckets.len(), 2);

        // Advisor bucket (claude-opus-4-6 sorts before claude-sonnet-4-5)
        let opus = &buckets[0];
        assert_eq!(opus.bucket_at, expected_bucket_at);
        assert_eq!(opus.provider, Provider::ClaudeCode);
        assert_eq!(opus.account, "acct_claude_1");
        assert_eq!(opus.model, "claude-opus-4-6");
        assert_eq!(opus.speed, UsageSpeed::Fast);
        assert_eq!(opus.uncached_input, 20);
        assert_eq!(opus.cache_read, 30);
        assert_eq!(opus.cache_write_5m, 50);
        assert_eq!(opus.cache_write_1h, 0);
        assert_eq!(opus.output, 40);
        assert_eq!(opus.reasoning, 0);
        assert_eq!(opus.requests, 1);

        // Executor bucket: counted once at max output=120, 1h=600, 5m=400.
        let sonnet = &buckets[1];
        assert_eq!(sonnet.model, "claude-sonnet-4-5");
        assert_eq!(sonnet.speed, UsageSpeed::Fast);
        assert_eq!(sonnet.uncached_input, 100);
        assert_eq!(sonnet.cache_read, 500);
        assert_eq!(sonnet.cache_write_5m, 400);
        assert_eq!(sonnet.cache_write_1h, 600);
        assert_eq!(sonnet.output, 120);
        assert_eq!(sonnet.requests, 1);

        // Verify wire envelope format: no session, type="usage.tokens", absolute totals.
        let envs = read_outbox_envelopes(&conn);
        assert_eq!(envs.len(), 1);
        assert!(envs[0].session.is_none());
        let json: Value = serde_json::to_value(&envs[0]).unwrap();
        assert_eq!(json["type"], "usage.tokens");
        assert_eq!(json["payload"]["buckets"].as_array().unwrap().len(), 2);
        assert_eq!(json["payload"]["buckets"][1]["output"], 120);
    }

    #[test]
    fn codex_cached_subtraction_fork_suppression_request_ledger_and_model_carry() {
        let tmp = TempDir::new("codex");
        let conn = open_db(tmp.path().join("aoc.db")).unwrap();
        let sessions = tmp.path().join("codex_sessions");
        let now = now_ms();
        // Anchor to a minute boundary so +1s and +5s records stay in the same minute bucket.
        let base_ms = floor_minute_ms(now - 120_000);
        let ts = |delta_ms: i64| ms_to_rfc3339_utc(base_ms + delta_ms);

        // Rollout 1: normal session with creator_account_id, turn_context model carry,
        // thread_settings_applied priority -> fast, token_count snapshot, then token_usage_record
        // request ledger (preferred over subsequent token_count).
        let rollout1 = sessions.join("2026/12/06/rollout-1.jsonl");
        let r1 = [
            format!(r#"{{"timestamp":"{}","type":"session_meta","payload":{{"id":"sess-1","creator_account_id":"codex-user-42"}}}}"#, ts(0)),
            // Second session_meta (copied ancestor) must be ignored.
            format!(r#"{{"timestamp":"{}","type":"session_meta","payload":{{"id":"ancestor","creator_account_id":"wrong-user"}}}}"#, ts(10)),
            format!(r#"{{"timestamp":"{}","type":"turn_context","payload":{{"model":"gpt-5.4","turn_id":"t1"}}}}"#, ts(20)),
            format!(r#"{{"timestamp":"{}","type":"event_msg","payload":{{"type":"thread_settings_applied","thread_settings":{{"service_tier":"priority"}}}}}}"#, ts(30)),
            // Legacy token_count: input=1000 includes cached=700 and cache_write=100 => uncached=200.
            // output=300 includes reasoning=180 => output stays 300, reasoning=180.
            format!(r#"{{"timestamp":"{}","type":"event_msg","payload":{{"type":"token_count","info":{{"last_token_usage":{{"input_tokens":1000,"cached_input_tokens":700,"cache_write_input_tokens":100,"output_tokens":300,"reasoning_output_tokens":180,"total_tokens":1300}},"total_token_usage":{{"input_tokens":1000,"cached_input_tokens":700,"cache_write_input_tokens":100,"output_tokens":300,"reasoning_output_tokens":180,"total_tokens":1300}}}}}}}}"#, ts(1000)),
            // Duplicate total_token_usage must be ignored.
            format!(r#"{{"timestamp":"{}","type":"event_msg","payload":{{"type":"token_count","info":{{"last_token_usage":{{"input_tokens":1000,"cached_input_tokens":700,"cache_write_input_tokens":100,"output_tokens":300,"reasoning_output_tokens":180,"total_tokens":1300}},"total_token_usage":{{"input_tokens":1000,"cached_input_tokens":700,"cache_write_input_tokens":100,"output_tokens":300,"reasoning_output_tokens":180,"total_tokens":1300}}}}}}}}"#, ts(2000)),
            // Identified request ledger entry activates ledger mode.
            format!(r#"{{"timestamp":"{}","type":"token_usage_record","payload":{{"response_id":"resp_a","usage":{{"input_tokens":500,"cached_input_tokens":400,"output_tokens":50,"reasoning_output_tokens":10,"total_tokens":550}}}}}}"#, ts(5000)),
            // Duplicate response_id must be deduped.
            format!(r#"{{"timestamp":"{}","type":"token_usage_record","payload":{{"response_id":"resp_a","usage":{{"input_tokens":500,"cached_input_tokens":400,"output_tokens":50,"reasoning_output_tokens":10,"total_tokens":550}}}}}}"#, ts(5100)),
            // Subsequent token_count while requestLedgerActive=true must be ignored (not double counted!).
            format!(r#"{{"timestamp":"{}","type":"event_msg","payload":{{"type":"token_count","info":{{"last_token_usage":{{"input_tokens":500,"cached_input_tokens":400,"output_tokens":50,"reasoning_output_tokens":10,"total_tokens":550}},"total_token_usage":{{"input_tokens":1500,"cached_input_tokens":1100,"cache_write_input_tokens":100,"output_tokens":350,"reasoning_output_tokens":190,"total_tokens":1850}}}}}}}}"#, ts(5200)),
        ]
        .join("\n")
            + "\n";
        write_file(&rollout1, &r1);

        // Rollout 2: forked session without creator_account_id (falls back to auth.json account).
        // Burst within <1s of session_meta is suppressed; genuine child turn 6s later is counted.
        let rollout2 = sessions.join("2026/12/06/rollout-2.jsonl");
        let r2 = [
            format!(r#"{{"timestamp":"{}","type":"session_meta","payload":{{"id":"sess-fork","forked_from_id":"sess-1"}}}}"#, ts(0)),
            format!(r#"{{"timestamp":"{}","type":"turn_context","payload":{{"model":"gpt-5.4","turn_id":"tf1"}}}}"#, ts(5)),
            // Copied burst 20ms later: suppressed, establishes cumulative baseline 1000/300.
            format!(r#"{{"timestamp":"{}","type":"event_msg","payload":{{"type":"token_count","info":{{"last_token_usage":{{"input_tokens":1000,"cached_input_tokens":700,"output_tokens":300,"total_tokens":1300}},"total_token_usage":{{"input_tokens":1000,"cached_input_tokens":700,"output_tokens":300,"total_tokens":1300}}}}}}}}"#, ts(20)),
            // Genuine child turn 6000ms later: delta = 400 input (100 cached => 300 uncached), 100 output.
            format!(r#"{{"timestamp":"{}","type":"event_msg","payload":{{"type":"token_count","info":{{"last_token_usage":{{"input_tokens":400,"cached_input_tokens":100,"output_tokens":100,"total_tokens":500}},"total_token_usage":{{"input_tokens":1400,"cached_input_tokens":800,"output_tokens":400,"total_tokens":1800}}}}}}}}"#, ts(6020)),
        ]
        .join("\n")
            + "\n";
        write_file(&rollout2, &r2);

        let cfg = ScanConfig {
            claude_projects_dir: None,
            grok_home: None,
            codex_sessions_dir: Some(sessions),
            claude_account: None,
            claude_identity_unverified: false,
            codex_fallback_account: Some("fallback_acct".into()),
            now_ms: now,
            byte_budget: DEFAULT_PASS_BYTE_BUDGET,
            enqueue_outbox: true,
        };
        scan_pass(&conn, &cfg).unwrap();

        let buckets = read_buckets(&conn);
        let expected_acct1 = quota::account_key("codex", "codex-user-42");

        let b1 = buckets.iter().find(|b| b.account == expected_acct1).unwrap();
        assert_eq!(b1.provider, Provider::Codex);
        assert_eq!(b1.model, "gpt-5.4");
        assert_eq!(b1.speed, UsageSpeed::Fast);
        // 200 (snap) + 100 (ledger) = 300 uncached; 700 + 400 = 1100 cached; 100 write; 300 + 50 = 350 output; 180 + 10 = 190 reasoning.
        assert_eq!(b1.uncached_input, 300);
        assert_eq!(b1.cache_read, 1100);
        assert_eq!(b1.cache_write_5m, 100);
        assert_eq!(b1.cache_write_1h, 0);
        assert_eq!(b1.output, 350);
        assert_eq!(b1.reasoning, 190);
        assert_eq!(b1.requests, 2);

        let b2 = buckets.iter().find(|b| b.account == "fallback_acct").unwrap();
        assert_eq!(b2.model, "gpt-5.4");
        assert_eq!(b2.speed, UsageSpeed::Standard);
        assert_eq!(b2.uncached_input, 300);
        assert_eq!(b2.cache_read, 100);
        assert_eq!(b2.output, 100);
        assert_eq!(b2.requests, 1);
    }

    #[test]
    fn incremental_reading_partial_line_append_and_truncate_no_double_count() {
        let tmp = TempDir::new("incr");
        let conn = open_db(tmp.path().join("aoc.db")).unwrap();
        let projects = tmp.path().join("projects");
        let now = now_ms();
        let ts = ms_to_rfc3339_utc(now - 30_000);

        let file = projects.join("p/s.jsonl");
        let line1 = format!(
            r#"{{"type":"assistant","timestamp":"{ts}","requestId":"r1","message":{{"id":"m1","model":"claude-sonnet-4-5","usage":{{"input_tokens":10,"output_tokens":20}}}}}}"#,
            ts = ts
        );
        let line2 = format!(
            r#"{{"type":"assistant","timestamp":"{ts}","requestId":"r2","message":{{"id":"m2","model":"claude-sonnet-4-5","usage":{{"input_tokens":30,"output_tokens":40}}}}}}"#,
            ts = ts
        );

        // Pass 1: complete line1 + partial line2 (no trailing newline).
        let split = line2.len() / 2;
        write_file(&file, &format!("{line1}\n{}", &line2[..split]));

        let cfg = ScanConfig {
            claude_projects_dir: Some(projects.clone()),
            grok_home: None,
            codex_sessions_dir: None,
            claude_account: Some("acct1".into()),
            claude_identity_unverified: false,
            codex_fallback_account: None,
            now_ms: now,
            byte_budget: DEFAULT_PASS_BYTE_BUDGET,
            enqueue_outbox: true,
        };
        let s1 = scan_pass(&conn, &cfg).unwrap();
        assert_eq!(s1.records_accepted, 1);
        let buckets = read_buckets(&conn);
        assert_eq!(buckets.len(), 1);
        assert_eq!(buckets[0].uncached_input, 10);
        assert_eq!(buckets[0].output, 20);
        assert_eq!(buckets[0].requests, 1);

        // Acknowledge pass 1's outbox row before pass 2 appends line 2.
        let envs1 = read_outbox_envelopes(&conn);
        assert_eq!(envs1.len(), 1);
        crate::outbox::store::outbox_remove_acknowledged(
            &conn,
            &envs1[0].stream_id,
            &[(envs1[0].event_id.clone(), envs1[0].seq)],
        )
        .unwrap();

        // Pass 2: finish line2 + newline.
        {
            let mut f = std::fs::OpenOptions::new().append(true).open(&file).unwrap();
            writeln!(f, "{}", &line2[split..]).unwrap();
        }
        let s2 = scan_pass(&conn, &cfg).unwrap();
        assert_eq!(s2.records_accepted, 1);
        let buckets = read_buckets(&conn);
        assert_eq!(buckets[0].uncached_input, 40);
        assert_eq!(buckets[0].output, 60);
        assert_eq!(buckets[0].requests, 2);

        // Outbox should now hold the second event carrying the updated ABSOLUTE totals (40, 60, 2).
        let envs2 = read_outbox_envelopes(&conn);
        assert_eq!(envs2.len(), 1);
        match &envs2[0].event {
            WireEvent::UsageTokens(p) => {
                assert_eq!(p.buckets.len(), 1);
                assert_eq!(p.buckets[0].uncached_input, 40);
                assert_eq!(p.buckets[0].output, 60);
                assert_eq!(p.buckets[0].requests, 2);
            }
            other => panic!("expected UsageTokens, got {other:?}"),
        }
        crate::outbox::store::outbox_remove_acknowledged(
            &conn,
            &envs2[0].stream_id,
            &[(envs2[0].event_id.clone(), envs2[0].seq)],
        )
        .unwrap();

        // Pass 3: truncate file back to line1 only; rescan must NOT double count.
        write_file(&file, &format!("{line1}\n"));
        let s3 = scan_pass(&conn, &cfg).unwrap();
        assert_eq!(s3.records_accepted, 0);
        assert_eq!(s3.dirty_buckets_sent, 0);
        let buckets = read_buckets(&conn);
        assert_eq!(buckets[0].uncached_input, 40);
        assert_eq!(buckets[0].output, 60);
        assert_eq!(buckets[0].requests, 2);
    }

    #[test]
    fn bucket_keys_separate_minute_provider_account_model_speed() {
        let tmp = TempDir::new("buckets");
        let conn = open_db(tmp.path().join("aoc.db")).unwrap();
        let projects = tmp.path().join("projects");
        let now = now_ms();
        let m1 = floor_minute_ms(now - 120_000);
        let m2 = floor_minute_ms(now - 60_000);
        let ts1a = ms_to_rfc3339_utc(m1 + 5_000);
        let ts1b = ms_to_rfc3339_utc(m1 + 45_000);
        let ts2 = ms_to_rfc3339_utc(m2 + 10_000);

        let content = format!(
            concat!(
                r#"{{"type":"assistant","timestamp":"{ts1a}","requestId":"a","message":{{"id":"1","model":"claude-sonnet-4-5","usage":{{"input_tokens":10,"output_tokens":5}}}}}}"#, "\n",
                r#"{{"type":"assistant","timestamp":"{ts1b}","requestId":"b","message":{{"id":"2","model":"claude-sonnet-4-5","usage":{{"input_tokens":20,"output_tokens":7}}}}}}"#, "\n",
                r#"{{"type":"assistant","timestamp":"{ts1b}","requestId":"c","message":{{"id":"3","model":"claude-sonnet-4-5","usage":{{"input_tokens":30,"output_tokens":9,"speed":"fast"}}}}}}"#, "\n",
                r#"{{"type":"assistant","timestamp":"{ts2}","requestId":"d","message":{{"id":"4","model":"claude-sonnet-4-5","usage":{{"input_tokens":40,"output_tokens":11}}}}}}"#, "\n"
            ),
            ts1a = ts1a,
            ts1b = ts1b,
            ts2 = ts2
        );
        write_file(&projects.join("p/s.jsonl"), &content);

        let cfg = ScanConfig {
            claude_projects_dir: Some(projects),
            grok_home: None,
            codex_sessions_dir: None,
            claude_account: None, // unattributed -> empty account key ""
            claude_identity_unverified: false,
            codex_fallback_account: None,
            now_ms: now,
            byte_budget: DEFAULT_PASS_BYTE_BUDGET,
            enqueue_outbox: true,
        };
        scan_pass(&conn, &cfg).unwrap();

        let buckets = read_buckets(&conn);
        assert_eq!(buckets.len(), 3);
        // Minute 1 fast
        let b_m1_fast = buckets
            .iter()
            .find(|b| b.bucket_at == ms_to_rfc3339_utc(m1) && b.speed == UsageSpeed::Fast)
            .unwrap();
        assert_eq!(b_m1_fast.account, "");
        assert_eq!(b_m1_fast.uncached_input, 30);
        assert_eq!(b_m1_fast.requests, 1);

        // Minute 1 standard (a + b combined)
        let b_m1_std = buckets
            .iter()
            .find(|b| b.bucket_at == ms_to_rfc3339_utc(m1) && b.speed == UsageSpeed::Standard)
            .unwrap();
        assert_eq!(b_m1_std.uncached_input, 30);
        assert_eq!(b_m1_std.output, 12);
        assert_eq!(b_m1_std.requests, 2);

        // Minute 2 standard
        let b_m2_std = buckets
            .iter()
            .find(|b| b.bucket_at == ms_to_rfc3339_utc(m2))
            .unwrap();
        assert_eq!(b_m2_std.uncached_input, 40);
        assert_eq!(b_m2_std.requests, 1);
    }

    #[test]
    fn byte_budget_spreads_scan_across_passes() {
        let tmp = TempDir::new("budget");
        let conn = open_db(tmp.path().join("aoc.db")).unwrap();
        let projects = tmp.path().join("projects");
        let now = now_ms();
        let ts = ms_to_rfc3339_utc(now - 30_000);
        let mut lines = String::new();
        for i in 0..6 {
            lines.push_str(&format!(
                r#"{{"type":"assistant","timestamp":"{ts}","requestId":"r{i}","message":{{"id":"m{i}","model":"claude-sonnet-4-5","usage":{{"input_tokens":10,"output_tokens":5}}}}}}"#
            ));
            lines.push('\n');
        }
        write_file(&projects.join("p/s.jsonl"), &lines);

        let cfg = ScanConfig {
            claude_projects_dir: Some(projects),
            grok_home: None,
            codex_sessions_dir: None,
            claude_account: Some("a".into()),
            claude_identity_unverified: false,
            codex_fallback_account: None,
            now_ms: now,
            byte_budget: 250, // ~1-2 lines per pass
            enqueue_outbox: false,
        };

        let mut passes = 0;
        loop {
            passes += 1;
            let s = scan_pass(&conn, &cfg).unwrap();
            if !s.more_remaining {
                break;
            }
            assert!(passes < 20, "scan did not converge within 20 passes");
        }
        assert!(passes >= 2, "expected multi-pass scan under tight byte budget");
        let buckets = read_buckets(&conn);
        assert_eq!(buckets.len(), 1);
        assert_eq!(buckets[0].requests, 6);
        assert_eq!(buckets[0].uncached_input, 60);
    }

    #[test]
    fn ack_aware_buckets_quarantine_real_eviction_inflight_revision_and_orphan_recovery() {
        use crate::outbox::store::{
            enforce_outbox_bounds, outbox_peek_batch, outbox_quarantine_row,
            outbox_remove_acknowledged, DEFAULT_OUTBOX_MAX_BYTES,
        };

        let tmp = TempDir::new("ack");
        let db_file = tmp.path().join("aoc.db");
        let conn = open_db(&db_file).unwrap();
        let projects = tmp.path().join("projects");
        let file = projects.join("p/s.jsonl");
        let now = now_ms();
        let ts = ms_to_rfc3339_utc(now - 30_000);
        write_file(
            &file,
            &format!(
                "{}\n",
                format!(
                    r#"{{"type":"assistant","timestamp":"{ts}","requestId":"r1","message":{{"id":"m1","model":"claude-sonnet-4-5","usage":{{"input_tokens":100,"output_tokens":50}}}}}}"#
                )
            ),
        );

        let mut cfg = ScanConfig {
            claude_projects_dir: Some(projects),
            grok_home: None,
            codex_sessions_dir: None,
            claude_account: Some("acct1".into()),
            claude_identity_unverified: false,
            codex_fallback_account: None,
            now_ms: now,
            byte_budget: DEFAULT_PASS_BYTE_BUDGET,
            enqueue_outbox: true,
        };

        // Pass 1 enqueues carrier 1; bucket stays dirty=1 with in_flight_event_id set.
        let s1 = scan_pass(&conn, &cfg).unwrap();
        assert_eq!(s1.dirty_buckets_sent, 1);
        let dirty_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM token_usage_buckets WHERE dirty = 1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(dirty_count, 1);

        // Another pass while carrier 1 is still in-flight does not duplicate it.
        assert_eq!(scan_pass(&conn, &cfg).unwrap().dirty_buckets_sent, 0);

        // 1. Rejected/quarantined carrier -> bucket becomes dirty again, throttled for 1 hour.
        let batch = outbox_peek_batch(&conn, 10, &ms_to_rfc3339_utc(now + 60_000)).unwrap();
        assert_eq!(batch.len(), 1);
        outbox_quarantine_row(&conn, &batch[0], Some("unknown event type")).unwrap();

        // Within 1 hour: throttled (no tight retry loop).
        cfg.now_ms = now + 10 * 60_000;
        assert_eq!(scan_pass(&conn, &cfg).unwrap().dirty_buckets_sent, 0);

        // After 1 hour: bucket is resent in carrier 2!
        cfg.now_ms = now + TOKEN_BUCKET_RETRY_THROTTLE_MS + 60_000;
        let s_retry1 = scan_pass(&conn, &cfg).unwrap();
        assert_eq!(s_retry1.dirty_buckets_sent, 1);

        // 2. Real eviction via `enforce_outbox_bounds` -> evicts carrier 2 and atomically
        // re-dirties + throttles its bucket.
        let envs = read_outbox_envelopes(&conn);
        assert_eq!(envs.len(), 1);
        let evicted = enforce_outbox_bounds(&conn, DEFAULT_OUTBOX_MAX_BYTES).unwrap();
        assert_eq!(evicted, 1);
        assert!(read_outbox_envelopes(&conn).is_empty());
        let (dirty_after_evict, in_flight_after_evict): (i64, Option<String>) = conn
            .query_row(
                "SELECT dirty, in_flight_event_id FROM token_usage_buckets LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(dirty_after_evict, 1);
        assert!(in_flight_after_evict.is_none());

        // Within 1 hour of eviction: throttled.
        cfg.now_ms = now_ms() + 10 * 60_000;
        assert_eq!(scan_pass(&conn, &cfg).unwrap().dirty_buckets_sent, 0);

        // After 1 hour of eviction: bucket is resent in carrier 3!
        cfg.now_ms = now_ms() + TOKEN_BUCKET_RETRY_THROTTLE_MS + 60_000;
        let s_retry2 = scan_pass(&conn, &cfg).unwrap();
        assert_eq!(s_retry2.dirty_buckets_sent, 1);

        // 3. Revision changes while carrier 3 is in flight -> acking carrier 3 keeps bucket dirty
        // with next_retry_at_ms = 0, and next pass immediately re-enqueues updated totals.
        let envs3 = read_outbox_envelopes(&conn);
        assert_eq!(envs3.len(), 1);
        {
            let mut f = std::fs::OpenOptions::new().append(true).open(&file).unwrap();
            writeln!(
                f,
                r#"{{"type":"assistant","timestamp":"{ts}","requestId":"r2","message":{{"id":"m2","model":"claude-sonnet-4-5","usage":{{"input_tokens":40,"output_tokens":15}}}}}}"#
            )
            .unwrap();
        }
        // Scan ingests r2 (bumping revision while carrier 3 is still in flight; does not enqueue yet).
        let s_mid = scan_pass(&conn, &cfg).unwrap();
        assert_eq!(s_mid.records_accepted, 1);
        assert_eq!(s_mid.dirty_buckets_sent, 0);

        // Now carrier 3 is acked -> revision != in_flight_revision so bucket STAYS dirty!
        outbox_remove_acknowledged(
            &conn,
            &envs3[0].stream_id,
            &[(envs3[0].event_id.clone(), envs3[0].seq)],
        )
        .unwrap();
        let (dirty_mid, in_flight_mid, retry_mid): (i64, Option<String>, i64) = conn
            .query_row(
                "SELECT dirty, in_flight_event_id, next_retry_at_ms FROM token_usage_buckets LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(dirty_mid, 1);
        assert!(in_flight_mid.is_none());
        assert_eq!(retry_mid, 0);

        // Immediate next pass enqueues carrier 4 with updated totals (140 input, 65 output, 2 reqs).
        let s_retry3 = scan_pass(&conn, &cfg).unwrap();
        assert_eq!(s_retry3.dirty_buckets_sent, 1);
        let envs4 = read_outbox_envelopes(&conn);
        assert_eq!(envs4.len(), 1);
        match &envs4[0].event {
            WireEvent::UsageTokens(p) => {
                assert_eq!(p.buckets[0].uncached_input, 140);
                assert_eq!(p.buckets[0].output, 65);
                assert_eq!(p.buckets[0].requests, 2);
            }
            other => panic!("expected UsageTokens, got {other:?}"),
        }

        // 4. Orphan recovery after restart: carrier 4 vanishes from outbox without ack/quarantine,
        // observer restarts on a fresh SQLite connection -> orphan reconciliation re-dirties &
        // throttles, then resends after 1h.
        let orphan_id = envs4[0].event_id.clone();
        conn.execute("DELETE FROM outbox WHERE event_id = ?1", [&orphan_id])
            .unwrap();
        drop(conn);

        let conn_restarted = open_db(&db_file).unwrap();
        // First pass after restart reconciles the orphan (clears in_flight_event_id, sets 1h throttle).
        assert_eq!(scan_pass(&conn_restarted, &cfg).unwrap().dirty_buckets_sent, 0);
        let (dirty_orphan, in_flight_orphan): (i64, Option<String>) = conn_restarted
            .query_row(
                "SELECT dirty, in_flight_event_id FROM token_usage_buckets LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(dirty_orphan, 1);
        assert!(in_flight_orphan.is_none());

        // After 1h throttle: carrier 5 is enqueued and acked -> bucket becomes clean and stays clean.
        cfg.now_ms += TOKEN_BUCKET_RETRY_THROTTLE_MS + 1;
        assert_eq!(scan_pass(&conn_restarted, &cfg).unwrap().dirty_buckets_sent, 1);
        let envs5 = read_outbox_envelopes(&conn_restarted);
        assert_eq!(envs5.len(), 1);
        outbox_remove_acknowledged(
            &conn_restarted,
            &envs5[0].stream_id,
            &[(envs5[0].event_id.clone(), envs5[0].seq)],
        )
        .unwrap();

        let dirty_after_ack: i64 = conn_restarted
            .query_row("SELECT COUNT(*) FROM token_usage_buckets WHERE dirty = 1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(dirty_after_ack, 0);
        cfg.now_ms += 2 * TOKEN_BUCKET_RETRY_THROTTLE_MS;
        assert_eq!(scan_pass(&conn_restarted, &cfg).unwrap().dirty_buckets_sent, 0);
    }

    #[test]
    fn reenroll_same_server_resends_retained_buckets_and_server_switch_clears() {
        use crate::outbox::store::{
            ensure_token_state_server, outbox_remove_acknowledged, reset_enrollment_and_stream,
        };

        let tmp = TempDir::new("reenroll");
        let conn = open_db(tmp.path().join("aoc.db")).unwrap();
        let projects = tmp.path().join("projects");
        let now = now_ms();
        let ts = ms_to_rfc3339_utc(now - 30_000);
        write_file(
            &projects.join("p/s.jsonl"),
            &format!(
                "{}\n",
                format!(
                    r#"{{"type":"assistant","timestamp":"{ts}","requestId":"r1","message":{{"id":"m1","model":"claude-sonnet-4-5","usage":{{"input_tokens":100,"output_tokens":50}}}}}}"#
                )
            ),
        );

        assert!(!ensure_token_state_server(&conn, "https://aoc.example.test").unwrap());
        let cfg = ScanConfig {
            claude_projects_dir: Some(projects),
            grok_home: None,
            codex_sessions_dir: None,
            claude_account: Some("acct1".into()),
            claude_identity_unverified: false,
            codex_fallback_account: None,
            now_ms: now,
            byte_budget: DEFAULT_PASS_BYTE_BUDGET,
            enqueue_outbox: true,
        };
        assert_eq!(scan_pass(&conn, &cfg).unwrap().dirty_buckets_sent, 1);
        let envs = read_outbox_envelopes(&conn);
        outbox_remove_acknowledged(
            &conn,
            &envs[0].stream_id,
            &[(envs[0].event_id.clone(), envs[0].seq)],
        )
        .unwrap();

        // Same-server re-enrollment: reset_enrollment_and_stream retains cursors/dedupe/buckets
        // and marks retained buckets dirty so they re-send cleanly (server keys by installation_id
        // and replaces the same row while updating machine_id).
        reset_enrollment_and_stream(&conn).unwrap();
        assert!(!ensure_token_state_server(&conn, "https://aoc.example.test/").unwrap());
        assert_eq!(read_buckets(&conn).len(), 1);
        let resend = scan_pass(&conn, &cfg).unwrap();
        assert_eq!(resend.records_accepted, 0);
        assert_eq!(resend.dirty_buckets_sent, 1);

        // Switching to a different server URL atomically clears local token state and rebinds
        // META_TOKEN_STATE_SERVER so the new server gets a clean backfill.
        assert!(ensure_token_state_server(&conn, "https://other.example.test").unwrap());
        assert_eq!(read_buckets(&conn).len(), 0);
        let rescan = scan_pass(&conn, &cfg).unwrap();
        assert_eq!(rescan.records_accepted, 1);
        assert_eq!(rescan.dirty_buckets_sent, 1);
    }

    #[test]
    fn claude_dedupe_growth_across_minute_and_delayed_1h_split() {
        let tmp = TempDir::new("claude_dedupe_orig");
        let conn = open_db(tmp.path().join("aoc.db")).unwrap();
        let projects = tmp.path().join("projects");
        let now = now_ms();
        let m1 = floor_minute_ms(now - 180_000);
        let m2 = m1 + 60_000;
        let ts1 = ms_to_rfc3339_utc(m1 + 55_000);
        let ts2 = ms_to_rfc3339_utc(m2 + 5_000);
        let file = projects.join("p/s.jsonl");

        // Line 1 in minute 1 under acct_a: cache_creation_input_tokens=1000 with NO 1h breakdown yet, output=10.
        let line1 = format!(
            r#"{{"type":"assistant","timestamp":"{ts1}","requestId":"req_x","message":{{"id":"msg_x","model":"claude-sonnet-4-5","usage":{{"input_tokens":100,"cache_read_input_tokens":500,"cache_creation_input_tokens":1000,"output_tokens":10}}}}}}"#
        );
        write_file(&file, &format!("{line1}\n"));

        let cfg1 = ScanConfig {
            claude_projects_dir: Some(projects.clone()),
            grok_home: None,
            codex_sessions_dir: None,
            claude_account: Some("acct_a".into()),
            claude_identity_unverified: false,
            codex_fallback_account: None,
            now_ms: now,
            byte_budget: DEFAULT_PASS_BYTE_BUDGET,
            enqueue_outbox: true,
        };
        assert_eq!(scan_pass(&conn, &cfg1).unwrap().records_accepted, 1);
        let b_after_1 = read_buckets(&conn);
        assert_eq!(b_after_1.len(), 1);
        assert_eq!(b_after_1[0].bucket_at, ms_to_rfc3339_utc(m1));
        assert_eq!(b_after_1[0].account, "acct_a");
        assert_eq!(b_after_1[0].cache_write_5m, 1000);
        assert_eq!(b_after_1[0].cache_write_1h, 0);
        assert_eq!(b_after_1[0].output, 10);
        assert_eq!(b_after_1[0].requests, 1);

        // Ack bucket 1 so it becomes clean.
        let envs1 = read_outbox_envelopes(&conn);
        crate::outbox::store::outbox_remove_acknowledged(
            &conn,
            &envs1[0].stream_id,
            &[(envs1[0].event_id.clone(), envs1[0].seq)],
        )
        .unwrap();

        // Line 2 for the SAME dedupe key in minute 2 (and even after an account switch to acct_b):
        // output grows to 85 and the 1h breakdown (600) appears while total cache creation stays 1000.
        let line2 = format!(
            r#"{{"type":"assistant","timestamp":"{ts2}","requestId":"req_x","message":{{"id":"msg_x","model":"claude-sonnet-4-5","usage":{{"input_tokens":100,"cache_read_input_tokens":500,"cache_creation_input_tokens":1000,"cache_creation":{{"ephemeral_1h_input_tokens":600}},"output_tokens":85}}}}}}"#
        );
        {
            let mut f = std::fs::OpenOptions::new().append(true).open(&file).unwrap();
            writeln!(f, "{line2}").unwrap();
        }
        let cfg2 = ScanConfig {
            claude_account: Some("acct_b".into()),
            ..cfg1
        };
        let s2 = scan_pass(&conn, &cfg2).unwrap();
        assert_eq!(s2.records_accepted, 1);
        assert_eq!(s2.dirty_buckets_sent, 1);

        // Still ONLY ONE bucket — the original (m1, acct_a) — with 5m=400, 1h=600 (total 1000,
        // no double count!), output=85, requests=1.
        let b_after_2 = read_buckets(&conn);
        assert_eq!(b_after_2.len(), 1);
        assert_eq!(b_after_2[0].bucket_at, ms_to_rfc3339_utc(m1));
        assert_eq!(b_after_2[0].account, "acct_a");
        assert_eq!(b_after_2[0].cache_write_5m, 400);
        assert_eq!(b_after_2[0].cache_write_1h, 600);
        assert_eq!(b_after_2[0].output, 85);
        assert_eq!(b_after_2[0].requests, 1);
    }

    #[test]
    fn same_prefix_file_rewrite_past_old_offset_rescans_from_zero() {
        let tmp = TempDir::new("rewrite");
        let conn = open_db(tmp.path().join("aoc.db")).unwrap();
        let projects = tmp.path().join("projects");
        let now = now_ms();
        let ts = ms_to_rfc3339_utc(now - 30_000);
        let file = projects.join("p/s.jsonl");

        // Shared prefix > 256 bytes so head_hash stays identical after the rewrite.
        let padding = "x".repeat(300);
        let line1 = format!(
            r#"{{"type":"assistant","timestamp":"{ts}","requestId":"r1","pad":"{padding}","message":{{"id":"m1","model":"claude-sonnet-4-5","usage":{{"input_tokens":10,"output_tokens":5}}}}}}"#
        );
        assert!(line1.len() > HEAD_SAMPLE_BYTES);
        let line2_old = format!(
            r#"{{"type":"assistant","timestamp":"{ts}","requestId":"r2_old","message":{{"id":"m2_old","model":"claude-sonnet-4-5","usage":{{"input_tokens":20,"output_tokens":5}}}}}}"#
        );
        let line2_new = format!(
            r#"{{"type":"assistant","timestamp":"{ts}","requestId":"r2_new","message":{{"id":"m2_new","model":"claude-sonnet-4-5","usage":{{"input_tokens":30,"output_tokens":7}}}}}}"#
        );
        let line3_new = format!(
            r#"{{"type":"assistant","timestamp":"{ts}","requestId":"r3_new","message":{{"id":"m3_new","model":"claude-sonnet-4-5","usage":{{"input_tokens":40,"output_tokens":9}}}}}}"#
        );

        write_file(&file, &format!("{line1}\n{line2_old}\n"));
        let cfg = ScanConfig {
            claude_projects_dir: Some(projects),
            grok_home: None,
            codex_sessions_dir: None,
            claude_account: Some("acct1".into()),
            claude_identity_unverified: false,
            codex_fallback_account: None,
            now_ms: now,
            byte_budget: DEFAULT_PASS_BYTE_BUDGET,
            enqueue_outbox: false,
        };
        assert_eq!(scan_pass(&conn, &cfg).unwrap().records_accepted, 2);

        // Rewrite keeping identical >256B prefix (line1), replacing line2_old with line2_new,
        // and growing past the old file size with line3_new.
        let rewritten = format!("{line1}\n{line2_new}\n{line3_new}\n");
        assert!(rewritten.len() > line1.len() + line2_old.len() + 2);
        write_file(&file, &rewritten);

        // Tail hash before old offset mismatches -> rescans from 0; line1 is deduped, while both
        // line2_new (before old offset!) and line3_new are counted.
        let s2 = scan_pass(&conn, &cfg).unwrap();
        assert_eq!(s2.records_accepted, 2);
        let buckets = read_buckets(&conn);
        assert_eq!(buckets.len(), 1);
        // r1(10) + r2_old(20) + r2_new(30) + r3_new(40) = 100 (r1 NOT double counted!)
        assert_eq!(buckets[0].uncached_input, 100);
        assert_eq!(buckets[0].requests, 4);
    }

    #[test]
    fn persisted_backfill_cutoff_survives_multipass_clock_advance() {
        let tmp = TempDir::new("backfill_cutoff");
        let conn = open_db(tmp.path().join("aoc.db")).unwrap();
        let projects = tmp.path().join("projects");
        let t0 = now_ms();

        // File 1 (newer mtime, scanned first on pass 1): fills the small byte budget.
        let ts_recent = ms_to_rfc3339_utc(t0 - 60_000);
        let mut big = String::new();
        for i in 0..4 {
            big.push_str(&format!(
                r#"{{"type":"assistant","timestamp":"{ts_recent}","requestId":"rn{i}","message":{{"id":"mn{i}","model":"claude-sonnet-4-5","usage":{{"input_tokens":10,"output_tokens":5}}}}}}"#
            ));
            big.push('\n');
        }
        let f_new = projects.join("p/new.jsonl");
        write_file(&f_new, &big);

        // File 2 (older mtime, near the 8-day edge: t0 - 8d + 30 min): scanned on a later pass
        // when the clock has advanced by 2 hours past t0.
        let edge_ts_ms = t0 - BACKFILL_WINDOW_MS + 30 * 60_000;
        let ts_edge = ms_to_rfc3339_utc(edge_ts_ms);
        let f_old = projects.join("p/old.jsonl");
        write_file(
            &f_old,
            &format!(
                concat!(
                    r#"{{"type":"assistant","timestamp":"{ts_edge}","requestId":"redge","message":{{"id":"medge","model":"claude-sonnet-4-5","usage":{{"input_tokens":77,"output_tokens":11}}}}}}"#,
                    "\n"
                ),
                ts_edge = ts_edge
            ),
        );
        // Make f_old's mtime slightly older than f_new so f_new is scanned first, while still >= cutoff.
        let old_mtime = std::time::UNIX_EPOCH + Duration::from_millis(edge_ts_ms as u64);
        std::fs::File::options()
            .write(true)
            .open(&f_old)
            .unwrap()
            .set_modified(old_mtime)
            .unwrap();

        let mut cfg = ScanConfig {
            claude_projects_dir: Some(projects),
            grok_home: None,
            codex_sessions_dir: None,
            claude_account: Some("a".into()),
            claude_identity_unverified: false,
            codex_fallback_account: None,
            now_ms: t0,
            byte_budget: 250,
            enqueue_outbox: false,
        };

        // Pass 1 at t0: hits budget, persists initial backfill cutoff (t0 - 8d).
        let s1 = scan_pass(&conn, &cfg).unwrap();
        assert!(s1.more_remaining);
        assert_eq!(
            meta_get(&conn, META_TOKEN_BACKFILL_CUTOFF_MS).unwrap(),
            Some((t0 - BACKFILL_WINDOW_MS).to_string())
        );

        // Subsequent passes run 2 hours later (rolling now - 8d would exclude edge_ts_ms!).
        cfg.now_ms = t0 + 2 * 3_600_000;
        let mut passes = 1;
        loop {
            passes += 1;
            let s = scan_pass(&conn, &cfg).unwrap();
            if !s.more_remaining {
                break;
            }
            assert!(passes < 20);
        }
        assert_eq!(meta_get(&conn, META_TOKEN_BACKFILL_DONE).unwrap().as_deref(), Some("1"));
        assert_eq!(meta_get(&conn, META_TOKEN_BACKFILL_CUTOFF_MS).unwrap(), None);

        // The edge record at t0 - 8d + 30m was NOT dropped!
        let buckets = read_buckets(&conn);
        let edge_bucket = buckets
            .iter()
            .find(|b| b.bucket_at == ms_to_rfc3339_utc(floor_minute_ms(edge_ts_ms)))
            .expect("edge record near initial 8-day cutoff should have been captured");
        assert_eq!(edge_bucket.uncached_input, 77);
    }

    #[test]
    fn strict_line_budget_and_oversized_or_unterminated_line_skip() {
        let tmp = TempDir::new("line_limits");
        let conn = open_db(tmp.path().join("aoc.db")).unwrap();
        let projects = tmp.path().join("projects");
        let now = now_ms();
        let ts = ms_to_rfc3339_utc(now - 30_000);

        let line1 = format!(
            r#"{{"type":"assistant","timestamp":"{ts}","requestId":"r1","message":{{"id":"m1","model":"claude-sonnet-4-5","usage":{{"input_tokens":10,"output_tokens":5}}}}}}"#
        );
        // Oversized terminated line (> test max_line_bytes=512)
        let huge_terminated = format!(r#"{{"type":"user","blob":"{}"}}"#, "A".repeat(700));
        let line2 = format!(
            r#"{{"type":"assistant","timestamp":"{ts}","requestId":"r2","message":{{"id":"m2","model":"claude-sonnet-4-5","usage":{{"input_tokens":25,"output_tokens":8}}}}}}"#
        );
        // Oversized unterminated line at EOF (> test max_line_bytes=512, no trailing newline)
        let huge_unterminated = format!(r#"{{"type":"user","blob":"{}"}}"#, "B".repeat(700));

        write_file(
            &projects.join("p/s.jsonl"),
            &format!("{line1}\n{huge_terminated}\n{line2}\n{huge_unterminated}"),
        );

        let cfg = ScanConfig {
            claude_projects_dir: Some(projects),
            grok_home: None,
            codex_sessions_dir: None,
            claude_account: Some("a".into()),
            claude_identity_unverified: false,
            codex_fallback_account: None,
            now_ms: now,
            byte_budget: 250,
            enqueue_outbox: false,
        };

        // Pass 1: reads line1 (<= 250B), then hits strict remaining budget on huge_terminated
        // without reading it in pass 1.
        let s1 = scan_pass_with_max_line(&conn, &cfg, 512).unwrap();
        assert!(s1.bytes_read <= cfg.byte_budget);
        assert_eq!(s1.records_accepted, 1);
        assert!(s1.more_remaining);

        // Subsequent passes skip huge_terminated in bounded chunks (never > max_line_bytes=512),
        // parse line2, skip huge_unterminated, and finish!
        let mut passes = 1;
        loop {
            passes += 1;
            let s = scan_pass_with_max_line(&conn, &cfg, 512).unwrap();
            assert!(
                s.bytes_read <= 512,
                "pass {passes} exceeded max_line_bytes cap: {}",
                s.bytes_read
            );
            if !s.more_remaining {
                break;
            }
            assert!(passes < 20, "oversized or unterminated line stalled scanner");
        }
        let buckets = read_buckets(&conn);
        assert_eq!(buckets.len(), 1);
        assert_eq!(buckets[0].uncached_input, 35);
        assert_eq!(buckets[0].requests, 2);

        // Re-scanning does not stall or re-read the skipped huge unterminated tail.
        let s_idle = scan_pass_with_max_line(&conn, &cfg, 512).unwrap();
        assert_eq!(s_idle.bytes_read, 0);
        assert!(!s_idle.more_remaining);
    }

    #[test]
    fn large_line_deferred_starts_next_pass_without_starvation_and_caps_overrun() {
        let tmp = TempDir::new("starvation");
        let conn = open_db(tmp.path().join("aoc.db")).unwrap();
        let projects = tmp.path().join("projects");
        let now = now_ms();
        let ts = ms_to_rfc3339_utc(now - 30_000);

        // Older file B has a valid line larger than byte_budget (400B > 250B, <= 600B cap),
        // followed by a huge oversized line (1500B > 600B cap), followed by another valid line.
        let file_b = projects.join("p").join("older_large.jsonl");
        let large_valid = format!(
            r#"{{"type":"assistant","timestamp":"{ts}","requestId":"rb1","pad":"{}","message":{{"id":"mb1","model":"claude-sonnet-4-5","usage":{{"input_tokens":77,"output_tokens":13}}}}}}"#,
            "P".repeat(260)
        );
        assert!(large_valid.len() > 250 && large_valid.len() < 600);
        let huge_oversized = format!(r#"{{"type":"user","blob":"{}"}}"#, "Z".repeat(1500));
        let after_huge = format!(
            r#"{{"type":"assistant","timestamp":"{ts}","requestId":"rb2","message":{{"id":"mb2","model":"claude-sonnet-4-5","usage":{{"input_tokens":23,"output_tokens":7}}}}}}"#
        );
        write_file(&file_b, &format!("{large_valid}\n{huge_oversized}\n{after_huge}\n"));
        // Make file B's mtime older than file A so mtime sorting puts A first.
        let older_mtime = std::time::UNIX_EPOCH + Duration::from_millis((now - 120_000) as u64);
        std::fs::File::options()
            .write(true)
            .open(&file_b)
            .unwrap()
            .set_modified(older_mtime)
            .unwrap();

        // Active newer file A gets fresh appends on every pass.
        let file_a = projects.join("p/active_newer.jsonl");
        let line_a1 = format!(
            r#"{{"type":"assistant","timestamp":"{ts}","requestId":"ra1","message":{{"id":"ma1","model":"claude-sonnet-4-5","usage":{{"input_tokens":10,"output_tokens":5}}}}}}"#
        );
        write_file(&file_a, &format!("{line_a1}\n"));

        let cfg = ScanConfig {
            claude_projects_dir: Some(projects),
            grok_home: None,
            codex_sessions_dir: None,
            claude_account: Some("a".into()),
            claude_identity_unverified: false,
            codex_fallback_account: None,
            now_ms: now,
            byte_budget: 250,
            enqueue_outbox: false,
        };

        // Pass 1: reads newer file A (consumes ~160B), reaches file B, defers file B because
        // `large_valid` exceeds remaining budget, and records file B in META_TOKEN_DEFERRED_FILE.
        let s1 = scan_pass_with_max_line(&conn, &cfg, 600).unwrap();
        assert_eq!(s1.records_accepted, 1);
        assert!(s1.more_remaining);
        assert_eq!(
            meta_get(&conn, META_TOKEN_DEFERRED_FILE).unwrap(),
            Some(path_key(&file_b))
        );

        // Append a brand-new line to active file A (keeping A strictly newer than B!).
        {
            let mut f = std::fs::OpenOptions::new().append(true).open(&file_a).unwrap();
            writeln!(
                f,
                r#"{{"type":"assistant","timestamp":"{ts}","requestId":"ra2","message":{{"id":"ma2","model":"claude-sonnet-4-5","usage":{{"input_tokens":15,"output_tokens":6}}}}}}"#
            )
            .unwrap();
        }

        // Pass 2: MUST start with deferred file B first, reading `large_valid` (overrunning
        // byte_budget=250 up to max_line_bytes=600) instead of starving behind file A!
        let s2 = scan_pass_with_max_line(&conn, &cfg, 600).unwrap();
        assert!(s2.bytes_read > cfg.byte_budget && s2.bytes_read <= 600);
        assert_eq!(s2.records_accepted, 1);
        let b_after_2 = read_buckets(&conn);
        // ra1(10) + rb1(77) = 87 proves file B's large line was processed on pass 2!
        assert_eq!(b_after_2[0].uncached_input, 87);

        // Drain remaining passes: every pass obeys max_line_bytes=600 and converges.
        let mut passes = 2;
        loop {
            passes += 1;
            let s = scan_pass_with_max_line(&conn, &cfg, 600).unwrap();
            assert!(
                s.bytes_read <= 600,
                "pass {passes} exceeded max_line_bytes=600: {}",
                s.bytes_read
            );
            if !s.more_remaining {
                break;
            }
            assert!(passes < 20, "scanner did not converge");
        }
        assert_eq!(meta_get(&conn, META_TOKEN_DEFERRED_FILE).unwrap(), None);

        let final_buckets = read_buckets(&conn);
        assert_eq!(final_buckets.len(), 1);
        // ra1(10) + ra2(15) + rb1(77) + rb2(23) = 125
        assert_eq!(final_buckets[0].uncached_input, 125);
        assert_eq!(final_buckets[0].requests, 4);
    }

    #[test]
    fn dedupe_keys_prune_by_original_bucket_and_growth_on_pruned_bucket_ignored() {
        let tmp = TempDir::new("prune_dedupe");
        let conn = open_db(tmp.path().join("aoc.db")).unwrap();
        let projects = tmp.path().join("projects");
        let file = projects.join("p/s.jsonl");

        // Part A: key created at t0, grows 5 days later (advancing seen_at_ms to t0 + 5d).
        // When now advances to t0 + 11d, both bucket and dedupe key MUST be pruned by t0
        // (original bucket_at_ms), NOT kept alive by seen_at_ms!
        let t0 = floor_minute_ms(now_ms() - 12 * 86_400_000);
        let ts0 = ms_to_rfc3339_utc(t0 + 10_000);
        let ts5d = ms_to_rfc3339_utc(t0 + 5 * 86_400_000);

        write_file(
            &file,
            &format!(
                "{}\n",
                format!(
                    r#"{{"type":"assistant","timestamp":"{ts0}","requestId":"r_old","message":{{"id":"m_old","model":"claude-sonnet-4-5","usage":{{"input_tokens":100,"output_tokens":10}}}}}}"#
                )
            ),
        );

        let mut cfg = ScanConfig {
            claude_projects_dir: Some(projects.clone()),
            grok_home: None,
            codex_sessions_dir: None,
            claude_account: Some("acct1".into()),
            claude_identity_unverified: false,
            codex_fallback_account: None,
            now_ms: t0 + 60_000,
            byte_budget: DEFAULT_PASS_BYTE_BUDGET,
            enqueue_outbox: true,
        };
        assert_eq!(scan_pass(&conn, &cfg).unwrap().records_accepted, 1);
        // Ack carrier 1 so Pass 2's growth immediately enqueues carrier 2.
        for env in read_outbox_envelopes(&conn) {
            crate::outbox::store::outbox_remove_acknowledged(
                &conn,
                &env.stream_id,
                &[(env.event_id, env.seq)],
            )
            .unwrap();
        }

        // Append growth 5 days later -> advances seen_at_ms, updates original t0 bucket.
        {
            let mut f = std::fs::OpenOptions::new().append(true).open(&file).unwrap();
            writeln!(
                f,
                r#"{{"type":"assistant","timestamp":"{ts5d}","requestId":"r_old","message":{{"id":"m_old","model":"claude-sonnet-4-5","usage":{{"input_tokens":100,"output_tokens":50}}}}}}"#
            )
            .unwrap();
        }
        cfg.now_ms = t0 + 5 * 86_400_000 + 60_000;
        let s_grow = scan_pass(&conn, &cfg).unwrap();
        assert_eq!(s_grow.records_accepted, 1);
        assert_eq!(s_grow.dirty_buckets_sent, 1);

        // Ack carrier 2 so the t0 bucket is clean and eligible for 10-day retention pruning.
        for env in read_outbox_envelopes(&conn) {
            crate::outbox::store::outbox_remove_acknowledged(
                &conn,
                &env.stream_id,
                &[(env.event_id, env.seq)],
            )
            .unwrap();
        }

        // Advance to t0 + 11 days (> 10-day horizon for t0, < 10-day horizon for t0 + 5d).
        cfg.now_ms = t0 + 11 * 86_400_000;
        scan_pass(&conn, &cfg).unwrap();

        let remaining_buckets: i64 = conn
            .query_row("SELECT COUNT(*) FROM token_usage_buckets", [], |r| r.get(0))
            .unwrap();
        let remaining_dedupe: i64 = conn
            .query_row("SELECT COUNT(*) FROM token_dedupe_keys", [], |r| r.get(0))
            .unwrap();
        assert_eq!(remaining_buckets, 0, "clean original bucket past 10d must be pruned");
        assert_eq!(
            remaining_dedupe, 0,
            "dedupe key must prune by original bucket_at_ms, never by seen_at_ms"
        );

        // Part B: defensive guard — if a dedupe key exists whose original bucket no longer exists,
        // subsequent growth for that key MUST be ignored and never recreate a 0-request partial bucket.
        let now = now_ms();
        let ts_now = ms_to_rfc3339_utc(now - 30_000);
        let file2 = projects.join("p/s2.jsonl");
        write_file(
            &file2,
            &format!(
                "{}\n",
                format!(
                    r#"{{"type":"assistant","timestamp":"{ts_now}","requestId":"r_gone","message":{{"id":"m_gone","model":"claude-sonnet-4-5","usage":{{"input_tokens":200,"output_tokens":20}}}}}}"#
                )
            ),
        );
        cfg.now_ms = now;
        cfg.enqueue_outbox = false;
        assert_eq!(scan_pass(&conn, &cfg).unwrap().records_accepted, 1);
        assert_eq!(read_buckets(&conn).len(), 1);

        // Remove the original bucket row (leaving the dedupe key behind).
        conn.execute("DELETE FROM token_usage_buckets", []).unwrap();

        // Append growth for the same key.
        {
            let mut f = std::fs::OpenOptions::new().append(true).open(&file2).unwrap();
            writeln!(
                f,
                r#"{{"type":"assistant","timestamp":"{ts_now}","requestId":"r_gone","message":{{"id":"m_gone","model":"claude-sonnet-4-5","usage":{{"input_tokens":200,"output_tokens":95}}}}}}"#
            )
            .unwrap();
        }
        let s_growth = scan_pass(&conn, &cfg).unwrap();
        assert_eq!(s_growth.records_accepted, 0);
        assert!(
            read_buckets(&conn).is_empty(),
            "growth for a key whose original bucket no longer exists must not recreate a partial bucket"
        );
    }

    #[test]
    fn destination_check_fails_closed_without_scanning_or_enqueueing() {
        let tmp = TempDir::new("fail_closed");
        let conn = open_db(tmp.path().join("aoc.db")).unwrap();
        let projects = tmp.path().join("projects");
        let now = now_ms();
        let ts = ms_to_rfc3339_utc(now - 30_000);
        write_file(
            &projects.join("p/s.jsonl"),
            &format!(
                "{}\n",
                format!(
                    r#"{{"type":"assistant","timestamp":"{ts}","requestId":"r1","message":{{"id":"m1","model":"claude-sonnet-4-5","usage":{{"input_tokens":100,"output_tokens":50}}}}}}"#
                )
            ),
        );

        let cfg = ScanConfig {
            claude_projects_dir: Some(projects),
            grok_home: None,
            codex_sessions_dir: None,
            claude_account: Some("acct1".into()),
            claude_identity_unverified: false,
            codex_fallback_account: None,
            now_ms: now,
            byte_budget: DEFAULT_PASS_BYTE_BUDGET,
            enqueue_outbox: true,
        };

        let mut server_checked = false;
        // Empty server URL fails destination verification -> MUST fail closed (no scan, no enqueue).
        let err = run_background_pass(&conn, "   ", &mut server_checked, &cfg);
        assert!(err.is_err());
        assert!(!server_checked);
        assert!(read_buckets(&conn).is_empty());
        assert!(read_outbox_envelopes(&conn).is_empty());
        assert!(load_cursors(&conn).unwrap().is_empty());

        // Valid server URL succeeds, binds destination, scans, and enqueues.
        let ok = run_background_pass(&conn, "https://aoc.example.test", &mut server_checked, &cfg)
            .unwrap();
        assert!(server_checked);
        assert_eq!(ok.records_accepted, 1);
        assert_eq!(ok.dirty_buckets_sent, 1);
    }

    #[test]
    fn unverified_claude_identity_pauses_claude_while_codex_continues() {
        let tmp = TempDir::new("unverified_claude");
        let conn = open_db(tmp.path().join("aoc.db")).unwrap();
        let claude_projects = tmp.path().join("claude_projects");
        let codex_sessions = tmp.path().join("codex_sessions");
        let now = now_ms();
        let ts = ms_to_rfc3339_utc(now - 30_000);

        write_file(
            &claude_projects.join("p/s.jsonl"),
            &format!(
                "{}\n",
                format!(
                    r#"{{"type":"assistant","timestamp":"{ts}","requestId":"rc1","message":{{"id":"mc1","model":"claude-sonnet-4-5","usage":{{"input_tokens":100,"output_tokens":50}}}}}}"#
                )
            ),
        );
        let codex_body = [
            format!(
                r#"{{"timestamp":"{ts}","type":"session_meta","payload":{{"id":"sess-1","creator_account_id":"codex-acct-1"}}}}"#
            ),
            format!(
                r#"{{"timestamp":"{ts}","type":"turn_context","payload":{{"model":"gpt-5.4","turn_id":"t1"}}}}"#
            ),
            format!(
                r#"{{"timestamp":"{ts}","type":"token_usage_record","payload":{{"response_id":"resp_1","usage":{{"input_tokens":500,"cached_input_tokens":400,"output_tokens":50,"reasoning_output_tokens":10,"total_tokens":550}}}}}}"#
            ),
        ]
        .join("\n")
            + "\n";
        write_file(&codex_sessions.join("2026/12/06/rollout.jsonl"), &codex_body);

        // Pass 1: Claude identity is unverified after a credentials-only change.
        // Claude transcripts MUST NOT be read (cursors don't advance), while Codex continues!
        let cfg_unverified = ScanConfig {
            claude_projects_dir: Some(claude_projects.clone()),
            grok_home: None,
            codex_sessions_dir: Some(codex_sessions.clone()),
            claude_account: None,
            claude_identity_unverified: true,
            codex_fallback_account: None,
            now_ms: now,
            byte_budget: DEFAULT_PASS_BYTE_BUDGET,
            enqueue_outbox: false,
        };
        let s1 = scan_pass(&conn, &cfg_unverified).unwrap();
        assert_eq!(s1.records_accepted, 1);
        let b1 = read_buckets(&conn);
        assert_eq!(b1.len(), 1);
        assert_eq!(b1[0].provider, Provider::Codex);
        // No Claude cursor advanced, and backfill is NOT marked done while Claude is paused.
        let cursors_after_1 = load_cursors(&conn).unwrap();
        assert!(cursors_after_1
            .values()
            .all(|c| c.provider == Provider::Codex));
        assert_ne!(
            meta_get(&conn, META_TOKEN_BACKFILL_DONE).unwrap().as_deref(),
            Some("1")
        );

        // Pass 2: quota module resolves the new Claude credential generation.
        // Claude transcript is now read from offset 0 (nothing lost!) under the new account.
        let cfg_verified = ScanConfig {
            claude_account: Some("acct_new_verified".into()),
            claude_identity_unverified: false,
            ..cfg_unverified
        };
        let s2 = scan_pass(&conn, &cfg_verified).unwrap();
        assert_eq!(s2.records_accepted, 1);
        let b2 = read_buckets(&conn);
        assert_eq!(b2.len(), 2);
        let claude_bucket = b2
            .iter()
            .find(|b| b.provider == Provider::ClaudeCode)
            .expect("claude bucket should now be scanned");
        assert_eq!(claude_bucket.account, "acct_new_verified");
        assert_eq!(claude_bucket.uncached_input, 100);
        assert_eq!(claude_bucket.output, 50);
        assert_eq!(
            meta_get(&conn, META_TOKEN_BACKFILL_DONE).unwrap().as_deref(),
            Some("1")
        );
    }

    #[test]
    fn rfc3339_parser_supports_z_and_offsets() {
        assert_eq!(
            parse_rfc3339_ms("2026-12-06T12:00:00Z"),
            parse_rfc3339_ms("2026-12-06T07:00:00-05:00")
        );
        assert_eq!(
            parse_rfc3339_ms("2026-12-06T12:00:00.250Z"),
            parse_rfc3339_ms("2026-12-06T14:00:00.25+02:00")
        );
        assert_eq!(parse_rfc3339_ms("2026-02-30T00:00:00Z"), None);
    }

    /// `cargo test -p aoc-observer tokens_probe_24h -- --ignored --nocapture`:
    /// Read-only scan of the real `~/.claude/projects` and `~/.codex/sessions` on this machine,
    /// printing per `(provider, model)` token totals over a fixed, minute-aligned half-open window
    /// `[AOC_TOKENS_FROM, AOC_TOKENS_TO)` (default: the last full 24 hours ending at the previous
    /// whole minute).
    #[test]
    #[ignore]
    fn tokens_probe_24h() {
        let tmp = TempDir::new("probe");
        let conn = open_db(tmp.path().join("probe.db")).unwrap();
        let now = now_ms();
        let to_ms = std::env::var("AOC_TOKENS_TO")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(|v| {
                let parsed = parse_rfc3339_ms(&v)
                    .unwrap_or_else(|| panic!("invalid AOC_TOKENS_TO RFC3339 timestamp: {v}"));
                floor_minute_ms(parsed)
            })
            .unwrap_or_else(|| floor_minute_ms(now));
        let from_ms = std::env::var("AOC_TOKENS_FROM")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(|v| {
                let parsed = parse_rfc3339_ms(&v)
                    .unwrap_or_else(|| panic!("invalid AOC_TOKENS_FROM RFC3339 timestamp: {v}"));
                floor_minute_ms(parsed)
            })
            .unwrap_or_else(|| to_ms - 24 * 3_600_000);
        assert!(
            from_ms < to_ms,
            "AOC_TOKENS_FROM ({}) must be before AOC_TOKENS_TO ({})",
            ms_to_rfc3339_utc(from_ms),
            ms_to_rfc3339_utc(to_ms)
        );

        // TODO(review2 #9): derive the probe scan cutoff from the requested [from, to) bounds.
        let mut cfg = ScanConfig::from_env(now.max(to_ms));
        cfg.enqueue_outbox = false;

        let mut passes = 0usize;
        let mut total_bytes = 0u64;
        let mut total_files = 0usize;
        loop {
            passes += 1;
            let s = scan_pass(&conn, &cfg).unwrap();
            total_bytes += s.bytes_read;
            total_files += s.files_scanned;
            if !s.more_remaining || passes >= 2_000 {
                break;
            }
        }

        let mut stmt = conn
            .prepare(
                "SELECT provider, model, \
                        SUM(uncached_input), SUM(cache_read), SUM(cache_write_5m), SUM(cache_write_1h), \
                        SUM(output), SUM(reasoning), SUM(requests) \
                 FROM token_usage_buckets \
                 WHERE bucket_at_ms >= ?1 AND bucket_at_ms < ?2 \
                 GROUP BY provider, model \
                 ORDER BY provider ASC, model ASC",
            )
            .unwrap();

        let rows: Vec<(String, String, i64, i64, i64, i64, i64, i64, i64)> = stmt
            .query_map(params![from_ms, to_ms], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                ))
            })
            .unwrap()
            .map(|r| r.unwrap())
            .collect();

        println!(
            "tokens_probe_24h: from={} to={} (half-open [from, to)) passes={passes} files_touched={total_files} bytes_read={total_bytes}",
            ms_to_rfc3339_utc(from_ms),
            ms_to_rfc3339_utc(to_ms),
        );
        let mut by_provider: BTreeMap<String, i64> = BTreeMap::new();
        for (prov, model, uncached, cache_read, cw5, cw1, out, reas, reqs) in &rows {
            let total = uncached + cache_read + cw5 + cw1 + out;
            *by_provider.entry(prov.clone()).or_default() += total;
            println!(
                "  {prov:<11} {model:<32} reqs={reqs:<5} total={total:<10} uncached={uncached:<8} cache_read={cache_read:<10} cw5m={cw5:<8} cw1h={cw1:<8} out={out:<8} reasoning={reas}"
            );
        }
        if rows.is_empty() {
            println!("  (no token usage found in window)");
        } else {
            for (prov, tot) in by_provider {
                println!("  subtotal {prov}: {tot} tokens");
            }
        }
    }
}
