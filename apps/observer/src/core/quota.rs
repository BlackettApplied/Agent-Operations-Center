//! The agent accounts signed in on this machine, and the weekly (7-day) usage quota of each, so
//! the wall can show how much of each account's week is left and the owner can switch before one
//! runs out. An account is reported as soon as it is signed in, before there is a figure for it.
//!
//! - **Claude Code**: asks Anthropic every two minutes with the login Claude Code keeps in
//!   `~/.claude/.credentials.json`: the profile endpoint says whose login it is (once per token)
//!   and the usage endpoint gives the figure, so the figure is always credited to the token's own
//!   account. The token is only ever sent there, is never stored or reported, and is never
//!   refreshed here (a refresh would sign Claude Code out). While it is expired, or where it lives
//!   in the macOS Keychain, the figure Claude Code itself cached in `~/.claude.json` is used, for
//!   the account that cache names.
//! - **Codex**: the newest weekly `rate_limits` record in its session transcripts (Codex writes
//!   one with every model reply), from sessions the signed-in account (`~/.codex/auth.json`)
//!   created. After an AOC switch the session must also have started since the switch.
//! - **Antigravity**: asks the local hub every running `agy` keeps (announced in
//!   `~/.gemini/antigravity/daemon/hub_<port>.json`, with the token it wants back) for the
//!   account's quota summary. Antigravity has two weekly quotas per account, each its own pool
//!   (`gemini`, and `3p` for Claude and GPT models); both are reported. Only that loopback hub is
//!   ever asked, and its token is never stored or reported. Nothing is reported while no `agy` is
//!   running (the server keeps the last figure).
//! - **Grok**: the signed-in account's plan limits from `grok usage --json`.
//!
//! Snapshots take the background thread's cached readings.

pub mod collector;
pub(crate) mod grok;

use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aoc_protocol::wire::{ExtraUsage, QuotaLimit, QuotaReading};
use aoc_protocol::QuotaProvider;
use serde_json::Value;
use sha2::{Digest, Sha256};

const REFRESH: Duration = Duration::from_secs(60);
/// Between usage requests for one Claude login. Once a minute gets refused after about nine
/// requests, and each refusal costs `BACKOFF`. Just under two passes, so every second pass asks.
const CLAUDE_REFRESH: Duration = Duration::from_secs(110);
/// How long a Claude plan name stands. An upgrade keeps the sign-in, so only asking again shows it.
const PLAN_REFRESH_MS: i64 = 15 * 60_000;
/// After the endpoint says to slow down.
const BACKOFF: Duration = Duration::from_secs(10 * 60);
const PROFILE_URL: &str = "https://api.anthropic.com/api/oauth/profile";
const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const WEEK_MINS: u64 = 7 * 24 * 60;
/// How much of each recent Codex transcript is searched for its latest weekly record.
const CODEX_TAIL: u64 = 512 * 1024;
/// Transcripts considered: the most recently written few, from this many day folders back.
const CODEX_FILES: usize = 4;
const CODEX_DAY_DIRS: usize = 14;
/// Size caps on what is read: config files, the credentials file, a transcript's first line and
/// an endpoint's answer.
const MAX_CONFIG: u64 = 64 * 1024 * 1024;
const MAX_SMALL: u64 = 1024 * 1024;

const POLICY_UNKNOWN: u8 = 0;
const POLICY_DISABLED: u8 = 1;
const POLICY_ENABLED: u8 = 2;

/// Server-driven quota collection policy for this observer process.
/// Starts as [`QuotaPolicy::Unknown`] until the first `SnapshotResponse` arrives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QuotaPolicy {
    Unknown,
    Disabled,
    Enabled,
}

impl QuotaPolicy {
    fn from_u8(v: u8) -> Self {
        match v {
            POLICY_DISABLED => Self::Disabled,
            POLICY_ENABLED => Self::Enabled,
            _ => Self::Unknown,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct PassAborted;

#[derive(Clone, Debug, PartialEq)]
struct QuotaPass {
    readings: Vec<QuotaReading>,
    complete: bool,
}

struct QuotaGate {
    policy: AtomicU8,
    cache: Mutex<Option<(Option<i64>, QuotaPass)>>,
    grok: Mutex<Option<QuotaPass>>,
    grok_worker: Mutex<Option<std::thread::JoinHandle<()>>>,
    stop: AtomicBool,
    cancel_grok: AtomicBool,
    logins: std::sync::OnceLock<PathBuf>,
    collector_policy: std::sync::OnceLock<std::sync::Arc<collector::Policy>>,
    wake: (Mutex<u64>, Condvar),
    started: AtomicBool,
    /// An agent hit a limit: the next pass asks at once.
    ask_now: AtomicBool,
}

impl QuotaGate {
    const fn new() -> Self {
        Self {
            policy: AtomicU8::new(POLICY_UNKNOWN),
            cache: Mutex::new(None),
            grok: Mutex::new(None),
            grok_worker: Mutex::new(None),
            stop: AtomicBool::new(false),
            cancel_grok: AtomicBool::new(false),
            logins: std::sync::OnceLock::new(),
            collector_policy: std::sync::OnceLock::new(),
            wake: (Mutex::new(0), Condvar::new()),
            started: AtomicBool::new(false),
            ask_now: AtomicBool::new(false),
        }
    }

    fn policy(&self) -> QuotaPolicy {
        QuotaPolicy::from_u8(self.policy.load(Ordering::Acquire))
    }

    fn is_enabled(&self) -> bool {
        !self.stop.load(Ordering::Acquire)
            && self.policy() == QuotaPolicy::Enabled
            && self.collector_policy.get().is_none_or(|p| p.enabled())
    }

    /// Gate check called immediately before and after every individual provider step or sleep.
    fn ensure_enabled(&self) -> Result<(), PassAborted> {
        if self.is_enabled() {
            Ok(())
        } else {
            Err(PassAborted)
        }
    }

    /// Sleep for `duration` while enabled, waking immediately if disabled.
    fn sleep_while_enabled(&self, duration: Duration) -> Result<(), PassAborted> {
        self.ensure_enabled()?;
        let deadline = Instant::now() + duration;
        {
            let (lock, cvar) = &self.wake;
            let mut guard = match lock.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            while self.is_enabled() {
                let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                    break;
                };
                if remaining.is_zero() {
                    break;
                }
                guard = match cvar.wait_timeout(guard, remaining) {
                    Ok((g, result)) => {
                        if result.timed_out() {
                            break;
                        }
                        g
                    }
                    Err(p) => p.into_inner().0,
                };
            }
        }
        self.ensure_enabled()
    }

    fn set_enabled(&self, enabled: bool, spawn_worker: impl FnOnce()) {
        let next = if enabled { POLICY_ENABLED } else { POLICY_DISABLED };
        let should_spawn = {
            let (lock, cvar) = &self.wake;
            let mut generation = match lock.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            let prev = self.policy.swap(next, Ordering::AcqRel);
            if !enabled {
                self.cancel_grok.store(true, Ordering::Release);
                self.clear_readings();
            }
            // A fresh heartbeat can also renew an expired collector policy.
            if enabled && self.collector_policy.get().is_some() {
                cvar.notify_all();
            }
            if prev != next {
                *generation = generation.wrapping_add(1);
                cvar.notify_all();
                enabled && !self.started.swap(true, Ordering::AcqRel)
            } else {
                false
            }
        };
        if should_spawn {
            spawn_worker();
        }
    }

    fn clear_readings(&self) {
        if let Ok(mut c) = self.cache.lock() {
            *c = None;
        }
        if let Ok(mut c) = self.grok.lock() {
            *c = None;
        }
    }

    fn codex_since(&self) -> Option<i64> {
        super::accounts::codex_switched_at(self.logins.get()?)
    }

    fn completed_pass(&self) -> Option<QuotaPass> {
        let other = self.cache.lock().ok()?.clone();
        let grok = self.grok.lock().ok()?.clone();
        if !self.is_enabled() {
            return None;
        }
        // Each worker publishes independently. Only a full inventory can retire accounts.
        let Some((since, mut pass)) = other else {
            return grok.filter(|p| !p.readings.is_empty()).map(|p| QuotaPass { complete: false, ..p });
        };
        pass.complete &= grok.as_ref().is_some_and(|p| p.complete);
        if let Some(p) = grok {
            pass.readings.extend(p.readings);
        }
        // Discard a cached or in-flight scan across a switch, even after A -> B -> A.
        if pass.readings.iter().any(|r| r.provider == QuotaProvider::Codex)
            && since != self.codex_since()
        {
            pass.readings.retain(|r| r.provider != QuotaProvider::Codex);
        }
        Some(pass)
    }

    fn readings(&self) -> Vec<QuotaReading> {
        self.completed_pass().map(|pass| pass.readings).unwrap_or_default()
    }

    fn poll_once(
        &self,
        collect: &mut impl FnMut() -> Result<Vec<QuotaReading>, PassAborted>,
    ) -> bool {
        self.poll_scan(|| collect().map(|readings| QuotaPass { readings, complete: true }))
    }

    fn poll_scan(&self, collect: impl FnOnce() -> Result<QuotaPass, PassAborted>) -> bool {
        if !self.is_enabled() {
            if let Ok(mut c) = self.cache.lock() {
                *c = None;
            }
            return false;
        }
        let since = self.codex_since();
        let Ok(out) = collect() else {
            // A failed scan cannot repeat an earlier authoritative inventory.
            if let Ok(mut c) = self.cache.lock() {
                *c = None;
            }
            return false;
        };
        if let Ok(mut c) = self.cache.lock() {
            if self.is_enabled() {
                *c = Some((since, out));
                return true;
            }
            *c = None;
        }
        false
    }

    fn poll_grok(&self, collect: impl FnOnce() -> Result<QuotaPass, PassAborted>) {
        let pass = self.ensure_enabled().and_then(|_| collect()).ok();
        if let Ok(mut cache) = self.grok.lock() {
            *cache = pass.filter(|_| self.is_enabled());
        }
    }

    fn spawn_grok(&'static self, mut collect: impl FnMut() -> Result<QuotaPass, PassAborted> + Send + 'static) {
        let mut worker = self.grok_worker.lock().unwrap();
        match std::thread::Builder::new().name("grok-quota".into()).spawn(move || {
            while let Some(generation) = self.wait_until_enabled() {
                let start = Instant::now();
                self.poll_grok(&mut collect);
                self.wait_refresh(generation, REFRESH.saturating_sub(start.elapsed()));
            }
        }) {
            Ok(handle) => *worker = Some(handle),
            Err(err) => tracing::warn!(%err, "could not start Grok quota worker"),
        }
    }

    fn shutdown(&self) {
        let deadline = Instant::now() + Duration::from_secs(2);
        self.stop.store(true, Ordering::Release);
        loop {
            if let (Ok(_generation), Ok(mut slot)) = (self.wake.0.try_lock(), self.grok_worker.try_lock()) {
                self.wake.1.notify_all();
                if let Some(worker) = slot.take_if(|worker| worker.is_finished()) {
                    let _ = worker.join();
                }
                if slot.is_none() {
                    return;
                }
            }
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                tracing::warn!("timed out stopping Grok quota worker");
                return;
            };
            std::thread::sleep(left.min(Duration::from_millis(10)));
        }
    }

    fn wait_until_enabled(&self) -> Option<u64> {
        let (lock, cvar) = &self.wake;
        let mut guard = match lock.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        loop {
            if self.stop.load(Ordering::Acquire) {
                return None;
            }
            if self.is_enabled() {
                return Some(*guard);
            }
            drop(guard);
            self.clear_readings();
            guard = match lock.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            if self.stop.load(Ordering::Acquire) {
                return None;
            }
            if self.is_enabled() {
                return Some(*guard);
            }
            guard = match cvar.wait(guard) {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
        }
    }

    fn wait_refresh(&self, seen_gen: u64, interval: Duration) {
        let deadline = Instant::now() + interval;
        let (lock, cvar) = &self.wake;
        let mut guard = match lock.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        while *guard == seen_gen && !self.stop.load(Ordering::Acquire) {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            if remaining.is_zero() {
                break;
            }
            guard = match cvar.wait_timeout(guard, remaining) {
                Ok((g, result)) => {
                    if result.timed_out() {
                        break;
                    }
                    g
                }
                Err(p) => p.into_inner().0,
            };
        }
    }

    fn run_loop(
        &self,
        refresh: Duration,
        mut collect: impl FnMut() -> Result<Vec<QuotaReading>, PassAborted>,
    ) {
        while let Some(seen_gen) = self.wait_until_enabled() {
            self.poll_once(&mut collect);
            self.wait_refresh(seen_gen, refresh);
        }
    }
}

static GATE: QuotaGate = QuotaGate::new();

pub(super) fn shutdown() {
    GATE.shutdown();
}

/// Cached Claude account key paired with the `(size, mtime)` stamp of `~/.claude.json` and
/// `.credentials.json` at the time it was resolved. When `.credentials.json` changes while quota
/// collection is enabled, the accessor reports [`ClaudeAccountState::Unverified`] until the quota
/// module resolves the new credential generation (without the accessor ever reading the
/// credentials file or token). When quota collection is disabled, a verified cache entry matching
/// the current credentials file is still used, logins without `.credentials.json` read
/// `~/.claude.json`, and an unverified credentials file resolves to
/// [`ClaudeAccountState::Resolved(None)`] (unattributed) rather than guessing from
/// `~/.claude.json`.
static CLAUDE_ACCOUNT_CACHE: Mutex<Option<ClaudeAccountCacheEntry>> = Mutex::new(None);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ClaudeAccountState {
    /// Account identity is resolved (`None` when no Claude account is signed in).
    Resolved(Option<String>),
    /// `.credentials.json` changed and the quota module has not yet resolved the account for the
    /// new credential generation. The token scanner pauses Claude transcripts (without advancing
    /// cursors) until resolved.
    Unverified,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ClaudeAccountCacheEntry {
    stamp: ClaudeAuthStamp,
    account: Option<String>,
    /// The usage endpoint confirmed `account` for the credential generation in `stamp`. Only a
    /// verified entry is trusted while a credentials file exists; `~/.claude.json` may still name
    /// the previous account after a credentials-only switch.
    verified: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileStat {
    size: u64,
    mtime: Option<SystemTime>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ClaudeAuthStamp {
    config_path: PathBuf,
    config_stat: Option<FileStat>,
    creds_path: PathBuf,
    creds_stat: Option<FileStat>,
}

fn file_stat(path: &Path) -> Option<FileStat> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    Some(FileStat {
        size: meta.len(),
        mtime: meta.modified().ok(),
    })
}

fn claude_auth_stamp(config_path: &Path, creds_path: &Path) -> ClaudeAuthStamp {
    ClaudeAuthStamp {
        config_path: config_path.to_path_buf(),
        config_stat: file_stat(config_path),
        creds_path: creds_path.to_path_buf(),
        creds_stat: file_stat(creds_path),
    }
}

pub(super) fn claude_paths() -> Option<(PathBuf, PathBuf)> {
    let home = home()?;
    let config_dir = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let config_path = config_dir
        .as_ref()
        .map_or_else(|| home.join(".claude.json"), |d| d.join(".claude.json"));
    let creds_dir = config_dir.unwrap_or_else(|| home.join(".claude"));
    Some((config_path, creds_dir))
}

fn collect_providers(
    gate: &QuotaGate,
    claude: &mut ClaudeLive,
    agy: &mut AgyLive,
) -> Result<Vec<QuotaReading>, PassAborted> {
    let mut out = Vec::new();
    gate.ensure_enabled()?;
    if let Some(r) = claude.read(gate)? {
        out.push(r);
    }
    gate.ensure_enabled()?;
    if let Some(r) = codex(gate)? {
        out.push(r);
    }
    gate.ensure_enabled()?;
    out.extend(agy.read(gate)?);
    gate.ensure_enabled()?;
    Ok(out)
}

fn spawn_quota_thread() {
    if let Err(err) = std::thread::Builder::new()
        .name("quota".into())
        .spawn(|| {
            let mut claude = ClaudeLive::default();
            let mut agy = AgyLive;
            GATE.run_loop(REFRESH, || collect_providers(&GATE, &mut claude, &mut agy));
        })
    {
        tracing::warn!(%err, "could not start quota worker");
    }
    let mut grok = grok::Live::default();
    GATE.spawn_grok(move || Ok(QuotaPass {
        readings: grok.machine(&GATE)?.into_iter().collect(),
        complete: true,
    }));
}

/// Record the server's `quota_enabled` flag from a `SnapshotResponse`.
///
/// The background reader thread is never spawned and makes no provider calls until this is first
/// called with `true`. Calling with `false` immediately empties cached readings and pauses the
/// reader thread; calling with `true` again resumes it on the next wake without restarting.
pub fn set_enabled(data: &Path, enabled: bool) {
    GATE.logins.get_or_init(|| data.join("logins"));
    GATE.set_enabled(enabled, spawn_quota_thread);
}

/// Wake the existing machine reader without bypassing policy or provider backoff.
pub(super) fn request_refresh() {
    if GATE.is_enabled() {
        GATE.ask_now.store(true, Ordering::Relaxed);
        let (generation, wake) = &GATE.wake;
        if let Ok(mut g) = generation.lock() {
            *g = g.wrapping_add(1);
            wake.notify_all();
        }
    }
}

/// The latest readings. Empty until the server reports `quota_enabled: true`, and empty while
/// disabled.
pub fn readings() -> Vec<QuotaReading> {
    GATE.readings()
}

pub(crate) fn home_dir() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}

fn home() -> Option<PathBuf> {
    home_dir()
}

fn read_capped(path: &Path, max: u64) -> Option<Vec<u8>> {
    // Regular files only: opening a named pipe would block the quota thread.
    if !std::fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let f = std::fs::File::open(path).ok()?;
    if f.metadata().ok()?.len() > max {
        return None;
    }
    let mut buf = Vec::new();
    f.take(max).read_to_end(&mut buf).ok()?;
    Some(buf)
}

fn read_json(path: &Path, max: u64) -> Option<Value> {
    serde_json::from_slice(&read_capped(path, max)?).ok()
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn rfc3339_ms(ms: i64) -> String {
    crate::outbox::time::ms_to_rfc3339_utc(ms)
}

/// Opaque, stable key for an account: never the provider's id itself.
pub(crate) fn account_key(provider: &str, id: &str) -> String {
    let h = Sha256::digest(format!("aoc-quota:{provider}:{id}").as_bytes());
    h.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// Resolution state for the Claude Code account currently signed in on this machine.
///
/// Uses the cached identity while the `(size, mtime)` metadata of both `~/.claude.json` and
/// `.credentials.json` is unchanged. If `.credentials.json` changes (or appears), returns
/// [`ClaudeAccountState::Unverified`] until the quota module resolves the new credential
/// generation, so a stale `~/.claude.json` can never misattribute new transcripts. Never reads,
/// stores, sends, or logs the credentials file or token.
pub(crate) fn current_claude_account_state() -> ClaudeAccountState {
    let Some((config_path, creds_dir)) = claude_paths() else {
        return ClaudeAccountState::Resolved(None);
    };
    let creds_path = creds_dir.join(".credentials.json");
    resolve_claude_account_state(&CLAUDE_ACCOUNT_CACHE, &config_path, &creds_path, GATE.policy())
}

fn record_claude_account_resolution(
    cache: &Mutex<Option<ClaudeAccountCacheEntry>>,
    stamp: ClaudeAuthStamp,
    account: Option<String>,
    verified: bool,
) {
    if let Ok(mut guard) = cache.lock() {
        *guard = Some(ClaudeAccountCacheEntry { stamp, account, verified });
    }
}

fn resolve_claude_account_state(
    cache: &Mutex<Option<ClaudeAccountCacheEntry>>,
    config_path: &Path,
    creds_path: &Path,
    policy: QuotaPolicy,
) -> ClaudeAccountState {
    let current_stamp = claude_auth_stamp(config_path, creds_path);
    // With a credentials file, only the endpoint's verified answer for this exact credential
    // generation counts: an unrelated `~/.claude.json` write or a refused token must not bring
    // back the account the config file still names. While disabled, reuse a matching verified
    // entry if one is cached (without discarding it), and otherwise resolve to unattributed
    // (`Resolved(None)`) rather than risking attribution to a stale `~/.claude.json` account.
    if current_stamp.creds_stat.is_some() {
        let verified = cache.lock().ok().and_then(|guard| {
            guard
                .as_ref()
                .filter(|c| {
                    c.verified
                        && c.stamp.creds_path == current_stamp.creds_path
                        && c.stamp.creds_stat == current_stamp.creds_stat
                })
                .map(|c| c.account.clone())
        });
        return match (verified, policy) {
            (Some(account), _) => ClaudeAccountState::Resolved(account),
            (None, QuotaPolicy::Disabled) => ClaudeAccountState::Resolved(None),
            (None, QuotaPolicy::Unknown | QuotaPolicy::Enabled) => ClaudeAccountState::Unverified,
        };
    }

    // No credentials file (a macOS Keychain login, or signed out):
    // Claude Code's own local record in `~/.claude.json` is the only source.
    if let Ok(guard) = cache.lock() {
        if let Some(cached) = guard.as_ref().filter(|c| {
            !c.verified
                && c.stamp.config_path == current_stamp.config_path
                && c.stamp.config_stat == current_stamp.config_stat
        }) {
            return ClaudeAccountState::Resolved(cached.account.clone());
        }
    }
    let account = read_json(config_path, MAX_CONFIG)
        .and_then(|config| str_at(&config, "/oauthAccount/accountUuid").map(str::to_string))
        .map(|id| account_key(QuotaProvider::ClaudeCode.as_str(), &id));
    record_claude_account_resolution(cache, current_stamp, account.clone(), false);
    ClaudeAccountState::Resolved(account)
}

/// Hashed account key for the Codex account currently signed in (`CODEX_HOME/auth.json` or
/// `~/.codex/auth.json`). Used as a fallback for older rollouts without `creator_account_id`.
pub(crate) fn current_codex_account_key() -> Option<String> {
    let dir = codex_home_dir()?;
    let who = codex_identity_from_auth(&dir.join("auth.json"))?;
    Some(account_key(QuotaProvider::Codex.as_str(), &who.id))
}

pub(crate) fn codex_home_dir() -> Option<PathBuf> {
    std::env::var_os("CODEX_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home().map(|h| h.join(".codex")))
}

fn str_at<'a>(v: &'a Value, path: &str) -> Option<&'a str> {
    v.pointer(path).and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// A plan name from Claude's rate-limit tier, for profiles without a display name.
fn tier_plan(tier: &str) -> String {
    match tier {
        "default_claude_ai" => "Pro".into(),
        "default_claude_max_5x" => "Max 5x".into(),
        "default_claude_max_20x" => "Max 20x".into(),
        other => other.into(),
    }
}

/// Whose account: the provider's id (hashed before it leaves this module), email and plan.
#[derive(Clone, Debug, PartialEq)]
struct Identity {
    id: String,
    email: Option<String>,
    plan: Option<String>,
    /// When the provider named the plan. None for one read from a saved login.
    plan_at: Option<i64>,
}

/// Keep the windows of one reply together, including when cached.
#[derive(Clone, Debug)]
struct Figure {
    limits: Vec<QuotaLimit>,
    extra_usage: Option<ExtraUsage>,
    at_ms: i64,
    source: &'static str,
}

impl Figure {
    fn new(at_ms: i64, source: &'static str) -> Self {
        Self { limits: Vec::new(), extra_usage: None, at_ms, source }
    }

    fn week(&self) -> Option<&QuotaLimit> {
        self.limits.iter().find(|l| l.kind == "week")
    }

    fn add(&mut self, kind: &str, label: Option<&str>, used: f64, resets_at: Option<String>) {
        if self.limits.len() >= 32 || kind.is_empty() || kind.len() > 64
            || !kind.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
        {
            return;
        }
        let kind = kind.to_ascii_lowercase();
        let resets_at = resets_at.filter(|s| !s.is_empty() && s.len() <= 64);
        if let Some(existing) = self.limits.iter_mut().find(|l| l.kind == kind) {
            if existing.resets_at.is_none() {
                existing.resets_at = resets_at;
            }
            return;
        }
        self.limits.push(QuotaLimit {
            kind,
            label: label.filter(|s| s.len() <= 100 && !s.chars().any(char::is_control)).map(str::to_owned),
            used_pct: used.clamp(0.0, 100.0) as f32,
            resets_at,
        });
    }
}

/// `pool`: which of the account's weekly quotas, for an account with several (Antigravity).
fn reading(provider: QuotaProvider, who: &Identity, pool: Option<&str>, fig: Option<&Figure>) -> QuotaReading {
    let week = fig.and_then(Figure::week);
    QuotaReading {
        account: account_key(provider.as_str(), &who.id),
        login_expires_at: None,
        signed_out: false,
        provider,
        pool: pool.map(str::to_string),
        label: who.email.clone(),
        plan: who.plan.clone(),
        plan_at: who.plan.as_ref().and(who.plan_at).map(rfc3339_ms),
        used_pct: week.map(|w| w.used_pct),
        resets_at: week.and_then(|w| w.resets_at.clone()),
        limits: fig.map(|f| f.limits.clone()),
        extra_usage: fig.and_then(|f| f.extra_usage.clone()),
        observed_at: fig.map(|f| rfc3339_ms(f.at_ms)),
        source: fig.map_or("none", |f| f.source).to_string(),
    }
}

// ---------------------------------------------------------------------------
// Claude Code
// ---------------------------------------------------------------------------

fn claude_usage(body: &Value, at_ms: i64, source: &'static str) -> Option<Figure> {
    let mut fig = Figure::new(at_ms, source);
    for (field, kind) in [("seven_day", "week"), ("five_hour", "5h")] {
        let window = &body[field];
        if let Some(used) = window["utilization"].as_f64() {
            fig.add(kind, None, used, str_at(window, "/resets_at").map(str::to_owned));
        }
    }
    // `is_active` only marks the limit that binds right now; the others count too.
    for w in body["limits"].as_array().into_iter().flatten() {
        let (Some(kind), Some(used)) = (str_at(w, "/kind"), w["percent"].as_f64()) else { continue };
        let scope = &w["scope"];
        let key = str_at(scope, "/scope_key").or_else(|| str_at(w, "/scope_key"))
            .or_else(|| str_at(scope, "/model/scope_key"));
        let label = str_at(scope, "/model/display_name").or_else(|| str_at(scope, "/display_name"));
        let kind = match (kind, key) {
            ("weekly_all", _) => "week".into(),
            ("weekly_scoped", Some(key)) => format!("week:{key}"),
            ("five_hour" | "five_hour_all", _) => "5h".into(),
            _ => kind.to_owned(),
        };
        fig.add(&kind, label, used, str_at(w, "/resets_at").map(str::to_owned));
    }
    let extra = &body["extra_usage"];
    let cents = |v: &Value| v.as_f64().filter(|n| *n >= 0.0);
    fig.extra_usage = extra["is_enabled"].as_bool().map(|enabled| ExtraUsage {
        enabled,
        used_cents: cents(&extra["used_credits"]),
        limit_cents: cents(&extra["monthly_limit"]),
    });
    (!fig.limits.is_empty() || fig.extra_usage.is_some()).then_some(fig)
}

#[derive(Default)]
struct ClaudeLive {
    /// Whose login the current token is (asked for each token, and again for its plan).
    profile: Option<([u8; 32], Identity)>,
    /// The last figure the endpoint gave, and whose it was.
    last: Option<(String, Figure)>,
    /// No asking before this (rate limited).
    quiet_until: Option<Instant>,
    /// When the last figure was read, to space out requests.
    asked: Option<Instant>,
    /// A token the endpoint refused: not tried again until Claude Code writes a new one.
    refused: Option<[u8; 32]>,
}

/// What an endpoint answered, when it is worth reading.
enum Answer {
    Body(Value),
    /// Refused this token (401/403).
    Refused,
    /// Rate limited, failed or unreachable.
    Nothing,
}

/// Result of querying Anthropic's OAuth endpoints for the current credentials file.
enum AskOutcome {
    /// Live profile endpoint resolved the token's account (with optional usage figure).
    Resolved(Identity, Option<Figure>),
    /// No usable token (no credentials file, expired, or refused): `~/.claude.json` is authoritative.
    NoUsableToken,
    /// Unexpired, unrefused token exists, but profile resolution could not complete (429 / network).
    TemporarilyUnresolved,
}

/// Whose account a profile answer describes, and its plan as of now.
fn claude_identity(body: &Value) -> Option<Identity> {
    Some(Identity {
        id: str_at(body, "/account/uuid")?.to_string(),
        email: str_at(body, "/account/email").map(str::to_string),
        plan: str_at(body, "/organization/plan_display_name")
            .map(str::to_string)
            .or_else(|| str_at(body, "/organization/rate_limit_tier").map(tier_plan)),
        plan_at: Some(now_ms()),
    })
}

impl ClaudeLive {
    fn read(&mut self, gate: &QuotaGate) -> Result<Option<QuotaReading>, PassAborted> {
        gate.ensure_enabled()?;
        let Some((config_path, creds_dir)) = claude_paths() else {
            return Ok(None);
        };
        self.read_paths(&config_path, &creds_dir, &CLAUDE_ACCOUNT_CACHE, gate)
    }

    fn read_paths(
        &mut self,
        config_path: &Path,
        creds_dir: &Path,
        account_cache: &Mutex<Option<ClaudeAccountCacheEntry>>,
        gate: &QuotaGate,
    ) -> Result<Option<QuotaReading>, PassAborted> {
        let mut client: Option<reqwest::blocking::Client> = None;
        self.read_with(config_path, creds_dir, account_cache, gate, |live, url, token, fp| {
            let client = match client.as_ref() {
                Some(c) => c,
                None => {
                    let Ok(c) = reqwest::blocking::Client::builder()
                        .timeout(Duration::from_secs(10))
                        .redirect(reqwest::redirect::Policy::none())
                        .build()
                    else {
                        return Ok(Answer::Nothing);
                    };
                    client.insert(c)
                }
            };
            live.get(client, url, token, fp, gate)
        })
    }

    fn read_with(
        &mut self,
        config_path: &Path,
        creds_dir: &Path,
        account_cache: &Mutex<Option<ClaudeAccountCacheEntry>>,
        gate: &QuotaGate,
        fetch: impl FnMut(&mut Self, &str, &str, [u8; 32]) -> Result<Answer, PassAborted>,
    ) -> Result<Option<QuotaReading>, PassAborted> {
        gate.ensure_enabled()?;
        let creds_path = creds_dir.join(".credentials.json");
        // Capture file metadata before reading so any login switch during or after this poll
        // produces a different stamp and leaves the accessor unverified until resolved.
        let stamp = claude_auth_stamp(config_path, &creds_path);
        gate.ensure_enabled()?;
        let config = read_json(config_path, MAX_CONFIG);
        gate.ensure_enabled()?;

        let configured = config.as_ref().and_then(|c| {
            Some(Identity {
                id: str_at(c, "/oauthAccount/accountUuid")?.to_string(),
                email: str_at(c, "/oauthAccount/emailAddress").map(str::to_string),
                plan: str_at(c, "/oauthAccount/planDisplayName")
                    .or_else(|| str_at(c, "/oauthAccount/organizationRateLimitTier"))
                    .map(str::to_string),
                plan_at: None,
            })
        });

        // The token's own account, and its figure this round when the endpoint answered.
        // Only the endpoint's own answer verifies the account for this credential generation; a
        // refused or unanswered token leaves it unverified (see `resolve_claude_account_state`).
        let who = match self.ask_with(creds_dir, gate, fetch)? {
            AskOutcome::Resolved(who, fig) => {
                gate.ensure_enabled()?;
                if let Some(fig) = fig {
                    self.last = Some((who.id.clone(), fig));
                }
                let key = account_key(QuotaProvider::ClaudeCode.as_str(), &who.id);
                record_claude_account_resolution(account_cache, stamp, Some(key), true);
                Some(who)
            }
            AskOutcome::NoUsableToken | AskOutcome::TemporarilyUnresolved => {
                gate.ensure_enabled()?;
                configured
            }
        };
        let Some(who) = who else {
            return Ok(None);
        };

        let live = self.last.as_ref().filter(|(id, _)| *id == who.id).map(|(_, f)| f.clone());
        // Claude Code's cached figure, when it is for this account.
        let cached = config.as_ref().and_then(|c| c.get("cachedUsageUtilization")).and_then(|c| {
            if str_at(c, "/accountUuid") != Some(who.id.as_str()) {
                return None;
            }
            claude_usage(&c["utilization"], c["fetchedAtMs"].as_i64()?, "cache")
        });
        let fig = match (live, cached) {
            (Some(l), Some(c)) => Some(if c.at_ms > l.at_ms { c } else { l }),
            (l, c) => l.or(c),
        };
        gate.ensure_enabled()?;
        Ok(Some(reading(QuotaProvider::ClaudeCode, &who, None, fig.as_ref())))
    }

    /// The account of the login in `creds_dir`, with its weekly figure when the usage endpoint
    /// answered. Returns `NoUsableToken` when there is no usable login here (none, expired or
    /// refused: Claude Code's own record says who is signed in), or `TemporarilyUnresolved` when
    /// an unexpired token exists but Anthropic's profile endpoint could not be reached.
    fn ask_with(
        &mut self,
        creds_dir: &Path,
        gate: &QuotaGate,
        mut fetch: impl FnMut(&mut Self, &str, &str, [u8; 32]) -> Result<Answer, PassAborted>,
    ) -> Result<AskOutcome, PassAborted> {
        gate.ensure_enabled()?;
        let Some(creds) = read_json(&creds_dir.join(".credentials.json"), MAX_SMALL) else {
            gate.ensure_enabled()?;
            return Ok(AskOutcome::NoUsableToken);
        };
        let Some(token) = str_at(&creds, "/claudeAiOauth/accessToken") else {
            return Ok(AskOutcome::NoUsableToken);
        };
        let Some(expires) = creds.pointer("/claudeAiOauth/expiresAt").and_then(Value::as_i64) else {
            return Ok(AskOutcome::NoUsableToken);
        };
        let fingerprint: [u8; 32] = Sha256::digest(token.as_bytes()).into();
        if expires <= now_ms() + 60_000 || self.refused == Some(fingerprint) {
            return Ok(AskOutcome::NoUsableToken);
        }
        // A replacement credential must not inherit a previous login's refusal.
        self.refused = None;
        let known = self.profile.as_ref().filter(|(fp, _)| *fp == fingerprint).map(|(_, who)| who.clone());
        if self.quiet_until.is_some_and(|t| Instant::now() < t) {
            gate.ensure_enabled()?;
            return Ok(match known {
                Some(who) => AskOutcome::Resolved(who, None),
                None => AskOutcome::TemporarilyUnresolved,
            });
        }

        // The last figure still stands. A new token or account is always asked about.
        let ask_now = gate.ask_now.swap(false, Ordering::Relaxed);
        if !ask_now && self.asked.is_some_and(|t| t.elapsed() < CLAUDE_REFRESH) {
            if let Some(who) = known.clone().filter(|w| self.last.as_ref().is_some_and(|(id, _)| *id == w.id)) {
                gate.ensure_enabled()?;
                return Ok(AskOutcome::Resolved(who, None));
            }
        }

        let mut new_profile = None;
        let plan_stands = |who: &Identity| who.plan_at.is_some_and(|at| now_ms() - at < PLAN_REFRESH_MS);
        let who = match known {
            Some(who) if plan_stands(&who) => who,
            known => {
                gate.ensure_enabled()?;
                let answer = fetch(self, PROFILE_URL, token, fingerprint)?;
                gate.ensure_enabled()?;
                let asked = match answer {
                    Answer::Body(body) => claude_identity(&body),
                    Answer::Refused => return Ok(AskOutcome::NoUsableToken),
                    Answer::Nothing => None,
                };
                match (asked, known) {
                    (Some(who), _) => {
                        new_profile = Some((fingerprint, who.clone()));
                        who
                    }
                    // Still the same sign-in, so only its plan name may be old.
                    (None, Some(who)) if self.quiet_until.is_some_and(|t| Instant::now() < t) => {
                        return Ok(AskOutcome::Resolved(who, None));
                    }
                    (None, Some(who)) => who,
                    (None, None) => return Ok(AskOutcome::TemporarilyUnresolved),
                }
            }
        };

        gate.ensure_enabled()?;
        let fig = match fetch(self, USAGE_URL, token, fingerprint)? {
            Answer::Body(body) => {
                gate.ensure_enabled()?;
                claude_usage(&body, now_ms(), "live")
            }
            // Refused: Claude Code is signing in again, so its own record says who is signed in.
            Answer::Refused => {
                gate.ensure_enabled()?;
                return Ok(AskOutcome::NoUsableToken);
            }
            Answer::Nothing => {
                gate.ensure_enabled()?;
                None
            }
        };
        gate.ensure_enabled()?;
        if let Some(profile) = new_profile {
            self.profile = Some(profile);
        }
        self.asked = fig.is_some().then(Instant::now);
        Ok(AskOutcome::Resolved(who, fig))
    }

    fn get(
        &mut self,
        client: &reqwest::blocking::Client,
        url: &str,
        token: &str,
        fingerprint: [u8; 32],
        gate: &QuotaGate,
    ) -> Result<Answer, PassAborted> {
        gate.ensure_enabled()?;
        let resp = match client
            .get(url)
            .bearer_auth(token)
            .header("anthropic-beta", "oauth-2025-04-20")
            .header("User-Agent", concat!("aoc-observer/", env!("CARGO_PKG_VERSION")))
            .send()
        {
            Ok(r) => r,
            Err(_) => {
                gate.ensure_enabled()?;
                return Ok(Answer::Nothing);
            }
        };
        gate.ensure_enabled()?;
        let status = resp.status();
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            self.quiet_until = Some(Instant::now() + BACKOFF);
            return Ok(Answer::Nothing);
        }
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            self.refused = Some(fingerprint);
            return Ok(Answer::Refused);
        }
        if !status.is_success() {
            return Ok(Answer::Nothing);
        }
        let mut buf = Vec::new();
        if resp.take(MAX_SMALL).read_to_end(&mut buf).is_err() {
            gate.ensure_enabled()?;
            return Ok(Answer::Nothing);
        }
        gate.ensure_enabled()?;
        Ok(serde_json::from_slice(&buf).map_or(Answer::Nothing, Answer::Body))
    }
}

// ---------------------------------------------------------------------------
// Codex
// ---------------------------------------------------------------------------

fn codex_identity_from_auth(auth_path: &Path) -> Option<Identity> {
    let auth = read_json(auth_path, MAX_SMALL)?;
    let claims = str_at(&auth, "/tokens/id_token").and_then(jwt_claims);
    let claim = |k: &str| claims.as_ref().and_then(|c| str_at(c, k)).map(str::to_string);
    Some(Identity {
        id: str_at(&auth, "/tokens/account_id")
            .map(str::to_string)
            .or_else(|| claim("/https:~1~1api.openai.com~1auth/chatgpt_account_id"))?,
        email: claim("/email"),
        plan: claim("/https:~1~1api.openai.com~1auth/chatgpt_plan_type"),
        plan_at: None,
    })
}

fn codex(gate: &QuotaGate) -> Result<Option<QuotaReading>, PassAborted> {
    gate.ensure_enabled()?;
    let Some(dir) = codex_home_dir() else {
        return Ok(None);
    };
    codex_with(&dir, gate, session_meta, last_weekly)
}

fn codex_with(
    dir: &Path,
    gate: &QuotaGate,
    mut read_meta: impl FnMut(&Path) -> Option<Session>,
    mut read_weekly: impl FnMut(&Path) -> Option<(Figure, Option<String>)>,
) -> Result<Option<QuotaReading>, PassAborted> {
    gate.ensure_enabled()?;
    let auth_path = dir.join("auth.json");
    let Some(who) = codex_identity_from_auth(&auth_path) else {
        gate.ensure_enabled()?;
        return Ok(None);
    };
    gate.ensure_enabled()?;
    // For transcripts that do not say which account created them: only sessions started after
    // this sign-in.
    let signed_in_ms = std::fs::metadata(&auth_path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64);

    // The new login can be visible before its switch time is committed.
    if gate.logins.get().is_some_and(|root| root.join(super::accounts::CODEX_JOURNAL).exists()) {
        return Ok(None);
    }
    let switched = gate.codex_since();
    let rollouts = recent_rollouts(&dir.join("sessions"), gate)?;
    let mut fig: Option<(Figure, Option<String>)> = None;
    for p in &rollouts {
        gate.ensure_enabled()?;
        // A resumed transcript keeps its creator ID even when another login supplied the figure.
        let matches = match read_meta(p) {
            Some(Session { started_ms, .. })
                if switched.is_some_and(|t| started_ms.is_none_or(|at| at <= t)) => false,
            Some(Session { creator: Some(c), .. }) => c == who.id,
            Some(Session { creator: None, started_ms: Some(at) }) => {
                signed_in_ms.is_some_and(|s| at >= s)
            }
            // Unreadable, or no way to tell when it started: whose it is is unknown.
            _ => false,
        };
        gate.ensure_enabled()?;
        if !matches {
            continue;
        }
        if let Some(candidate) = read_weekly(p) {
            gate.ensure_enabled()?;
            if fig.as_ref().is_none_or(|(best, _)| {
                (candidate.0.week().is_some(), candidate.0.at_ms) >= (best.week().is_some(), best.at_ms)
            }) {
                fig = Some(candidate);
            }
        }
    }
    gate.ensure_enabled()?;
    let mut who = who;
    if let Some((fig, Some(plan))) = &fig {
        who.plan = Some(plan.clone());
        who.plan_at = Some(fig.at_ms);
    }
    Ok(Some(reading(QuotaProvider::Codex, &who, None, fig.as_ref().map(|(f, _)| f))))
}

/// The most recently written transcripts (`sessions/YYYY/MM/DD/*.jsonl`) from the newest day
/// folders, newest first. A long session keeps writing into the folder of the day it started.
fn recent_rollouts(sessions: &Path, gate: &QuotaGate) -> Result<Vec<PathBuf>, PassAborted> {
    fn sorted_dirs(p: &Path, gate: &QuotaGate) -> Result<Vec<PathBuf>, PassAborted> {
        gate.ensure_enabled()?;
        let mut v: Vec<PathBuf> = std::fs::read_dir(p)
            .map(|r| r.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect())
            .unwrap_or_default();
        v.sort();
        v.reverse();
        Ok(v)
    }
    gate.ensure_enabled()?;
    let week_ago = SystemTime::now() - Duration::from_secs(WEEK_MINS * 60);
    let mut files: Vec<(SystemTime, PathBuf)> = Vec::new();
    let mut days = Vec::new();
    'outer: for y in sorted_dirs(sessions, gate)? {
        for m in sorted_dirs(&y, gate)? {
            for d in sorted_dirs(&m, gate)? {
                days.push(d);
                if days.len() >= CODEX_DAY_DIRS {
                    break 'outer;
                }
            }
        }
    }
    for day in days {
        gate.ensure_enabled()?;
        let entries = match std::fs::read_dir(&day) {
            Ok(r) => r,
            Err(_) => continue,
        };
        for f in entries.flatten() {
            gate.ensure_enabled()?;
            let p = f.path();
            if p.extension().is_some_and(|e| e == "jsonl") {
                if let Ok(t) = f.metadata().and_then(|m| m.modified()) {
                    if t >= week_ago {
                        files.push((t, p));
                    }
                }
            }
        }
    }
    gate.ensure_enabled()?;
    files.sort_by_key(|f| std::cmp::Reverse(f.0));
    Ok(files.into_iter().take(CODEX_FILES).map(|(_, p)| p).collect())
}

/// A Codex session's first line (`session_meta`): the account that created it, when it says
/// (older Codex versions do not), and when it started.
struct Session {
    creator: Option<String>,
    started_ms: Option<i64>,
}

/// `None` when the first line is unreadable, is not the session's metadata, or names its
/// creator in a form that cannot be read (that is not the same as not naming one).
fn session_meta(path: &Path) -> Option<Session> {
    let f = std::fs::File::open(path).ok()?;
    let mut line = Vec::new();
    BufReader::new(f).take(MAX_SMALL).read_until(b'\n', &mut line).ok()?;
    let v: Value = serde_json::from_slice(&line).ok()?;
    if v.get("type")?.as_str()? != "session_meta" {
        return None;
    }
    let payload = v.get("payload")?.as_object()?;
    let creator = match payload.get("creator_account_id") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        Some(_) => return None,
    };
    Some(Session {
        creator,
        started_ms: payload
            .get("timestamp")
            .and_then(Value::as_str)
            .or_else(|| str_at(&v, "/timestamp"))
            .and_then(crate::outbox::time::rfc3339_to_ms),
    })
}

/// The app server and transcripts spell the same windows differently.
fn codex_windows(fig: &mut Figure, limits: &Value, scope: Option<&str>) {
    for name in ["primary", "secondary"] {
        let w = &limits[name];
        let mins = w["window_minutes"].as_u64().or_else(|| w["windowDurationMins"].as_u64());
        let used = w["used_percent"].as_f64().or_else(|| w["usedPercent"].as_f64());
        let (Some(mins), Some(used)) = (mins, used) else { continue };
        let mut kind = match mins {
            0 => continue,
            WEEK_MINS => "week".into(),
            300 => "5h".into(),
            n => format!("{n}m"),
        };
        if let Some(key) = scope {
            kind.push(':');
            kind.push_str(key);
        }
        let reset = w["resets_at"].as_i64().or_else(|| w["resetsAt"].as_i64())
            .and_then(|s| s.checked_mul(1000)).map(rfc3339_ms);
        fig.add(&kind, str_at(limits, "/limitName"), used, reset);
    }
}

/// Prefer the newest record with a week. Keep a partial reply only if there is no week.
fn last_weekly(path: &Path) -> Option<(Figure, Option<String>)> {
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let start = len.saturating_sub(CODEX_TAIL);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    f.take(CODEX_TAIL).read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    let mut records = text.lines().rev().filter(|l| l.contains("\"rate_limits\"")).filter_map(|l| {
        let v: Value = serde_json::from_str(l).ok()?;
        let limits = v.pointer("/payload/rate_limits").filter(|r| r.is_object())?;
        let at = crate::outbox::time::rfc3339_to_ms(str_at(&v, "/timestamp")?)?;
        let mut fig = Figure::new(at, "transcript");
        codex_windows(&mut fig, limits, None);
        (!fig.limits.is_empty()).then(|| (fig, str_at(limits, "/plan_type").map(str::to_string)))
    });
    let newest = records.next()?;
    if newest.0.week().is_some() {
        return Some(newest);
    }
    records.find(|(f, _)| f.week().is_some()).or(Some(newest))
}

/// Unverified JWT claims for local account metadata and expiry checks.
pub(super) fn jwt_claims(jwt: &str) -> Option<Value> {
    let payload = jwt.split('.').nth(1)?;
    serde_json::from_slice(&base64url(payload)?).ok()
}

fn base64url(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes().filter(|c| *c != b'=') {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => return None,
        } as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

// ---------------------------------------------------------------------------
// Antigravity
// ---------------------------------------------------------------------------

/// The hub's API (Connect protocol over JSON), and the caller it expects.
const AGY_SERVICE: &str = "exa.language_server_pb.LanguageServerService";
const AGY_BODY: &str = r#"{"metadata":{"ideName":"antigravity","extensionName":"antigravity","locale":"en"}}"#;
const AGY_TIMEOUT: Duration = Duration::from_secs(5);
/// A hub answers from its own cache and refreshes it in the background, so the first answer from
/// a hub that has sat idle can be days old: it is asked again after this, and only the second
/// answer is used.
const AGY_SETTLE: Duration = Duration::from_secs(3);
/// Longest token, and longest pool key, taken from what a hub says.
const AGY_MAX_TOKEN: usize = 256;
const AGY_MAX_POOL: usize = 32;

#[derive(Default)]
struct AgyLive;

/// A running `agy`'s hub, as its `hub_<port>.json` announces it.
#[derive(PartialEq)]
struct Hub {
    pid: u32,
    port: u16,
    /// Sent back to the hub with every call; never shown.
    csrf: String,
}

impl std::fmt::Debug for Hub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hub").field("pid", &self.pid).field("port", &self.port).finish_non_exhaustive()
    }
}

impl AgyLive {
    /// The signed-in account's weekly quotas, one reading per pool, from the newest hub that
    /// answers. Nothing while no `agy` is running.
    fn read(&mut self, gate: &QuotaGate) -> Result<Vec<QuotaReading>, PassAborted> {
        gate.ensure_enabled()?;
        let Some(home) = home() else { return Ok(Vec::new()) };
        let mut sys = sysinfo::System::new();
        let hubs = agy_hubs(&agy_dir(&home), gate, |pid| pid_alive(&mut sys, pid))?;
        gate.ensure_enabled()?;
        let Some(client) = agy_client() else { return Ok(Vec::new()) };
        self.read_hubs_with(
            &hubs,
            gate,
            |hub, method| agy_call(&client, hub, method, gate),
            |d| gate.sleep_while_enabled(d),
        )
    }

    fn read_hubs_with(
        &mut self,
        hubs: &[Hub],
        gate: &QuotaGate,
        mut call: impl FnMut(&Hub, &str) -> Result<Option<Value>, PassAborted>,
        mut sleep: impl FnMut(Duration) -> Result<(), PassAborted>,
    ) -> Result<Vec<QuotaReading>, PassAborted> {
        gate.ensure_enabled()?;
        for hub in hubs {
            gate.ensure_enabled()?;
            if let Some(readings) = self.ask_with(hub, gate, &mut call, &mut sleep)? {
                gate.ensure_enabled()?;
                return Ok(readings);
            }
        }
        gate.ensure_enabled()?;
        Ok(Vec::new())
    }

    /// `Ok(None)` when this hub did not answer (the next one is tried), `Err(PassAborted)` when
    /// quota collection was disabled mid-pass.
    ///
    /// Whose account it is is asked on every pass, before and after the figures, and the figures
    /// are used only if both answers name the same account: a hub that changed account (or a
    /// new hub on a reused pid or port) mid-pass is skipped rather than credited to the wrong one.
    fn ask_with(
        &mut self,
        hub: &Hub,
        gate: &QuotaGate,
        call: &mut impl FnMut(&Hub, &str) -> Result<Option<Value>, PassAborted>,
        sleep: &mut impl FnMut(Duration) -> Result<(), PassAborted>,
    ) -> Result<Option<Vec<QuotaReading>>, PassAborted> {
        gate.ensure_enabled()?;
        let Some(status_before) = call(hub, "GetUserStatus")? else {
            gate.ensure_enabled()?;
            return Ok(None);
        };
        gate.ensure_enabled()?;
        let Some(who) = agy_identity(&status_before) else {
            return Ok(None);
        };
        // The first answer may be the hub's stale cache; asking starts its refresh.
        gate.ensure_enabled()?;
        if call(hub, "RetrieveUserQuotaSummary")?.is_none() {
            gate.ensure_enabled()?;
            return Ok(None);
        }
        gate.ensure_enabled()?;
        sleep(AGY_SETTLE)?;
        gate.ensure_enabled()?;
        let Some(summary) = call(hub, "RetrieveUserQuotaSummary")? else {
            gate.ensure_enabled()?;
            return Ok(None);
        };
        gate.ensure_enabled()?;
        let Some(status_after) = call(hub, "GetUserStatus")? else {
            gate.ensure_enabled()?;
            return Ok(None);
        };
        gate.ensure_enabled()?;
        let Some(after) = agy_identity(&status_after) else {
            return Ok(None);
        };
        if after.id != who.id {
            return Ok(None);
        }
        let Some(pools) = agy_pools(&summary, now_ms()) else {
            return Ok(None);
        };
        gate.ensure_enabled()?;
        Ok(Some(
            pools
                .iter()
                .map(|(pool, fig)| reading(QuotaProvider::Antigravity, &who, Some(pool), fig.as_ref()))
                .collect(),
        ))
    }
}

/// Where each running `agy` announces its hub (`%USERPROFILE%\.gemini\...` on Windows).
fn agy_dir(home: &Path) -> PathBuf {
    home.join(".gemini").join("antigravity").join("daemon")
}

fn pid_alive(sys: &mut sysinfo::System, pid: u32) -> bool {
    let pid = sysinfo::Pid::from_u32(pid);
    sys.refresh_processes_specifics(
        sysinfo::ProcessesToUpdate::Some(&[pid]),
        true,
        sysinfo::ProcessRefreshKind::nothing(),
    );
    sys.process(pid).is_some()
}

/// Loopback only: no proxy (one would otherwise be taken from the system settings), no redirects.
fn agy_client() -> Option<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(AGY_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .ok()
}

/// The live hubs announced in `dir`, newest first. A file stays behind after its `agy` exits, so
/// one whose process is gone is skipped, as is one that does not read as a hub.
fn agy_hubs(
    dir: &Path,
    gate: &QuotaGate,
    mut alive: impl FnMut(u32) -> bool,
) -> Result<Vec<Hub>, PassAborted> {
    gate.ensure_enabled()?;
    let mut found: Vec<(SystemTime, Hub)> = Vec::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        gate.ensure_enabled()?;
        let name = e.file_name();
        if !name.to_str().is_some_and(|n| n.starts_with("hub_") && n.ends_with(".json")) {
            continue;
        }
        let Some(hub) = read_json(&e.path(), MAX_SMALL).as_ref().and_then(agy_hub) else {
            continue;
        };
        gate.ensure_enabled()?;
        if alive(hub.pid) {
            found.push((e.metadata().and_then(|m| m.modified()).unwrap_or(UNIX_EPOCH), hub));
        }
    }
    gate.ensure_enabled()?;
    found.sort_by_key(|(t, _)| std::cmp::Reverse(*t));
    Ok(found.into_iter().map(|(_, h)| h).collect())
}

/// A hub file's process, port and token; `None` unless all three are of the expected form (the
/// token goes into a header, so nothing but letters, digits and dashes).
fn agy_hub(v: &Value) -> Option<Hub> {
    let csrf = v.get("csrfToken")?.as_str()?;
    if csrf.is_empty() || csrf.len() > AGY_MAX_TOKEN || !csrf.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return None;
    }
    Some(Hub {
        pid: u32::try_from(v.get("pid")?.as_u64()?).ok().filter(|p| *p != 0)?,
        port: u16::try_from(v.get("httpPort")?.as_u64()?).ok().filter(|p| *p != 0)?,
        csrf: csrf.to_string(),
    })
}

/// One call to a hub; `Ok(None)` when it fails, is refused, or the answer is too large or not JSON.
fn agy_call(
    client: &reqwest::blocking::Client,
    hub: &Hub,
    method: &str,
    gate: &QuotaGate,
) -> Result<Option<Value>, PassAborted> {
    gate.ensure_enabled()?;
    let resp = match client
        .post(format!("http://127.0.0.1:{}/{AGY_SERVICE}/{method}", hub.port))
        .header("Content-Type", "application/json")
        .header("X-Codeium-Csrf-Token", &hub.csrf)
        .header("Connect-Protocol-Version", "1")
        .body(AGY_BODY)
        .send()
    {
        Ok(r) => r,
        Err(_) => {
            gate.ensure_enabled()?;
            return Ok(None);
        }
    };
    gate.ensure_enabled()?;
    if !resp.status().is_success() {
        return Ok(None);
    }
    let mut buf = Vec::new();
    if resp.take(MAX_SMALL + 1).read_to_end(&mut buf).is_err() {
        gate.ensure_enabled()?;
        return Ok(None);
    }
    gate.ensure_enabled()?;
    if buf.len() as u64 > MAX_SMALL {
        return Ok(None);
    }
    Ok(serde_json::from_slice(&buf).ok())
}

/// Whose account a hub is signed in to. The email is the only id it gives, so it is the key
/// (lowercased).
fn agy_identity(status: &Value) -> Option<Identity> {
    let email = str_at(status, "/userStatus/email")?;
    Some(Identity {
        id: email.to_lowercase(),
        email: Some(email.to_string()),
        plan: str_at(status, "/userStatus/planStatus/planInfo/planName").map(str::to_string),
        plan_at: None,
    })
}

/// The weekly quotas in a quota summary, by pool (the bucket id without its `-weekly`), each with
/// its figure when there is one. The 5-hour buckets are left out. `None` when the answer is not a
/// summary.
fn agy_pools(summary: &Value, now: i64) -> Option<Vec<(String, Option<Figure>)>> {
    let resp = summary.get("response")?.as_object()?;
    let mut out: Vec<(String, Option<Figure>)> = Vec::new();
    let groups = resp.get("groups").and_then(Value::as_array).into_iter().flatten();
    for b in groups.filter_map(|g| g.get("buckets")?.as_array()).flatten() {
        if b.get("window").and_then(Value::as_str) != Some("weekly") {
            continue;
        }
        let Some(id) = str_at(b, "/bucketId") else { continue };
        let pool = id.strip_suffix("-weekly").unwrap_or(id);
        let well_formed = !pool.is_empty()
            && pool.len() <= AGY_MAX_POOL
            && pool.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-');
        if well_formed && !out.iter().any(|(p, _)| p == pool) {
            out.push((pool.to_string(), agy_figure(b, now)));
        }
    }
    Some(out)
}

/// A weekly bucket's figure. Zero values are left out of the answer, so a bucket without a
/// remaining fraction is used up when it says when it resets, and unknown when it does not. An
/// unused bucket's reset time is a week from now and moves on every time, so it is not reported.
fn agy_figure(bucket: &Value, now: i64) -> Option<Figure> {
    let resets_ms = str_at(bucket, "/resetTime")
        .and_then(crate::outbox::time::rfc3339_to_ms)
        .filter(|ms| *ms > 0);
    let remaining = match bucket.get("remainingFraction") {
        Some(v) => v.as_f64()?,
        None => {
            resets_ms?;
            0.0
        }
    }
    .clamp(0.0, 1.0);
    let mut fig = Figure::new(now, "live");
    let reset = resets_ms.filter(|_| remaining < 1.0).map(rfc3339_ms);
    fig.add("week", None, (1.0 - remaining) * 100.0, reset);
    Some(fig)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tier_plan_names_known_tiers() {
        assert_eq!(tier_plan("default_claude_ai"), "Pro");
        assert_eq!(tier_plan("default_claude_max_20x"), "Max 20x");
        assert_eq!(tier_plan("something_new"), "something_new");
    }

    #[test]
    fn base64url_decodes_jwt_segments() {
        assert_eq!(base64url("eyJhIjoxfQ").unwrap(), br#"{"a":1}"#);
        assert_eq!(base64url("aGk").unwrap(), b"hi");
    }

    #[test]
    fn account_keys_are_stable_and_opaque() {
        let k = account_key("claude_code", "e3a474b9-f669-47c5");
        assert_eq!(k, account_key("claude_code", "e3a474b9-f669-47c5"));
        assert_ne!(k, account_key("codex", "e3a474b9-f669-47c5"));
        assert_eq!(k.len(), 16);
        assert!(!k.contains("e3a4"));
    }

    /// `cargo test -p aoc-observer quota_probe -- --ignored --nocapture`: this machine's
    /// readings (no secrets are printed).
    #[test]
    #[ignore]
    fn quota_probe() {
        let gate = QuotaGate::new();
        gate.set_enabled(true, || {});
        let mut live = ClaudeLive::default();
        println!("claude: {:?}", live.read(&gate));
        println!("codex:  {:?}", codex(&gate));
    }

    #[test]
    fn claude_reads_each_window_once_and_preserves_cents() {
        let body = serde_json::json!({
            "seven_day": {"utilization": 42.5, "resets_at":"2026-12-24T12:00:00Z"},
            "five_hour": {"utilization": 18},
            "limits": [
                {"kind":"weekly_all","percent":42.5,"is_active":true},
                {"kind":"weekly_scoped","scope":{"model":{"display_name":"Opus"},"scope_key":"OPUS"},
                 "percent":98,"resets_at":"2026-12-25T12:00:00Z","is_active":false},
                {"kind":"future_window","percent":103,"resets_at":null},
                null, {"kind":"unknown","percent":null}
            ],
            "extra_usage":{"is_enabled":true,"monthly_limit":2500,"used_credits":12.5}
        });
        let fig = claude_usage(&body, 123, "live").unwrap();
        let who = Identity { id: "a".into(), email: None, plan: None, plan_at: None };
        let r = reading(QuotaProvider::ClaudeCode, &who, None, Some(&fig));
        assert_eq!(r.used_pct, Some(42.5));
        assert_eq!(r.resets_at.as_deref(), Some("2026-12-24T12:00:00Z"));
        let limits = r.limits.unwrap();
        assert_eq!(limits.iter().map(|l| l.kind.as_str()).collect::<Vec<_>>(),
            ["week", "5h", "week:opus", "future_window"]);
        assert_eq!(limits[2].label.as_deref(), Some("Opus"));
        assert_eq!(limits[2].used_pct, 98.0);
        assert_eq!(limits[3].used_pct, 100.0);
        assert_eq!(r.extra_usage, Some(ExtraUsage {
            enabled: true, limit_cents: Some(2500.0), used_cents: Some(12.5),
        }));
    }

    #[test]
    fn claude_accepts_partial_usage_and_a_week_only_in_limits() {
        let parse = |v| claude_usage(&v, 123, "cache");
        assert!(parse(Value::Null).is_none());
        assert!(parse(serde_json::json!({"seven_day":null,"limits":null,"extra_usage":null})).is_none());
        let fig = parse(serde_json::json!({
            "seven_day":null, "five_hour":null,
            "limits":[{"kind":"weekly_all","percent":0,"resets_at":"2026-12-24T12:00:00Z"}],
            "extra_usage":{"is_enabled":false,"monthly_limit":null}
        })).unwrap();
        assert_eq!(fig.week().unwrap().used_pct, 0.0);
        assert_eq!(fig.extra_usage, Some(ExtraUsage { enabled: false, limit_cents: None, used_cents: None }));
        let short = parse(serde_json::json!({"five_hour":{"utilization":80}})).unwrap();
        assert!(short.week().is_none());
        assert_eq!(short.limits[0].kind, "5h");
    }

    #[test]
    fn codex_takes_the_newest_record_with_a_weekly_window() {
        let dir = std::env::temp_dir().join(format!("aoc-quota-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("r.jsonl");
        std::fs::write(
            &p,
            concat!(
                r#"{"timestamp":"2026-11-29T09:00:00.000Z","type":"session_meta","payload":{"creator_account_id":"acct-1"}}"#,
                "\n",
                r#"{"timestamp":"2026-11-29T10:00:00.000Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent":10.0,"window_minutes":10080,"resets_at":1796453249}}}}"#,
                "\n",
                r#"{"timestamp":"2026-11-29T11:00:00.000Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent":4.0,"window_minutes":300},"secondary":{"used_percent":37.0,"window_minutes":10080,"resets_at":1796453249},"plan_type":"pro"}}}"#,
                "\n",
                r#"{"timestamp":"2026-11-29T12:00:00.000Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent":9.0,"window_minutes":300},"secondary":null}}}"#,
                "\n",
                r#"{"timestamp":"2026-11-29T12:00:01.000Z","type":"response_item","payload":{"type":"message"}}"#,
                "\n"
            ),
        )
        .unwrap();
        assert_eq!(session_meta(&p).and_then(|s| s.creator).as_deref(), Some("acct-1"));
        let (fig, plan) = last_weekly(&p).unwrap();
        assert_eq!(fig.at_ms, crate::outbox::time::rfc3339_to_ms("2026-11-29T11:00:00.000Z").unwrap());
        assert_eq!(fig.week().unwrap().used_pct, 37.0);
        assert_eq!(fig.limits.len(), 2);
        assert_eq!(fig.limits[0].kind, "5h");
        assert_eq!(fig.limits[0].used_pct, 4.0);
        assert_eq!(plan.as_deref(), Some("pro"));
        std::fs::write(&p, r#"{"timestamp":"2026-11-29T12:00:00Z","payload":{"rate_limits":{"primary":{"used_percent":9,"window_minutes":300},"secondary":null}}}"#).unwrap();
        let (partial, _) = last_weekly(&p).unwrap();
        assert!(partial.week().is_none());
        assert_eq!(partial.limits[0].kind, "5h");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn codex_excludes_resumes_and_cached_figures_across_a_b_a() {
        use serde_json::json;
        let dir = std::env::temp_dir().join(crate::outbox::time::new_uuid_v4());
        let sessions = dir.join("sessions/2026/12/20");
        std::fs::create_dir_all(&sessions).unwrap();
        let gate = QuotaGate::new();
        gate.logins.set(dir.clone()).unwrap();
        gate.set_enabled(true, || {});
        let start = 1_800_000_000_000;
        let install = |account: &str, at: i64| {
            let auth = json!({"tokens":{"account_id":account}});
            std::fs::write(dir.join("auth.json"), auth.to_string()).unwrap();
            if at > 0 {
                let mut state = json!({"automation":"off", "since":0, "moves":[], "version":0,
                    "stopped":[], "last_switch":null});
                let claude = state.clone();
                state["last_switch"] = json!({"provider":"codex","reason":"manual","from":null,
                    "to":account_key("codex",account),"at":rfc3339_ms(start + at)});
                std::fs::write(dir.join("auto.json"), json!({"claude":claude,"codex":state}).to_string()).unwrap();
            }
        };
        let write = |name: &str, creator: &str, began: i64, observed: i64, pct: u32| {
            let meta = json!({"type":"session_meta","payload":{
                "creator_account_id":creator, "timestamp":rfc3339_ms(start + began)}});
            let reply = json!({"timestamp":rfc3339_ms(start + observed),"payload":{
                "rate_limits":{"primary":{"window_minutes":10080,"used_percent":pct}}}});
            std::fs::write(sessions.join(name), format!("{meta}\n{reply}\n")).unwrap();
        };
        let scan = || codex_with(&dir, &gate, session_meta, last_weekly).unwrap().unwrap();
        install("a", 0);
        write("original.jsonl", "a", 1, 2, 10);
        assert_eq!(scan().used_pct, Some(10.0));
        assert!(gate.poll_once(&mut || Ok(vec![scan()])));
        install("b", 10);
        write("original.jsonl", "a", 1, 50, 100); // A's session resumed on B.
        write("b.jsonl", "b", 11, 12, 35);
        assert_eq!(scan().used_pct, Some(35.0));
        let journal = dir.join(crate::core::accounts::CODEX_JOURNAL);
        std::fs::write(&journal, "{}").unwrap();
        install("a", 0);
        assert!(codex_with(&dir, &gate, session_meta, last_weekly).unwrap().is_none());
        install("a", 20);
        std::fs::remove_file(journal).unwrap();
        assert!(gate.readings().is_empty());
        write("edge.jsonl", "a", 20, 51, 99);
        assert_eq!(scan().used_pct, None);
        write("new.jsonl", "a", 21, 22, 15);
        assert!(gate.poll_once(&mut || Ok(vec![scan()])));
        assert_eq!(gate.readings()[0].used_pct, Some(15.0));
        std::fs::write(dir.join("auto.json"), "{").unwrap();
        assert!(gate.readings().is_empty());
        assert_eq!(scan().used_pct, None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unreadable_session_metadata_is_not_taken_as_unattributed() {
        let dir = std::env::temp_dir().join(format!("aoc-quota-meta-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let meta = |line: &str| {
            let p = dir.join("m.jsonl");
            std::fs::write(&p, format!("{line}\n")).unwrap();
            session_meta(&p)
        };
        // Legacy: no creator, a start time.
        let s = meta(r#"{"timestamp":"2026-11-29T09:00:00Z","type":"session_meta","payload":{"timestamp":"2026-11-29T09:00:00Z"}}"#).unwrap();
        assert!(s.creator.is_none() && s.started_ms.is_some());
        // A creator that is not a string, a payload that is not an object, not metadata at all.
        assert!(meta(r#"{"type":"session_meta","payload":{"creator_account_id":7,"timestamp":"2026-11-29T09:00:00Z"}}"#).is_none());
        assert!(meta(r#"{"type":"session_meta","payload":"x","timestamp":"2026-11-29T09:00:00Z"}"#).is_none());
        assert!(meta(r#"{"type":"response_item","payload":{}}"#).is_none());
        assert!(meta("not json").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_signed_in_account_without_a_figure_is_still_reported() {
        let who = Identity { id: "a".into(), email: Some("x@y".into()), plan: None, plan_at: None };
        let r = reading(QuotaProvider::Codex, &who, None, None);
        assert_eq!(r.used_pct, None);
        assert_eq!(r.observed_at, None);
        assert_eq!(r.source, "none");
        assert_eq!(r.account, account_key("codex", "a"));
    }

    /// The summary a hub gave (trimmed), plus a bucket per case the parser must handle.
    const AGY_SUMMARY: &str = r#"{"response":{"groups":[
      {"displayName":"Gemini Models","buckets":[
        {"bucketId":"gemini-weekly","displayName":"Weekly Limit Remaining","window":"weekly","remainingFraction":0,"resetTime":"2026-12-03T07:02:06Z"},
        {"bucketId":"gemini-5h","displayName":"Five Hour Limit Remaining","window":"5h","remainingFraction":1,"resetTime":"2026-11-30T03:23:12Z"}]},
      {"displayName":"Claude and GPT models","buckets":[
        {"bucketId":"3p-weekly","displayName":"Weekly Limit Remaining","window":"weekly","remainingFraction":1,"resetTime":"2026-12-06T22:00:00Z"},
        {"bucketId":"3p-5h","displayName":"Five Hour Limit Remaining","window":"5h","remainingFraction":1}]}],
     "description":"Within each group, models share a weekly limit and a 5-hour limit."}}"#;

    fn agy_bucket(json: &str) -> Option<QuotaLimit> {
        agy_figure(&serde_json::from_str(json).unwrap(), 1_000)?.week().cloned()
    }

    #[test]
    fn agy_reports_weekly_pools_only_keyed_without_the_suffix() {
        let pools = agy_pools(&serde_json::from_str(AGY_SUMMARY).unwrap(), 1_000).unwrap();
        let keys: Vec<&str> = pools.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(keys, ["gemini", "3p"]);
        let gemini = pools[0].1.as_ref().unwrap();
        assert_eq!(gemini.week().unwrap().used_pct, 100.0);
        assert_eq!(gemini.week().unwrap().resets_at.as_deref(), Some("2026-12-03T07:02:06.000Z"));
        assert_eq!((gemini.at_ms, gemini.source), (1_000, "live"));
        // Unused: its reset time is always a week from now, so it is not reported.
        let unused = pools[1].1.as_ref().unwrap().week().unwrap();
        assert_eq!(unused.used_pct, 0.0);
        assert_eq!(unused.resets_at, None);
        // Not a summary at all.
        assert!(agy_pools(&serde_json::json!({"code": "unauthenticated"}), 0).is_none());
    }

    #[test]
    fn agy_omitted_fraction_is_used_up_only_when_the_bucket_says_when_it_resets() {
        let used_up = agy_bucket(r#"{"bucketId":"gemini-weekly","window":"weekly","resetTime":"2026-12-03T07:02:06Z"}"#).unwrap();
        assert_eq!(used_up.used_pct, 100.0);
        assert_eq!(used_up.resets_at.as_deref(), Some("2026-12-03T07:02:06.000Z"));
        assert!(agy_bucket(r#"{"bucketId":"gemini-weekly","window":"weekly"}"#).is_none());
        // The zero time is no reset time.
        assert!(agy_bucket(r#"{"bucketId":"gemini-weekly","window":"weekly","resetTime":"1970-01-01T00:00:00Z"}"#).is_none());
        assert!(agy_bucket(r#"{"bucketId":"gemini-weekly","window":"weekly","resetTime":"soon"}"#).is_none());
        let part = agy_bucket(r#"{"window":"weekly","remainingFraction":0.25,"resetTime":"2026-12-03T07:02:06.123456Z"}"#).unwrap();
        assert!((part.used_pct - 75.0).abs() < 1e-9);
        assert_eq!(part.resets_at.as_deref(), Some("2026-12-03T07:02:06.123Z"));
    }

    #[test]
    fn agy_pools_are_reported_per_account_with_their_key() {
        let status = serde_json::json!({"userStatus": {"email": "Someone@Example.test",
            "planStatus": {"planInfo": {"planName": "Pro"}}}});
        let who = agy_identity(&status).unwrap();
        assert_eq!(who.plan.as_deref(), Some("Pro"));
        assert_eq!(who.plan_at, None);
        let pools = agy_pools(&serde_json::from_str(AGY_SUMMARY).unwrap(), 1_000).unwrap();
        let r = reading(QuotaProvider::Antigravity, &who, Some(&pools[0].0), pools[0].1.as_ref());
        assert_eq!(r.account, account_key("antigravity", "someone@example.test"));
        assert_eq!(r.pool.as_deref(), Some("gemini"));
        assert_eq!(r.label.as_deref(), Some("Someone@Example.test"));
        assert_eq!(r.used_pct, Some(100.0));
        assert!(agy_identity(&serde_json::json!({"userStatus": {}})).is_none());
    }

    #[test]
    fn agy_hub_files_of_exited_processes_and_bad_tokens_are_skipped() {
        let dir = std::env::temp_dir().join(format!("aoc-quota-agy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let hub = |name: &str, pid: u32, port: u16, csrf: &str, age_s: u64| {
            let p = dir.join(name);
            let body = serde_json::json!({"pid": pid, "httpPort": port, "httpsPort": 1, "lsVersion": "x", "csrfToken": csrf});
            std::fs::write(&p, body.to_string()).unwrap();
            let f = std::fs::File::options().write(true).open(&p).unwrap();
            f.set_modified(SystemTime::now() - Duration::from_secs(age_s)).unwrap();
        };
        hub("hub_1001.json", 11, 1001, "0f1e2d3c-aaaa-bbbb", 10); // newest, but its process is gone
        hub("hub_1002.json", 12, 1002, "1a2b-3c4d", 300);
        hub("hub_1003.json", 13, 1003, "5e6f-7a8b", 60);
        hub("hub_1004.json", 14, 1004, "bad token\r\nX-Other: 1", 0);
        hub("hub_1005.json", 15, 1005, "bad$token", 0);
        hub("other_1006.json", 16, 1006, "9c9c", 0);
        let gate = QuotaGate::new();
        gate.set_enabled(true, || {});
        let hubs = agy_hubs(&dir, &gate, |pid| pid != 11).unwrap();
        let ports: Vec<u16> = hubs.iter().map(|h| h.port).collect();
        assert_eq!(ports, [1003, 1002], "live hubs, newest first");
        assert_eq!(hubs[0].csrf, "5e6f-7a8b");
        // And the token is never shown.
        assert!(!format!("{:?}", hubs[0]).contains("5e6f"));
        assert!(agy_hub(&serde_json::json!({"pid": 1, "httpPort": 2, "csrfToken": ""})).is_none());
        assert!(agy_hub(&serde_json::json!({"pid": 1, "httpPort": 70000, "csrfToken": "ok"})).is_none());
        assert!(agy_hub(&serde_json::json!({"pid": 0, "httpPort": 2, "csrfToken": "ok"})).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn claude_account_accessor_marks_unverified_on_creds_change_until_quota_resolves() {
        let dir = std::env::temp_dir().join(format!(
            "aoc-quota-claude-cache-{}-{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let config_path = dir.join(".claude.json");
        let creds_path = dir.join(".credentials.json");

        std::fs::write(&config_path, r#"{"oauthAccount":{"accountUuid":"acct-A"}}"#).unwrap();
        std::fs::write(&creds_path, r#"{"claudeAiOauth":{"accessToken":"tok1"}}"#).unwrap();

        let cache = Mutex::new(None);
        // Simulate the quota thread having resolved the initial generation.
        let stamp_a = claude_auth_stamp(&config_path, &creds_path);
        record_claude_account_resolution(&cache, stamp_a, Some("cached-from-quota-thread".to_string()), true);

        // Unchanged files -> returns the resolved cached identity.
        assert_eq!(
            resolve_claude_account_state(&cache, &config_path, &creds_path, QuotaPolicy::Enabled),
            ClaudeAccountState::Resolved(Some("cached-from-quota-thread".to_string()))
        );

        // Credentials-only change (different size/mtime, .claude.json untouched) ->
        // MUST report `Unverified` (never repopulate from stale .claude.json, never read token).
        std::fs::write(
            &creds_path,
            r#"{"claudeAiOauth":{"accessToken":"rotated-token-different-len"}}"#,
        )
        .unwrap();
        assert_eq!(
            resolve_claude_account_state(&cache, &config_path, &creds_path, QuotaPolicy::Enabled),
            ClaudeAccountState::Unverified
        );
        // Remains Unverified on repeated calls until quota resolves the new generation.
        assert_eq!(
            resolve_claude_account_state(&cache, &config_path, &creds_path, QuotaPolicy::Enabled),
            ClaudeAccountState::Unverified
        );

        // Quota module resolves the new credential generation -> returns the new account.
        let stamp_new_creds = claude_auth_stamp(&config_path, &creds_path);
        let key_new = account_key("claude_code", "acct-from-live-profile");
        record_claude_account_resolution(&cache, stamp_new_creds, Some(key_new.clone()), true);
        assert_eq!(
            resolve_claude_account_state(&cache, &config_path, &creds_path, QuotaPolicy::Enabled),
            ClaudeAccountState::Resolved(Some(key_new.clone()))
        );

        // An unrelated `.claude.json` write that still names the old account must not bring it
        // back while the verified credential generation is unchanged.
        std::fs::write(&config_path, r#"{"oauthAccount":{"accountUuid":"acct-A"},"x":1}"#).unwrap();
        assert_eq!(
            resolve_claude_account_state(&cache, &config_path, &creds_path, QuotaPolicy::Enabled),
            ClaudeAccountState::Resolved(Some(key_new))
        );

        // A refused or unanswered token for a new generation records nothing verified, so the
        // stale config never resolves it; an unverified record is ignored too.
        std::fs::write(&creds_path, r#"{"claudeAiOauth":{"accessToken":"third-generation-token"}}"#).unwrap();
        let stamp_third = claude_auth_stamp(&config_path, &creds_path);
        record_claude_account_resolution(&cache, stamp_third, Some("stale".to_string()), false);
        assert_eq!(
            resolve_claude_account_state(&cache, &config_path, &creds_path, QuotaPolicy::Enabled),
            ClaudeAccountState::Unverified
        );

        // Config-only change with unchanged credentials (e.g. Keychain login where no creds file
        // exists or only .claude.json updated) -> picks up updated config immediately.
        std::fs::remove_file(&creds_path).unwrap();
        std::fs::write(&config_path, r#"{"oauthAccount":{"accountUuid":"acct-B-longer"}}"#).unwrap();
        let key_b = account_key("claude_code", "acct-B-longer");
        assert_eq!(
            resolve_claude_account_state(&cache, &config_path, &creds_path, QuotaPolicy::Enabled),
            ClaudeAccountState::Resolved(Some(key_b))
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn claude_account_accessor_disabled_preserves_verified_and_avoids_guessing() {
        let dir = std::env::temp_dir().join(format!(
            "aoc-quota-claude-disabled-{}-{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let config_path = dir.join(".claude.json");
        let creds_path = dir.join(".credentials.json");

        std::fs::write(&config_path, r#"{"oauthAccount":{"accountUuid":"acct-A"}}"#).unwrap();
        std::fs::write(&creds_path, r#"{"claudeAiOauth":{"accessToken":"tok-B"}}"#).unwrap();

        let cache = Mutex::new(None);

        // Unknown policy with an unverified credentials file waits for the first snapshot response.
        assert_eq!(
            resolve_claude_account_state(&cache, &config_path, &creds_path, QuotaPolicy::Unknown),
            ClaudeAccountState::Unverified
        );

        // (c) Disabled with an unverified credentials file and stale ~/.claude.json naming A:
        // must NOT guess A; resolves to unattributed (`Resolved(None)`).
        assert_eq!(
            resolve_claude_account_state(&cache, &config_path, &creds_path, QuotaPolicy::Disabled),
            ClaudeAccountState::Resolved(None)
        );

        // (a) Verified cache entry for B matching the current credentials file (path + stat):
        // Disabled uses B even though ~/.claude.json still names stale A, and preserves the
        // verified cache entry across Disabled -> Enabled transitions.
        let stamp_b = claude_auth_stamp(&config_path, &creds_path);
        let key_b = account_key("claude_code", "acct-B");
        record_claude_account_resolution(&cache, stamp_b, Some(key_b.clone()), true);
        assert_eq!(
            resolve_claude_account_state(&cache, &config_path, &creds_path, QuotaPolicy::Disabled),
            ClaudeAccountState::Resolved(Some(key_b.clone()))
        );
        // Unrelated ~/.claude.json write still does not override verified B while Disabled.
        std::fs::write(&config_path, r#"{"oauthAccount":{"accountUuid":"acct-A"},"x":1}"#).unwrap();
        assert_eq!(
            resolve_claude_account_state(&cache, &config_path, &creds_path, QuotaPolicy::Disabled),
            ClaudeAccountState::Resolved(Some(key_b.clone()))
        );
        // Verified cache entry was not discarded by Disabled mode, so Enabled immediately sees B.
        assert_eq!(
            resolve_claude_account_state(&cache, &config_path, &creds_path, QuotaPolicy::Enabled),
            ClaudeAccountState::Resolved(Some(key_b))
        );

        // (c) Rotating .credentials.json while Disabled invalidates the stat match: must resolve
        // to unattributed (`Resolved(None)`) rather than falling back to stale ~/.claude.json (A).
        std::fs::write(&creds_path, r#"{"claudeAiOauth":{"accessToken":"tok-C-rotated"}}"#).unwrap();
        assert_eq!(
            resolve_claude_account_state(&cache, &config_path, &creds_path, QuotaPolicy::Disabled),
            ClaudeAccountState::Resolved(None)
        );
        // Re-enabling quota with the new unverified .credentials.json requires verification again.
        assert_eq!(
            resolve_claude_account_state(&cache, &config_path, &creds_path, QuotaPolicy::Enabled),
            ClaudeAccountState::Unverified
        );

        // (b) No .credentials.json (e.g. Keychain login): Disabled uses ~/.claude.json's account.
        std::fs::remove_file(&creds_path).unwrap();
        let key_a = account_key("claude_code", "acct-A");
        assert_eq!(
            resolve_claude_account_state(&cache, &config_path, &creds_path, QuotaPolicy::Disabled),
            ClaudeAccountState::Resolved(Some(key_a))
        );
        // Updates to ~/.claude.json are picked up immediately while disabled with no creds file.
        std::fs::write(&config_path, r#"{"oauthAccount":{"accountUuid":"acct-local-2-longer"}}"#)
            .unwrap();
        let key_local_2 = account_key("claude_code", "acct-local-2-longer");
        assert_eq!(
            resolve_claude_account_state(&cache, &config_path, &creds_path, QuotaPolicy::Disabled),
            ClaudeAccountState::Resolved(Some(key_local_2))
        );
        // Missing oauthAccount resolves to `None` cleanly.
        std::fs::write(&config_path, r#"{}"#).unwrap();
        assert_eq!(
            resolve_claude_account_state(&cache, &config_path, &creds_path, QuotaPolicy::Disabled),
            ClaudeAccountState::Resolved(None)
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn quota_gate_blocks_calls_until_enabled_and_clears_when_disabled() {
        use std::cell::Cell;

        let gate = QuotaGate::new();
        let mut spawns = 0usize;
        let calls = Cell::new(0usize);
        let sample = || {
            let who = Identity { id: "u1".into(), email: Some("a@b.test".into()), plan: None, plan_at: None };
            vec![reading(QuotaProvider::Codex, &who, None, None)]
        };
        let mut collect = || {
            calls.set(calls.get() + 1);
            Ok(sample())
        };

        // Initially Unknown: no calls, empty readings.
        assert_eq!(gate.policy(), QuotaPolicy::Unknown);
        assert!(gate.readings().is_empty());
        assert!(!gate.poll_once(&mut collect));
        assert_eq!(calls.get(), 0);

        // Disabled by server: worker is never spawned, no calls, empty readings.
        gate.set_enabled(false, || spawns += 1);
        assert_eq!(gate.policy(), QuotaPolicy::Disabled);
        assert_eq!(spawns, 0);
        assert!(gate.readings().is_empty());
        assert!(!gate.poll_once(&mut collect));
        assert_eq!(calls.get(), 0);

        // Enabled by server: worker spawns once and polls populate readings.
        gate.set_enabled(true, || spawns += 1);
        assert_eq!(gate.policy(), QuotaPolicy::Enabled);
        assert_eq!(spawns, 1);
        assert!(gate.poll_once(&mut collect));
        assert_eq!(calls.get(), 1);
        assert_eq!(gate.readings().len(), 1);

        // Repeated enabled responses do not re-spawn the worker.
        gate.set_enabled(true, || spawns += 1);
        assert_eq!(spawns, 1);

        // Disabled again: readings clear immediately and polling stops.
        gate.set_enabled(false, || spawns += 1);
        assert_eq!(gate.policy(), QuotaPolicy::Disabled);
        assert!(gate.readings().is_empty());
        assert!(!gate.poll_once(&mut collect));
        assert_eq!(calls.get(), 1);

        // Re-enabled: existing worker is reused and polling resumes.
        gate.set_enabled(true, || spawns += 1);
        assert_eq!(spawns, 1);
        assert!(gate.poll_once(&mut collect));
        assert_eq!(calls.get(), 2);
        assert_eq!(gate.readings().len(), 1);
    }

    #[test]
    fn quota_gate_worker_thread_waits_while_unknown_or_disabled_and_wakes_on_enable() {
        use std::sync::atomic::AtomicUsize;
        use std::sync::Arc;

        let gate = Arc::new(QuotaGate::new());
        let calls = Arc::new(AtomicUsize::new(0));

        let g = Arc::clone(&gate);
        let c = Arc::clone(&calls);
        let handle = std::thread::spawn(move || {
            g.run_loop(Duration::from_secs(60), move || {
                c.fetch_add(1, Ordering::SeqCst);
                let who = Identity { id: "u1".into(), email: None, plan: None, plan_at: None };
                Ok(vec![reading(QuotaProvider::Codex, &who, None, None)])
            });
        });

        // Unknown -> zero provider calls.
        std::thread::sleep(Duration::from_millis(25));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert!(gate.readings().is_empty());

        // Disabled -> still zero provider calls.
        gate.set_enabled(false, || {});
        std::thread::sleep(Duration::from_millis(25));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert!(gate.readings().is_empty());

        // Enabled -> wakes immediately without waiting 60s and populates readings.
        gate.set_enabled(true, || {});
        let deadline = Instant::now() + Duration::from_secs(2);
        while gate.readings().is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(gate.readings().len(), 1);

        // Disabled again -> readings empty immediately.
        gate.set_enabled(false, || {});
        assert!(gate.readings().is_empty());

        // Clean shutdown of test thread.
        gate.shutdown();
        handle.join().unwrap();
    }

    #[test]
    fn quota_gate_first_enable_polls_once_and_reenable_wakes_once() {
        use std::sync::atomic::AtomicUsize;
        use std::sync::Arc;

        let gate = Arc::new(QuotaGate::new());
        let calls = Arc::new(AtomicUsize::new(0));
        let mut handle: Option<std::thread::JoinHandle<()>> = None;

        // First enable spawns the worker via `spawn_worker`. Even if the worker completes its
        // first poll before `spawn_worker` returns, generation was already bumped before spawn so
        // the worker must sleep for the full 60s cadence instead of polling a second time.
        gate.set_enabled(true, || {
            let g = Arc::clone(&gate);
            let c = Arc::clone(&calls);
            handle = Some(std::thread::spawn(move || {
                g.run_loop(Duration::from_secs(60), move || {
                    c.fetch_add(1, Ordering::SeqCst);
                    let who = Identity { id: "u1".into(), email: None, plan: None, plan_at: None };
                    Ok(vec![reading(QuotaProvider::Codex, &who, None, None)])
                });
            }));
            let deadline = Instant::now() + Duration::from_secs(2);
            while calls.load(Ordering::SeqCst) < 1 && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(2));
            }
        });

        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(calls.load(Ordering::SeqCst), 1, "first enable must poll exactly once");
        assert_eq!(gate.readings().len(), 1);

        // Redundant enabled notifications must not trigger another poll or re-spawn.
        let mut respawned = false;
        gate.set_enabled(true, || respawned = true);
        assert!(!respawned);
        std::thread::sleep(Duration::from_millis(40));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Disable, then re-enable: must wake immediately for exactly one more poll.
        gate.set_enabled(false, || {});
        assert!(gate.readings().is_empty());
        std::thread::sleep(Duration::from_millis(25));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        gate.set_enabled(true, || respawned = true);
        assert!(!respawned);
        let deadline = Instant::now() + Duration::from_secs(2);
        while calls.load(Ordering::SeqCst) < 2 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(calls.load(Ordering::SeqCst), 2, "re-enable must wake once");
        assert_eq!(gate.readings().len(), 1);

        gate.shutdown();
        handle.expect("worker spawned").join().unwrap();
    }

    #[test]
    fn claude_usage_requests_are_spaced_out_except_for_a_new_token_or_a_limit() {
        let dir = std::env::temp_dir().join(crate::outbox::time::new_uuid_v4());
        std::fs::create_dir_all(&dir).unwrap();
        let config_path = dir.join(".claude.json");
        let sign_in = |token: &str| {
            let auth = serde_json::json!({"claudeAiOauth":{"accessToken":token,"expiresAt":now_ms() + 3_600_000}});
            std::fs::write(dir.join(".credentials.json"), auth.to_string()).unwrap();
        };
        let gate = QuotaGate::new();
        gate.set_enabled(true, || {});
        let cache = Mutex::new(None);
        let mut live = ClaudeLive::default();
        let pass = |live: &mut ClaudeLive, account: &str, pct: u32| {
            let mut asked = 0;
            let reading = live
                .read_with(&config_path, &dir, &cache, &gate, |_, url, _, _| {
                    asked += usize::from(url == USAGE_URL);
                    Ok(Answer::Body(if url == PROFILE_URL {
                        serde_json::json!({"account":{"uuid":account}})
                    } else {
                        serde_json::json!({"seven_day":{"utilization":pct}})
                    }))
                })
                .unwrap()
                .unwrap();
            (asked, reading.used_pct)
        };
        sign_in("one");
        assert_eq!(pass(&mut live, "a", 10), (1, Some(10.0)));
        assert_eq!(pass(&mut live, "a", 20), (0, Some(10.0)));
        gate.ask_now.store(true, Ordering::Relaxed);
        assert_eq!(pass(&mut live, "a", 30), (1, Some(30.0)));
        assert_eq!(pass(&mut live, "a", 40), (0, Some(30.0)));
        live.asked = Instant::now().checked_sub(CLAUDE_REFRESH);
        assert_eq!(pass(&mut live, "a", 50), (1, Some(50.0)));
        sign_in("two");
        assert_eq!(pass(&mut live, "b", 60), (1, Some(60.0)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_upgraded_plan_shows_without_a_new_sign_in() {
        let dir = std::env::temp_dir().join(format!("aoc-quota-plan-{}-{}", std::process::id(), now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        let config_path = dir.join(".claude.json");
        let auth = serde_json::json!({"claudeAiOauth":{"accessToken":"one","expiresAt":now_ms() + 3_600_000}});
        std::fs::write(dir.join(".credentials.json"), auth.to_string()).unwrap();
        let gate = QuotaGate::new();
        gate.set_enabled(true, || {});
        let cache = Mutex::new(None);
        let mut live = ClaudeLive::default();
        // The plan the profile names (none: it doesn't answer), and whether the profile was asked.
        let pass = |live: &mut ClaudeLive, plan: Option<&str>| {
            let mut asked = false;
            gate.ask_now.store(true, Ordering::Relaxed);
            let reading = live
                .read_with(&config_path, &dir, &cache, &gate, |_, url, _, _| {
                    if url != PROFILE_URL {
                        return Ok(Answer::Body(serde_json::json!({"seven_day":{"utilization":10}})));
                    }
                    asked = true;
                    Ok(plan.map_or(Answer::Nothing, |p| {
                        Answer::Body(serde_json::json!({"account":{"uuid":"a"},"organization":{"plan_display_name":p}}))
                    }))
                })
                .unwrap()
                .unwrap();
            assert_eq!(reading.used_pct, Some(10.0));
            (asked, reading.plan)
        };
        let age = |live: &mut ClaudeLive| live.profile.as_mut().unwrap().1.plan_at = Some(now_ms() - PLAN_REFRESH_MS);
        assert_eq!(pass(&mut live, Some("Small")), (true, Some("Small".into())));
        assert_eq!(pass(&mut live, Some("Big")), (false, Some("Small".into())));
        age(&mut live);
        // No answer: the old name and the fresh figure still go out, and it asks again next time.
        assert_eq!(pass(&mut live, None), (true, Some("Small".into())));
        assert_eq!(pass(&mut live, Some("Big")), (true, Some("Big".into())));
        assert_eq!(pass(&mut live, Some("Other")), (false, Some("Big".into())));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn claude_aborts_before_usage_and_discards_results_when_disabled_mid_pass() {
        let dir = std::env::temp_dir().join(format!(
            "aoc-quota-claude-abort-{}-{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let config_path = dir.join(".claude.json");
        let creds_path = dir.join(".credentials.json");
        let future_ms = now_ms() + 3_600_000;
        std::fs::write(&config_path, r#"{"oauthAccount":{"accountUuid":"acct-A"}}"#).unwrap();
        std::fs::write(
            &creds_path,
            format!(r#"{{"claudeAiOauth":{{"accessToken":"tok-live","expiresAt":{future_ms}}}}}"#),
        )
        .unwrap();

        // Case 1: Disabled arrives while `/profile` is in flight -> `/usage` never runs, nothing cached.
        let gate = QuotaGate::new();
        gate.set_enabled(true, || {});
        let account_cache = Mutex::new(None);
        let mut live = ClaudeLive::default();
        let mut urls = Vec::new();
        let res = live.read_with(&config_path, &dir, &account_cache, &gate, |_live, url, _tok, _fp| {
            urls.push(url.to_string());
            gate.set_enabled(false, || {});
            Ok(Answer::Body(serde_json::json!({
                "account": { "uuid": "acct-B", "email": "b@example.test" }
            })))
        });
        assert_eq!(res, Err(PassAborted));
        assert_eq!(urls, vec![PROFILE_URL]);
        assert!(live.profile.is_none());
        assert!(live.last.is_none());
        assert!(account_cache.lock().unwrap().is_none());

        // Case 2: Disabled arrives while `/usage` is in flight -> nothing stored or reported.
        let gate = QuotaGate::new();
        gate.set_enabled(true, || {});
        let account_cache = Mutex::new(None);
        let mut live = ClaudeLive::default();
        let mut urls = Vec::new();
        let res = live.read_with(&config_path, &dir, &account_cache, &gate, |_live, url, _tok, _fp| {
            urls.push(url.to_string());
            if url == PROFILE_URL {
                Ok(Answer::Body(serde_json::json!({
                    "account": { "uuid": "acct-B", "email": "b@example.test" }
                })))
            } else {
                gate.set_enabled(false, || {});
                Ok(Answer::Body(serde_json::json!({
                    "seven_day": { "utilization": 42.0 }
                })))
            }
        });
        assert_eq!(res, Err(PassAborted));
        assert_eq!(urls, vec![PROFILE_URL, USAGE_URL]);
        assert!(live.profile.is_none());
        assert!(live.last.is_none());
        assert!(account_cache.lock().unwrap().is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn agy_aborts_after_settle_sleep_and_skips_subsequent_hub_calls_when_disabled() {
        let hubs = vec![
            Hub { pid: 101, port: 41001, csrf: "tok-1".into() },
            Hub { pid: 102, port: 41002, csrf: "tok-2".into() },
        ];
        let gate = QuotaGate::new();
        gate.set_enabled(true, || {});
        let mut agy = AgyLive;
        let mut calls = Vec::new();
        let status = serde_json::json!({"userStatus": {"email": "u@example.test"}});
        let summary: Value = serde_json::from_str(AGY_SUMMARY).unwrap();

        let res = agy.read_hubs_with(
            &hubs,
            &gate,
            |hub, method| {
                calls.push((hub.port, method.to_string()));
                if method == "GetUserStatus" {
                    Ok(Some(status.clone()))
                } else {
                    Ok(Some(summary.clone()))
                }
            },
            |_duration| {
                // Simulate disable arriving during settle sleep.
                gate.set_enabled(false, || {});
                Ok(())
            },
        );
        assert_eq!(res, Err(PassAborted));
        assert_eq!(
            calls,
            vec![
                (41001, "GetUserStatus".to_string()),
                (41001, "RetrieveUserQuotaSummary".to_string()),
            ]
        );
    }

    #[test]
    fn agy_sleep_while_enabled_wakes_immediately_when_disabled() {
        use std::sync::Arc;

        let gate = Arc::new(QuotaGate::new());
        gate.set_enabled(true, || {});
        let g = Arc::clone(&gate);
        let disabler = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            g.set_enabled(false, || {});
        });
        let started = Instant::now();
        let res = gate.sleep_while_enabled(Duration::from_secs(30));
        disabler.join().unwrap();
        assert_eq!(res, Err(PassAborted));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn codex_aborts_between_transcript_steps_when_disabled() {
        let dir = std::env::temp_dir().join(format!(
            "aoc-quota-codex-abort-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let day_dir = dir.join("sessions").join("2026").join("12").join("07");
        std::fs::create_dir_all(&day_dir).unwrap();
        std::fs::write(dir.join("auth.json"), r#"{"tokens":{"account_id":"acct-1"}}"#).unwrap();
        std::fs::write(day_dir.join("r1.jsonl"), "{}\n").unwrap();
        std::fs::write(day_dir.join("r2.jsonl"), "{}\n").unwrap();

        // Case 1: Disabled during `session_meta` of first rollout -> `last_weekly` and 2nd file never run.
        let gate = QuotaGate::new();
        gate.set_enabled(true, || {});
        let mut meta_calls = 0usize;
        let mut weekly_calls = 0usize;
        let res = codex_with(
            &dir,
            &gate,
            |_p| {
                meta_calls += 1;
                gate.set_enabled(false, || {});
                Some(Session { creator: Some("acct-1".into()), started_ms: Some(1) })
            },
            |_p| {
                weekly_calls += 1;
                None
            },
        );
        assert_eq!(res, Err(PassAborted));
        assert_eq!(meta_calls, 1);
        assert_eq!(weekly_calls, 0);

        // Case 2: Disabled during `last_weekly` of first rollout -> 2nd rollout never scanned, result discarded.
        let gate = QuotaGate::new();
        gate.set_enabled(true, || {});
        let mut meta_calls = 0usize;
        let mut weekly_calls = 0usize;
        let res = codex_with(
            &dir,
            &gate,
            |_p| {
                meta_calls += 1;
                Some(Session { creator: Some("acct-1".into()), started_ms: Some(1) })
            },
            |_p| {
                weekly_calls += 1;
                gate.set_enabled(false, || {});
                Some((
                    Figure::new(1000, "transcript"),
                    Some("pro".into()),
                ))
            },
        );
        assert_eq!(res, Err(PassAborted));
        assert_eq!(meta_calls, 1);
        assert_eq!(weekly_calls, 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn poll_once_abandons_pass_without_caching_partial_results_when_disabled() {
        let gate = QuotaGate::new();
        gate.set_enabled(true, || {});
        let mut step2_ran = false;

        let ok = gate.poll_once(&mut || {
            let mut partial = Vec::new();
            gate.ensure_enabled()?;
            let who = Identity { id: "u1".into(), email: None, plan: None, plan_at: None };
            partial.push(reading(QuotaProvider::ClaudeCode, &who, None, None));
            gate.set_enabled(false, || {});
            gate.ensure_enabled()?;
            step2_ran = true;
            Ok(partial)
        });

        assert!(!ok);
        assert!(!step2_ran);
        assert!(gate.readings().is_empty());
        // Even if re-enabled before the next poll runs, the abandoned partial reading is not in cache.
        gate.set_enabled(true, || {});
        assert!(gate.readings().is_empty());
    }

    #[test]
    fn agy_our_own_process_counts_as_alive() {
        let mut sys = sysinfo::System::new();
        assert!(pid_alive(&mut sys, std::process::id()));
    }

    /// `cargo test -p aoc-observer agy_probe -- --ignored --nocapture`: this machine's
    /// Antigravity buckets, first and second answer (ids, fractions and reset times only: no
    /// email, no token).
    #[test]
    #[ignore]
    fn agy_probe() {
        let gate = QuotaGate::new();
        gate.set_enabled(true, || {});
        let mut sys = sysinfo::System::new();
        let hubs = agy_hubs(&agy_dir(&home().unwrap()), &gate, |pid| pid_alive(&mut sys, pid)).unwrap();
        println!("live hubs: {}", hubs.len());
        let client = agy_client().unwrap();
        let show = |label: &str, v: &Value| {
            for g in v.pointer("/response/groups").and_then(Value::as_array).into_iter().flatten() {
                for b in g.get("buckets").and_then(Value::as_array).into_iter().flatten() {
                    println!(
                        "  {label} {} window={} remainingFraction={} resetTime={}",
                        b.get("bucketId").unwrap_or(&Value::Null),
                        b.get("window").unwrap_or(&Value::Null),
                        b.get("remainingFraction").unwrap_or(&Value::Null),
                        b.get("resetTime").unwrap_or(&Value::Null),
                    );
                }
            }
        };
        for hub in &hubs {
            let Ok(Some(first)) = agy_call(&client, hub, "RetrieveUserQuotaSummary", &gate) else {
                println!("hub pid {}: no answer", hub.pid);
                continue;
            };
            std::thread::sleep(AGY_SETTLE);
            let Ok(Some(second)) = agy_call(&client, hub, "RetrieveUserQuotaSummary", &gate) else { continue };
            println!("hub pid {}:", hub.pid);
            show("first ", &first);
            show("second", &second);
            let status = agy_call(&client, hub, "GetUserStatus", &gate).ok().flatten();
            println!("  identity found: {}", status.as_ref().and_then(agy_identity).is_some());
            break;
        }
        for r in AgyLive::default().read(&gate).unwrap_or_default() {
            println!(
                "reading: pool={:?} plan={:?} used_pct={:?} resets_at={:?} source={}",
                r.pool, r.plan, r.used_pct, r.resets_at, r.source
            );
        }
    }
}
