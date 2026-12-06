//! The agent accounts signed in on this machine, and the weekly (7-day) usage quota of each, so
//! the wall can show how much of each account's week is left and the owner can switch before one
//! runs out. An account is reported as soon as it is signed in, before there is a figure for it.
//!
//! - **Claude Code**: asks Anthropic once a minute with the login Claude Code keeps in
//!   `~/.claude/.credentials.json`: the profile endpoint says whose login it is (once per token)
//!   and the usage endpoint gives the figure, so the figure is always credited to the token's own
//!   account. The token is only ever sent there, is never stored or reported, and is never
//!   refreshed here (a refresh would sign Claude Code out). While it is expired, or where it lives
//!   in the macOS Keychain, the figure Claude Code itself cached in `~/.claude.json` is used, for
//!   the account that cache names.
//! - **Codex**: the newest weekly `rate_limits` record in its session transcripts (Codex writes
//!   one with every model reply), from sessions the signed-in account (`~/.codex/auth.json`)
//!   created.
//! - **Antigravity**: asks the local hub every running `agy` keeps (announced in
//!   `~/.gemini/antigravity/daemon/hub_<port>.json`, with the token it wants back) for the
//!   account's quota summary. Antigravity has two weekly quotas per account, each its own pool
//!   (`gemini`, and `3p` for Claude and GPT models); both are reported. Only that loopback hub is
//!   ever asked, and its token is never stored or reported. Nothing is reported while no `agy` is
//!   running (the server keeps the last figure).
//!
//! A background thread reads all three on its own schedule; snapshots take the cached answer.

use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aoc_protocol::wire::QuotaReading;
use aoc_protocol::QuotaProvider;
use serde_json::Value;
use sha2::{Digest, Sha256};

const REFRESH: Duration = Duration::from_secs(60);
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

static CACHE: OnceLock<Mutex<Vec<QuotaReading>>> = OnceLock::new();
/// Cached Claude account key paired with the `(size, mtime)` stamp of `~/.claude.json` and
/// `.credentials.json` at the time it was resolved. When `.credentials.json` changes, the accessor
/// reports [`ClaudeAccountState::Unverified`] until the quota module resolves the new credential
/// generation (without the accessor ever reading the credentials file or token).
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

fn claude_paths() -> Option<(PathBuf, PathBuf)> {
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

fn cache() -> &'static Mutex<Vec<QuotaReading>> {
    CACHE.get_or_init(|| {
        std::thread::Builder::new()
            .name("quota".into())
            .spawn(|| {
                let mut claude = ClaudeLive::default();
                let mut agy = AgyLive::default();
                loop {
                    let mut out = Vec::new();
                    out.extend(claude.read());
                    out.extend(codex());
                    out.extend(agy.read());
                    if let Ok(mut c) = cache().lock() {
                        *c = out;
                    }
                    std::thread::sleep(REFRESH);
                }
            })
            .ok();
        Mutex::new(Vec::new())
    })
}

/// The latest readings. Starts the reader thread on first use.
pub fn readings() -> Vec<QuotaReading> {
    cache().lock().map(|c| c.clone()).unwrap_or_default()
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
    resolve_claude_account_state(&CLAUDE_ACCOUNT_CACHE, &config_path, &creds_path)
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
) -> ClaudeAccountState {
    let current_stamp = claude_auth_stamp(config_path, creds_path);
    // With a credentials file, only the endpoint's answer for this exact credential generation
    // counts: an unrelated `~/.claude.json` write or a refused token must not bring back the
    // account the config file still names.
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
        return verified.map_or(ClaudeAccountState::Unverified, ClaudeAccountState::Resolved);
    }

    // No credentials file (a macOS Keychain login, or signed out): Claude Code's own record of
    // who is signed in is the only source.
    if let Ok(guard) = cache.lock() {
        if let Some(cached) = guard.as_ref().filter(|c| c.stamp == current_stamp) {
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

/// Whose account: the provider's id (hashed before it leaves this module), email and plan.
#[derive(Clone, Debug, PartialEq)]
struct Identity {
    id: String,
    email: Option<String>,
    plan: Option<String>,
}

/// A figure for an account: weekly share used, when the window resets, when it was read.
#[derive(Clone, Debug)]
struct Figure {
    used: f64,
    resets_at: Option<String>,
    at_ms: i64,
    source: &'static str,
}

/// `pool`: which of the account's weekly quotas, for an account with several (Antigravity).
fn reading(provider: QuotaProvider, who: &Identity, pool: Option<&str>, fig: Option<&Figure>) -> QuotaReading {
    QuotaReading {
        account: account_key(provider.as_str(), &who.id),
        provider,
        pool: pool.map(str::to_string),
        label: who.email.clone(),
        plan: who.plan.clone(),
        used_pct: fig.map(|f| f.used.clamp(0.0, 100.0) as f32),
        resets_at: fig.and_then(|f| f.resets_at.clone()),
        observed_at: fig.map(|f| rfc3339_ms(f.at_ms)),
        source: fig.map_or("none", |f| f.source).to_string(),
    }
}

// ---------------------------------------------------------------------------
// Claude Code
// ---------------------------------------------------------------------------

#[derive(Default)]
struct ClaudeLive {
    /// Whose login the current token is (asked once per token).
    profile: Option<([u8; 32], Identity)>,
    /// The last figure the endpoint gave, and whose it was.
    last: Option<(String, Figure)>,
    /// No asking before this (rate limited).
    quiet_until: Option<Instant>,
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

impl ClaudeLive {
    fn read(&mut self) -> Option<QuotaReading> {
        let (config_path, creds_dir) = claude_paths()?;
        let creds_path = creds_dir.join(".credentials.json");
        // Capture file metadata before reading so any login switch during or after this poll
        // produces a different stamp and leaves the accessor unverified until resolved.
        let stamp = claude_auth_stamp(&config_path, &creds_path);
        let config = read_json(&config_path, MAX_CONFIG);

        let configured = config.as_ref().and_then(|c| {
            Some(Identity {
                id: str_at(c, "/oauthAccount/accountUuid")?.to_string(),
                email: str_at(c, "/oauthAccount/emailAddress").map(str::to_string),
                plan: str_at(c, "/oauthAccount/planDisplayName")
                    .or_else(|| str_at(c, "/oauthAccount/organizationRateLimitTier"))
                    .map(str::to_string),
            })
        });

        // The token's own account, and its figure this round when the endpoint answered.
        // Only the endpoint's own answer verifies the account for this credential generation; a
        // refused or unanswered token leaves it unverified (see `resolve_claude_account_state`).
        let who = match self.ask(&creds_dir) {
            AskOutcome::Resolved(who, fig) => {
                if let Some(fig) = fig {
                    self.last = Some((who.id.clone(), fig));
                }
                let key = account_key(QuotaProvider::ClaudeCode.as_str(), &who.id);
                record_claude_account_resolution(&CLAUDE_ACCOUNT_CACHE, stamp, Some(key), true);
                Some(who)
            }
            AskOutcome::NoUsableToken | AskOutcome::TemporarilyUnresolved => configured,
        };
        let who = who?;

        let live = self.last.as_ref().filter(|(id, _)| *id == who.id).map(|(_, f)| f.clone());
        // Claude Code's cached figure, when it is for this account.
        let cached = config.as_ref().and_then(|c| c.get("cachedUsageUtilization")).and_then(|c| {
            if str_at(c, "/accountUuid") != Some(who.id.as_str()) {
                return None;
            }
            let week = c.pointer("/utilization/seven_day")?;
            Some(Figure {
                used: week.get("utilization")?.as_f64()?,
                resets_at: week.get("resets_at").and_then(Value::as_str).map(str::to_string),
                at_ms: c.get("fetchedAtMs")?.as_i64()?,
                source: "cache",
            })
        });
        let fig = match (live, cached) {
            (Some(l), Some(c)) => Some(if c.at_ms > l.at_ms { c } else { l }),
            (l, c) => l.or(c),
        };
        Some(reading(QuotaProvider::ClaudeCode, &who, None, fig.as_ref()))
    }

    /// The account of the login in `creds_dir`, with its weekly figure when the usage endpoint
    /// answered. Returns `NoUsableToken` when there is no usable login here (none, expired or
    /// refused: Claude Code's own record says who is signed in), or `TemporarilyUnresolved` when
    /// an unexpired token exists but Anthropic's profile endpoint could not be reached.
    fn ask(&mut self, creds_dir: &Path) -> AskOutcome {
        let Some(creds) = read_json(&creds_dir.join(".credentials.json"), MAX_SMALL) else {
            return AskOutcome::NoUsableToken;
        };
        let Some(token) = str_at(&creds, "/claudeAiOauth/accessToken") else {
            return AskOutcome::NoUsableToken;
        };
        let Some(expires) = creds.pointer("/claudeAiOauth/expiresAt").and_then(Value::as_i64) else {
            return AskOutcome::NoUsableToken;
        };
        let fingerprint: [u8; 32] = Sha256::digest(token.as_bytes()).into();
        if expires <= now_ms() + 60_000 || self.refused == Some(fingerprint) {
            return AskOutcome::NoUsableToken;
        }
        let known = self.profile.as_ref().filter(|(fp, _)| *fp == fingerprint).map(|(_, who)| who.clone());
        if self.quiet_until.is_some_and(|t| Instant::now() < t) {
            return match known {
                Some(who) => AskOutcome::Resolved(who, None),
                None => AskOutcome::TemporarilyUnresolved,
            };
        }
        let Ok(client) = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()
        else {
            return AskOutcome::TemporarilyUnresolved;
        };

        let who = match known {
            Some(who) => who,
            None => {
                let body = match self.get(&client, PROFILE_URL, token, fingerprint) {
                    Answer::Body(body) => body,
                    Answer::Refused => return AskOutcome::NoUsableToken,
                    Answer::Nothing => return AskOutcome::TemporarilyUnresolved,
                };
                let Some(id) = str_at(&body, "/account/uuid") else {
                    return AskOutcome::TemporarilyUnresolved;
                };
                let who = Identity {
                    id: id.to_string(),
                    email: str_at(&body, "/account/email").map(str::to_string),
                    plan: str_at(&body, "/organization/plan_display_name")
                        .or_else(|| str_at(&body, "/organization/rate_limit_tier"))
                        .map(str::to_string),
                };
                self.profile = Some((fingerprint, who.clone()));
                who
            }
        };

        let fig = match self.get(&client, USAGE_URL, token, fingerprint) {
            Answer::Body(body) => body.get("seven_day").filter(|w| !w.is_null()).and_then(|week| {
                Some(Figure {
                    used: week.get("utilization")?.as_f64()?,
                    resets_at: week.get("resets_at").and_then(Value::as_str).map(str::to_string),
                    at_ms: now_ms(),
                    source: "live",
                })
            }),
            // Refused: Claude Code is signing in again, so its own record says who is signed in.
            Answer::Refused => return AskOutcome::NoUsableToken,
            Answer::Nothing => None,
        };
        AskOutcome::Resolved(who, fig)
    }

    fn get(&mut self, client: &reqwest::blocking::Client, url: &str, token: &str, fingerprint: [u8; 32]) -> Answer {
        let resp = match client
            .get(url)
            .bearer_auth(token)
            .header("anthropic-beta", "oauth-2025-04-20")
            .header("User-Agent", concat!("aoc-observer/", env!("CARGO_PKG_VERSION")))
            .send()
        {
            Ok(r) => r,
            Err(_) => return Answer::Nothing,
        };
        let status = resp.status();
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            self.quiet_until = Some(Instant::now() + BACKOFF);
            return Answer::Nothing;
        }
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            self.refused = Some(fingerprint);
            return Answer::Refused;
        }
        if !status.is_success() {
            return Answer::Nothing;
        }
        let mut buf = Vec::new();
        if resp.take(MAX_SMALL).read_to_end(&mut buf).is_err() {
            return Answer::Nothing;
        }
        serde_json::from_slice(&buf).map_or(Answer::Nothing, Answer::Body)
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
    })
}

fn codex() -> Option<QuotaReading> {
    let dir = codex_home_dir()?;
    let auth_path = dir.join("auth.json");
    let who = codex_identity_from_auth(&auth_path)?;
    // For transcripts that do not say which account created them: only sessions started after
    // this sign-in.
    let signed_in_ms = std::fs::metadata(&auth_path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64);

    let fig = recent_rollouts(&dir.join("sessions"))
        .iter()
        .filter(|p| match session_meta(p) {
            Some(Session { creator: Some(c), .. }) => c == who.id,
            Some(Session { creator: None, started_ms: Some(at) }) => signed_in_ms.is_some_and(|s| at >= s),
            // Unreadable, or no way to tell when it started: whose it is is unknown.
            _ => false,
        })
        .filter_map(|p| last_weekly(p))
        .max_by_key(|(f, _)| f.at_ms);
    let mut who = who;
    if let Some((_, Some(plan))) = &fig {
        who.plan = Some(plan.clone());
    }
    Some(reading(QuotaProvider::Codex, &who, None, fig.as_ref().map(|(f, _)| f)))
}

/// The most recently written transcripts (`sessions/YYYY/MM/DD/*.jsonl`) from the newest day
/// folders, newest first. A long session keeps writing into the folder of the day it started.
fn recent_rollouts(sessions: &Path) -> Vec<PathBuf> {
    fn sorted_dirs(p: &Path) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = std::fs::read_dir(p)
            .map(|r| r.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect())
            .unwrap_or_default();
        v.sort();
        v.reverse();
        v
    }
    let week_ago = SystemTime::now() - Duration::from_secs(WEEK_MINS * 60);
    let mut files: Vec<(SystemTime, PathBuf)> = Vec::new();
    let days = sorted_dirs(sessions)
        .into_iter()
        .flat_map(|y| sorted_dirs(&y))
        .flat_map(|m| sorted_dirs(&m))
        .take(CODEX_DAY_DIRS);
    for day in days {
        for f in std::fs::read_dir(&day).into_iter().flatten().flatten() {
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
    files.sort_by_key(|f| std::cmp::Reverse(f.0));
    files.into_iter().take(CODEX_FILES).map(|(_, p)| p).collect()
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

/// The newest record with a weekly window in the tail of a Codex transcript, and its plan.
fn last_weekly(path: &Path) -> Option<(Figure, Option<String>)> {
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let start = len.saturating_sub(CODEX_TAIL);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    f.take(CODEX_TAIL).read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    text.lines().rev().filter(|l| l.contains("\"rate_limits\"")).find_map(|l| {
        let v: Value = serde_json::from_str(l).ok()?;
        let limits = v.pointer("/payload/rate_limits").filter(|r| r.is_object())?;
        let week = ["primary", "secondary"]
            .iter()
            .filter_map(|k| limits.get(*k).filter(|w| !w.is_null()))
            .find(|w| w.get("window_minutes").and_then(Value::as_u64) == Some(WEEK_MINS))?;
        let fig = Figure {
            used: week.get("used_percent")?.as_f64()?,
            resets_at: week
                .get("resets_at")
                .and_then(Value::as_i64)
                .and_then(|s| s.checked_mul(1000))
                .map(rfc3339_ms),
            at_ms: crate::outbox::time::rfc3339_to_ms(str_at(&v, "/timestamp")?)?,
            source: "transcript",
        };
        Some((fig, str_at(limits, "/plan_type").map(str::to_string)))
    })
}

/// The claims of a JWT, unverified (only the email and plan are read from it).
fn jwt_claims(jwt: &str) -> Option<Value> {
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
    fn read(&mut self) -> Vec<QuotaReading> {
        let Some(home) = home() else { return Vec::new() };
        let mut sys = sysinfo::System::new();
        let hubs = agy_hubs(&agy_dir(&home), |pid| pid_alive(&mut sys, pid));
        let Some(client) = agy_client() else { return Vec::new() };
        hubs.iter().find_map(|hub| self.ask(&client, hub)).unwrap_or_default()
    }

    /// `None` when this hub did not answer (the next one is tried).
    ///
    /// Whose account it is is asked on every pass, before and after the figures, and the figures
    /// are used only if both answers name the same account: a hub that changed account (or a
    /// new hub on a reused pid or port) mid-pass is skipped rather than credited to the wrong one.
    fn ask(&mut self, client: &reqwest::blocking::Client, hub: &Hub) -> Option<Vec<QuotaReading>> {
        let who = agy_identity(&agy_call(client, hub, "GetUserStatus")?)?;
        // The first answer may be the hub's stale cache; asking starts its refresh.
        agy_call(client, hub, "RetrieveUserQuotaSummary")?;
        std::thread::sleep(AGY_SETTLE);
        let summary = agy_call(client, hub, "RetrieveUserQuotaSummary")?;
        let after = agy_identity(&agy_call(client, hub, "GetUserStatus")?)?;
        if after.id != who.id {
            return None;
        }
        let pools = agy_pools(&summary, now_ms())?;
        Some(
            pools
                .iter()
                .map(|(pool, fig)| reading(QuotaProvider::Antigravity, &who, Some(pool), fig.as_ref()))
                .collect(),
        )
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
fn agy_hubs(dir: &Path, mut alive: impl FnMut(u32) -> bool) -> Vec<Hub> {
    let mut found: Vec<(SystemTime, Hub)> = Vec::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = e.file_name();
        if !name.to_str().is_some_and(|n| n.starts_with("hub_") && n.ends_with(".json")) {
            continue;
        }
        let Some(hub) = read_json(&e.path(), MAX_SMALL).as_ref().and_then(agy_hub) else {
            continue;
        };
        if alive(hub.pid) {
            found.push((e.metadata().and_then(|m| m.modified()).unwrap_or(UNIX_EPOCH), hub));
        }
    }
    found.sort_by_key(|(t, _)| std::cmp::Reverse(*t));
    found.into_iter().map(|(_, h)| h).collect()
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

/// One call to a hub; `None` when it fails, is refused, or the answer is too large or not JSON.
fn agy_call(client: &reqwest::blocking::Client, hub: &Hub, method: &str) -> Option<Value> {
    let resp = client
        .post(format!("http://127.0.0.1:{}/{AGY_SERVICE}/{method}", hub.port))
        .header("Content-Type", "application/json")
        .header("X-Codeium-Csrf-Token", &hub.csrf)
        .header("Connect-Protocol-Version", "1")
        .body(AGY_BODY)
        .send()
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let mut buf = Vec::new();
    resp.take(MAX_SMALL + 1).read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > MAX_SMALL {
        return None;
    }
    serde_json::from_slice(&buf).ok()
}

/// Whose account a hub is signed in to. The email is the only id it gives, so it is the key
/// (lowercased).
fn agy_identity(status: &Value) -> Option<Identity> {
    let email = str_at(status, "/userStatus/email")?;
    Some(Identity {
        id: email.to_lowercase(),
        email: Some(email.to_string()),
        plan: str_at(status, "/userStatus/planStatus/planInfo/planName").map(str::to_string),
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
    Some(Figure {
        used: (1.0 - remaining) * 100.0,
        resets_at: resets_ms.filter(|_| remaining < 1.0).map(rfc3339_ms),
        at_ms: now,
        source: "live",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let mut live = ClaudeLive::default();
        println!("claude: {:?}", live.read());
        println!("codex:  {:?}", codex());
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
        assert_eq!(fig.used, 37.0);
        assert_eq!(plan.as_deref(), Some("pro"));
        let _ = std::fs::remove_dir_all(&dir);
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
        let who = Identity { id: "a".into(), email: Some("x@y".into()), plan: None };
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

    fn agy_bucket(json: &str) -> Option<Figure> {
        agy_figure(&serde_json::from_str(json).unwrap(), 1_000)
    }

    #[test]
    fn agy_reports_weekly_pools_only_keyed_without_the_suffix() {
        let pools = agy_pools(&serde_json::from_str(AGY_SUMMARY).unwrap(), 1_000).unwrap();
        let keys: Vec<&str> = pools.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(keys, ["gemini", "3p"]);
        let gemini = pools[0].1.as_ref().unwrap();
        assert_eq!(gemini.used, 100.0);
        assert_eq!(gemini.resets_at.as_deref(), Some("2026-12-03T07:02:06.000Z"));
        assert_eq!((gemini.at_ms, gemini.source), (1_000, "live"));
        // Unused: its reset time is always a week from now, so it is not reported.
        let unused = pools[1].1.as_ref().unwrap();
        assert_eq!(unused.used, 0.0);
        assert_eq!(unused.resets_at, None);
        // Not a summary at all.
        assert!(agy_pools(&serde_json::json!({"code": "unauthenticated"}), 0).is_none());
    }

    #[test]
    fn agy_omitted_fraction_is_used_up_only_when_the_bucket_says_when_it_resets() {
        let used_up = agy_bucket(r#"{"bucketId":"gemini-weekly","window":"weekly","resetTime":"2026-12-03T07:02:06Z"}"#).unwrap();
        assert_eq!(used_up.used, 100.0);
        assert_eq!(used_up.resets_at.as_deref(), Some("2026-12-03T07:02:06.000Z"));
        assert!(agy_bucket(r#"{"bucketId":"gemini-weekly","window":"weekly"}"#).is_none());
        // The zero time is no reset time.
        assert!(agy_bucket(r#"{"bucketId":"gemini-weekly","window":"weekly","resetTime":"1970-01-01T00:00:00Z"}"#).is_none());
        assert!(agy_bucket(r#"{"bucketId":"gemini-weekly","window":"weekly","resetTime":"soon"}"#).is_none());
        let part = agy_bucket(r#"{"window":"weekly","remainingFraction":0.25,"resetTime":"2026-12-03T07:02:06.123456Z"}"#).unwrap();
        assert!((part.used - 75.0).abs() < 1e-9);
        assert_eq!(part.resets_at.as_deref(), Some("2026-12-03T07:02:06.123Z"));
    }

    #[test]
    fn agy_pools_are_reported_per_account_with_their_key() {
        let status = serde_json::json!({"userStatus": {"email": "Someone@Example.test",
            "planStatus": {"planInfo": {"planName": "Pro"}}}});
        let who = agy_identity(&status).unwrap();
        assert_eq!(who.plan.as_deref(), Some("Pro"));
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
        let hubs = agy_hubs(&dir, |pid| pid != 11);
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
            resolve_claude_account_state(&cache, &config_path, &creds_path),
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
            resolve_claude_account_state(&cache, &config_path, &creds_path),
            ClaudeAccountState::Unverified
        );
        // Remains Unverified on repeated calls until quota resolves the new generation.
        assert_eq!(
            resolve_claude_account_state(&cache, &config_path, &creds_path),
            ClaudeAccountState::Unverified
        );

        // Quota module resolves the new credential generation -> returns the new account.
        let stamp_new_creds = claude_auth_stamp(&config_path, &creds_path);
        let key_new = account_key("claude_code", "acct-from-live-profile");
        record_claude_account_resolution(&cache, stamp_new_creds, Some(key_new.clone()), true);
        assert_eq!(
            resolve_claude_account_state(&cache, &config_path, &creds_path),
            ClaudeAccountState::Resolved(Some(key_new.clone()))
        );

        // An unrelated `.claude.json` write that still names the old account must not bring it
        // back while the verified credential generation is unchanged.
        std::fs::write(&config_path, r#"{"oauthAccount":{"accountUuid":"acct-A"},"x":1}"#).unwrap();
        assert_eq!(
            resolve_claude_account_state(&cache, &config_path, &creds_path),
            ClaudeAccountState::Resolved(Some(key_new))
        );

        // A refused or unanswered token for a new generation records nothing verified, so the
        // stale config never resolves it; an unverified record is ignored too.
        std::fs::write(&creds_path, r#"{"claudeAiOauth":{"accessToken":"third-generation-token"}}"#).unwrap();
        let stamp_third = claude_auth_stamp(&config_path, &creds_path);
        record_claude_account_resolution(&cache, stamp_third, Some("stale".to_string()), false);
        assert_eq!(
            resolve_claude_account_state(&cache, &config_path, &creds_path),
            ClaudeAccountState::Unverified
        );

        // Config-only change with unchanged credentials (e.g. Keychain login where no creds file
        // exists or only .claude.json updated) -> picks up updated config immediately.
        std::fs::remove_file(&creds_path).unwrap();
        std::fs::write(&config_path, r#"{"oauthAccount":{"accountUuid":"acct-B-longer"}}"#).unwrap();
        let key_b = account_key("claude_code", "acct-B-longer");
        assert_eq!(
            resolve_claude_account_state(&cache, &config_path, &creds_path),
            ClaudeAccountState::Resolved(Some(key_b))
        );

        let _ = std::fs::remove_dir_all(&dir);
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
        let mut sys = sysinfo::System::new();
        let hubs = agy_hubs(&agy_dir(&home().unwrap()), |pid| pid_alive(&mut sys, pid));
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
            let Some(first) = agy_call(&client, hub, "RetrieveUserQuotaSummary") else {
                println!("hub pid {}: no answer", hub.pid);
                continue;
            };
            std::thread::sleep(AGY_SETTLE);
            let Some(second) = agy_call(&client, hub, "RetrieveUserQuotaSummary") else { continue };
            println!("hub pid {}:", hub.pid);
            show("first ", &first);
            show("second", &second);
            let status = agy_call(&client, hub, "GetUserStatus");
            println!("  identity found: {}", status.as_ref().and_then(agy_identity).is_some());
            break;
        }
        for r in AgyLive::default().read() {
            println!(
                "reading: pool={:?} plan={:?} used_pct={:?} resets_at={:?} source={}",
                r.pool, r.plan, r.used_pct, r.resets_at, r.source
            );
        }
    }
}
