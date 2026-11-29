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
//!
//! A background thread reads both on its own schedule; snapshots take the cached answer.

use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aoc_protocol::wire::QuotaReading;
use aoc_protocol::Provider;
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

fn cache() -> &'static Mutex<Vec<QuotaReading>> {
    CACHE.get_or_init(|| {
        std::thread::Builder::new()
            .name("quota".into())
            .spawn(|| {
                let mut claude = ClaudeLive::default();
                loop {
                    let mut out = Vec::new();
                    out.extend(claude.read());
                    out.extend(codex());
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

fn home() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}

fn read_capped(path: &Path, max: u64) -> Option<Vec<u8>> {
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
fn account_key(provider: &str, id: &str) -> String {
    let h = Sha256::digest(format!("aoc-quota:{provider}:{id}").as_bytes());
    h.iter().take(8).map(|b| format!("{b:02x}")).collect()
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

fn reading(provider: Provider, who: &Identity, fig: Option<&Figure>) -> QuotaReading {
    QuotaReading {
        account: account_key(
            match provider {
                Provider::ClaudeCode => "claude_code",
                _ => "codex",
            },
            &who.id,
        ),
        provider,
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

impl ClaudeLive {
    fn read(&mut self) -> Option<QuotaReading> {
        let home = home()?;
        let config_dir = std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from);
        let config_path = config_dir.as_ref().map_or_else(|| home.join(".claude.json"), |d| d.join(".claude.json"));
        let creds_dir = config_dir.unwrap_or_else(|| home.join(".claude"));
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
        let asked = self.ask(&creds_dir);
        if let Some((who, Some(fig))) = &asked {
            self.last = Some((who.id.clone(), fig.clone()));
        }
        // Signed in now: the login Claude Code is using; Claude Code's own record otherwise.
        let who = asked.map(|(w, _)| w).or(configured)?;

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
        Some(reading(Provider::ClaudeCode, &who, fig.as_ref()))
    }

    /// The account of the login in `creds_dir`, with its weekly figure when the usage endpoint
    /// answered. `None` when there is no usable login here (none, expired or refused: Claude Code
    /// is signing in again, so its own record says who is signed in) or its owner is unknown.
    fn ask(&mut self, creds_dir: &Path) -> Option<(Identity, Option<Figure>)> {
        let creds = read_json(&creds_dir.join(".credentials.json"), MAX_SMALL)?;
        let token = str_at(&creds, "/claudeAiOauth/accessToken")?;
        let expires = creds.pointer("/claudeAiOauth/expiresAt").and_then(Value::as_i64)?;
        let fingerprint: [u8; 32] = Sha256::digest(token.as_bytes()).into();
        if expires <= now_ms() + 60_000 || self.refused == Some(fingerprint) {
            return None;
        }
        let known = self.profile.as_ref().filter(|(fp, _)| *fp == fingerprint).map(|(_, who)| who.clone());
        if self.quiet_until.is_some_and(|t| Instant::now() < t) {
            return known.map(|who| (who, None));
        }
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .ok()?;

        let who = match known {
            Some(who) => who,
            None => {
                let Answer::Body(body) = self.get(&client, PROFILE_URL, token, fingerprint) else {
                    return None;
                };
                let who = Identity {
                    id: str_at(&body, "/account/uuid")?.to_string(),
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
            Answer::Refused => return None,
            Answer::Nothing => None,
        };
        Some((who, fig))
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

fn codex() -> Option<QuotaReading> {
    let dir = std::env::var_os("CODEX_HOME").map(PathBuf::from).or_else(|| home().map(|h| h.join(".codex")))?;
    let auth_path = dir.join("auth.json");
    let auth = read_json(&auth_path, MAX_SMALL)?;
    let claims = str_at(&auth, "/tokens/id_token").and_then(jwt_claims);
    let claim = |k: &str| claims.as_ref().and_then(|c| str_at(c, k)).map(str::to_string);
    let who = Identity {
        id: str_at(&auth, "/tokens/account_id")
            .map(str::to_string)
            .or_else(|| claim("/https:~1~1api.openai.com~1auth/chatgpt_account_id"))?,
        email: claim("/email"),
        plan: claim("/https:~1~1api.openai.com~1auth/chatgpt_plan_type"),
    };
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
    Some(reading(Provider::Codex, &who, fig.as_ref().map(|(f, _)| f)))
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
        let r = reading(Provider::Codex, &who, None);
        assert_eq!(r.used_pct, None);
        assert_eq!(r.observed_at, None);
        assert_eq!(r.source, "none");
        assert_eq!(r.account, account_key("codex", "a"));
    }
}
