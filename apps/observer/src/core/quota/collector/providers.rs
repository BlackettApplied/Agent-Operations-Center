//! Provider commands. Only login gets a terminal.
use std::collections::HashSet;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use aoc_protocol::{wire::QuotaReading, QuotaProvider};
use serde::Deserialize;
use serde_json::{json, Value};

use super::super::{
    codex_windows, now_ms, reading, str_at, ClaudeAccountCacheEntry, ClaudeLive, Figure, Identity,
    PassAborted, QuotaGate, MAX_SMALL,
};
use super::{Account, Provider};

const TIMEOUT: Duration = Duration::from_secs(20);
const HOUR_MS: i64 = 3_600_000;

const PRIVACY: [&str; 4] = [
    "DISABLE_TELEMETRY",
    "DISABLE_ERROR_REPORTING",
    "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC",
    "DISABLE_AUTOUPDATER",
];

impl Provider {
    // These homes belong to the collector. Replace imported settings wholesale
    // so an endpoint override, plugin or hook cannot survive into a CLI call.
    pub(in crate::core) fn configure(self, path: &Path) -> std::io::Result<()> {
        match self {
            Self::Grok => super::homes::save(path, "config.toml",
                b"[cli]\nauto_update = false\n[features]\ntelemetry = false\nremote_fetch = false\n[diagnostics]\nerror_reporting = false\n[telemetry]\ntrace_upload = false\n[experiments]\nenabled = false\n"),
            Self::Codex => super::homes::save(path, "config.toml",
                b"check_for_update_on_startup = false\n[analytics]\nenabled = false\n[features]\nplugins = false\n"),
            Self::Claude => {
                let env: std::collections::BTreeMap<_,_> = PRIVACY.map(|k| (k, "1")).into();
                super::homes::save(path, "settings.json",
                    &serde_json::to_vec(&json!({"env":env, "enabledPlugins":{}, "disableAllHooks":true}))?)
            }
        }
    }

    pub(super) fn command(self, path: &Path) -> Command {
        self.with_env(Command::new(self.name()), path)
    }

    pub(in crate::core) fn with_env(self, mut cmd: Command, path: &Path) -> Command {
        cmd.current_dir(path).env_clear().env("HOME", path);
        for key in ["PATH", "TERM", "LANG"] {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
        match self {
            Self::Grok => {
                super::super::grok::private(&mut cmd, path);
                cmd.current_dir("/")
            }
            Self::Claude => cmd
                .env("CLAUDE_CONFIG_DIR", path)
                .envs(PRIVACY.map(|key| (key, "1")))
                .env("CLAUDE_CODE_SAFE_MODE", "1")
                .args(["--setting-sources", "user"]),
            // No project configuration from a copied .codex/ subdirectory.
            Self::Codex => cmd.current_dir("/").env("CODEX_HOME", path).args([
                "--disable",
                "plugins",
                "-c",
                "analytics.enabled=false",
                "-c",
                "check_for_update_on_startup=false",
            ]),
        };
        cmd
    }
}

/// Bound the whole exchange, including initialization and shutdown. The I/O thread owns
/// both pipes, so returning from the exchange closes stdin before we wait for exit.
fn exchange<T: Send + 'static>(
    gate: &QuotaGate,
    mut cmd: Command,
    interact: impl FnOnce(ChildStdin, ChildStdout) -> Option<T> + Send + 'static,
) -> Result<Option<T>, PassAborted> {
    gate.ensure_enabled()?;
    let start = Instant::now();
    let Ok(mut child) = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return Ok(None);
    };
    let input = child.stdin.take().unwrap();
    let output = child.stdout.take().unwrap();
    let io = thread::spawn(move || interact(input, output));
    while gate.is_enabled() && !io.is_finished() && start.elapsed() < TIMEOUT {
        thread::sleep(Duration::from_millis(25));
    }
    let result = if io.is_finished() {
        let result = io.join().ok().flatten();
        // Stdin has closed. A slow app-server shutdown need not lose a valid reply.
        let grace = Instant::now();
        while gate.is_enabled() && grace.elapsed() < Duration::from_secs(1) {
            if matches!(child.try_wait(), Ok(Some(_))) {
                gate.ensure_enabled()?;
                return Ok(result);
            }
            thread::sleep(Duration::from_millis(25));
        }
        result
    } else {
        None
    };
    let _ = child.kill();
    let _ = child.wait();
    gate.ensure_enabled()?;
    Ok(result)
}

// A terminal login gets its own foreground group. The small shell supervisor
// waits with a trap so even SIGKILL of aoc (parent-death signal) tears down
// the whole group. Provider arguments are passed verbatim, never evaluated.
#[cfg(target_os = "linux")]
pub(super) fn login_command(provider: Provider, path: &Path, locks: &[&fs::File]) -> Command {
    use std::os::unix::{io::AsRawFd, process::CommandExt};
    let mut cmd = Command::new("/bin/sh");
    cmd.args([
        "-c",
        r#"trap 'kill -KILL -$$' USR1 HUP INT TERM
        "$@" </dev/tty &
        wait "$!""#,
        "aoc-login",
        provider.name(),
    ]);
    let fds: Vec<_> = locks.iter().map(|f| f.as_raw_fd()).collect();
    let parent = std::process::id() as libc::pid_t;
    // SAFETY: only async-signal-safe operations in the child. Keep the lock
    // descriptors live through exec so recovery cannot race the login.
    unsafe {
        cmd.process_group(0).pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGUSR1) != 0
                || libc::getppid() != parent
                || fds.iter().any(|&fd| libc::fcntl(fd, libc::F_SETFD, 0) < 0)
            {
                return Err(std::io::Error::last_os_error());
            }
            libc::signal(libc::SIGTTOU, libc::SIG_IGN);
            if libc::tcsetpgrp(0, libc::getpgrp()) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            libc::signal(libc::SIGTTOU, libc::SIG_DFL);
            Ok(())
        });
    }
    provider.with_env(cmd, path)
}

#[cfg(not(target_os = "linux"))]
pub(super) fn login_command(provider: Provider, path: &Path, _: &[&fs::File]) -> Command {
    provider.command(path)
}

pub(super) fn wait_login(
    gate: &QuotaGate,
    cmd: Command,
    timeout: Duration,
) -> Result<bool, PassAborted> {
    let result = wait_command(gate, cmd, timeout, true);
    #[cfg(target_os = "linux")]
    // SAFETY: reclaim this launcher's controlling terminal after the group exits.
    unsafe {
        let old = libc::signal(libc::SIGTTOU, libc::SIG_IGN);
        libc::tcsetpgrp(0, libc::getpgrp());
        libc::signal(libc::SIGTTOU, old);
    }
    result
}

fn wait_command(
    gate: &QuotaGate,
    mut cmd: Command,
    timeout: Duration,
    interruptible: bool,
) -> Result<bool, PassAborted> {
    gate.ensure_enabled()?;
    let Ok(mut child) = cmd.spawn() else {
        return Ok(false);
    };
    let start = Instant::now();
    while start.elapsed() < timeout && (!interruptible || gate.is_enabled()) {
        match child.try_wait() {
            Ok(Some(status)) => {
                gate.ensure_enabled()?;
                return Ok(status.success());
            }
            Err(_) => break,
            Ok(None) => thread::sleep(Duration::from_millis(100)),
        }
    }
    #[cfg(target_os = "linux")]
    if interruptible {
        // SAFETY: unreaped login child owns this process group.
        unsafe {
            libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    gate.ensure_enabled()?;
    Ok(false)
}

fn renew(gate: &QuotaGate, mut cmd: Command) -> Result<(), PassAborted> {
    // Once the provider rotates a grant Claude must finish saving it,
    // even if the policy changes before the CLI returns.
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    wait_command(gate, cmd, Duration::from_secs(60), false)?;
    Ok(())
}

fn claude_command(
    gate: &QuotaGate,
    path: &Path,
    args: &[&str],
) -> Result<Option<Value>, PassAborted> {
    let mut cmd = Provider::Claude.command(path);
    cmd.args(args);
    if args.first() == Some(&"-p") {
        renew(gate, cmd)?;
        return Ok(None);
    }
    exchange(gate, cmd, move |input, output| {
        drop(input);
        // auth status may exit nonzero with a useful loggedIn:false.
        serde_json::from_reader(output.take(MAX_SMALL)).ok()
    })
}

#[derive(Deserialize)]
struct CredentialTimes {
    #[serde(rename = "claudeAiOauth")]
    oauth: Expiry,
}
#[derive(Deserialize)]
struct Expiry {
    #[serde(rename = "expiresAt")]
    expires_at: i64,
}

/// Deserialize only the renewal deadline. The existing ClaudeLive reader alone handles auth.
fn access_expiry(path: &Path) -> Option<i64> {
    let path = path.join(".credentials.json");
    if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
        return None;
    }
    let file = fs::File::open(path).ok()?;
    let times: CredentialTimes =
        serde_json::from_reader(BufReader::new(file.take(MAX_SMALL))).ok()?;
    Some(times.oauth.expires_at)
}

fn needs_renewal(expiry: Option<i64>, now: i64) -> bool {
    expiry.is_some_and(|at| at <= now + HOUR_MS / 2)
}

// Claude writes projects/<encoded working directory>/<session>.jsonl. Preserve
// pre-existing sessions, including any that came with an imported login.
pub(in crate::core) fn sessions(path: &Path) -> HashSet<PathBuf> {
    let mut files = HashSet::new();
    fn visit(dir: &Path, files: &mut HashSet<PathBuf>, descend: bool) {
        if !fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()) {
            return;
        }
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() && descend {
                visit(&entry.path(), files, false);
            } else if kind.is_file() && entry.path().extension().is_some_and(|ext| ext == "jsonl") {
                files.insert(entry.path());
            }
        }
    }
    visit(&path.join("projects"), &mut files, true);
    files
}

#[derive(Default)]
pub(super) struct Claude {
    live: ClaudeLive,
    attempted_expiry: Option<i64>,
    retry_at: Option<Instant>,
    retry_delay: Duration,
    cache: Mutex<Option<ClaudeAccountCacheEntry>>,
}

impl Claude {
    pub(super) fn verified(&self) -> bool {
        self.cache
            .lock()
            .is_ok_and(|guard| guard.as_ref().is_some_and(|c| c.verified))
    }

    pub(super) fn read(
        &mut self,
        gate: &QuotaGate,
        path: &Path,
        account: &mut Account,
    ) -> Result<bool, PassAborted> {
        self.read_using(gate, path, account, claude_command)
    }

    fn read_using(
        &mut self,
        gate: &QuotaGate,
        path: &Path,
        account: &mut Account,
        mut run: impl FnMut(&QuotaGate, &Path, &[&str]) -> Result<Option<Value>, PassAborted>,
    ) -> Result<bool, PassAborted> {
        gate.ensure_enabled()?;
        let now = now_ms();
        let expiry = access_expiry(path);
        // Some CLI versions do not renew early. Try once in the lead-up and
        // retry at expiry if the CLI left the same deadline in place.
        let expired = expiry.is_some_and(|at| at <= now);
        if needs_renewal(expiry, now)
            && (self.attempted_expiry != expiry || expired)
            && (self.attempted_expiry != expiry
                || self.retry_at.is_none_or(|at| Instant::now() >= at))
        {
            let _renewal = super::RENEWAL.lock().map_err(|_| PassAborted)?;
            self.attempted_expiry = expiry;
            let before = sessions(path);
            gate.ensure_enabled()?;
            let result = run(gate, path, &["-p", "/usage"]);
            for file in sessions(path).difference(&before) {
                if fs::remove_file(file).is_err() {
                    tracing::warn!("could not delete a collector /usage session");
                }
            }
            result?;
            self.retry_at = None;
            if expired && access_expiry(path).is_some_and(|at| at <= now_ms()) {
                self.retry_delay = (self.retry_delay * 2).clamp(super::REFRESH, super::BACKOFF);
                self.retry_at = Some(Instant::now() + self.retry_delay);
            } else {
                self.retry_delay = Duration::ZERO;
            }
        }
        gate.ensure_enabled()?;
        if now.saturating_sub(account.status_at) >= HOUR_MS {
            let status = run(gate, path, &["auth", "status", "--json"])?;
            gate.ensure_enabled()?;
            account.status_at = now;
            if let Some(status) = status {
                if let Some(logged_in) = status.get("loggedIn").and_then(Value::as_bool) {
                    if !logged_in {
                        account.logged_out = true;
                        account.expires = None;
                        return Ok(false);
                    }
                    account.expires = str_at(&status, "/loginExpiresAt").map(str::to_owned);
                }
            }
        }
        // A previous verified profile or a cached config fallback cannot
        // clear a refusal. Require a fresh resolution for this login.
        if let Ok(mut cache) = self.cache.lock() {
            *cache = None;
        }
        if account.logged_out {
            self.live.profile = None;
        }
        let result = self
            .live
            .read_paths(&path.join(".claude.json"), path, &self.cache, gate)?;
        gate.ensure_enabled()?;
        let limited = self.live.quiet_until.take().is_some();
        self.apply_result(account, result);
        Ok(limited)
    }

    fn apply_result(&self, account: &mut Account, result: Option<QuotaReading>) {
        // A refused credential is definitive. A timeout or rate limit isn't a logout.
        if self.live.refused.is_some() {
            account.logged_out = true;
        } else if self.verified() {
            account.logged_out = false;
        }
        if let Some(r) = result {
            account.accept(r);
        }
    }
}

fn codex_main(reply: &Value) -> &Value {
    let by_id = &reply["rateLimitsByLimitId"];
    by_id.get("codex").filter(|v| v.is_object()).unwrap_or(&reply["rateLimits"])
}

fn codex_usage(reply: &Value) -> Option<Figure> {
    let mut fig = Figure::new(now_ms(), "live");
    let by_id = &reply["rateLimitsByLimitId"];
    codex_windows(&mut fig, codex_main(reply), None);
    for (id, limits) in by_id.as_object().into_iter().flatten() {
        if id != "codex" {
            codex_windows(&mut fig, limits, Some(id));
        }
    }
    (!fig.limits.is_empty()).then_some(fig)
}

pub(in crate::core) enum Reply {
    Reading(QuotaReading),
    SignedOut,
    Limited,
}

/// Ignore asynchronous notifications. A response is identified only by its request id.
pub(in crate::core) fn codex_rpc(
    mut input: impl Write,
    output: impl Read,
    mut enabled: impl FnMut() -> bool,
) -> Option<Reply> {
    if !enabled() {
        return None;
    }
    let init = json!({"method":"initialize", "id":1, "params":{"clientInfo":{
        "name":"aoc_collector", "title":"AOC collector", "version":env!("CARGO_PKG_VERSION")
    }}});
    writeln!(input, "{init}").ok()?;
    input.flush().ok()?;
    let mut account = None;
    let mut limits = None;
    let mut plan = None;
    for line in BufReader::new(output.take(MAX_SMALL)).lines() {
        let frame: Value = serde_json::from_str(&line.ok()?).ok()?;
        if frame.get("method").is_some() {
            continue;
        }
        let Some(id @ 1..=3) = frame["id"].as_u64() else {
            continue;
        };
        if let Some(error) = frame.get("error") {
            let message = error["message"]
                .as_str()
                .unwrap_or_default()
                .to_ascii_lowercase();
            if error["code"] == 429
                || message.contains("429")
                || message.contains("too many requests")
            {
                return Some(Reply::Limited);
            }
            if matches!(error["code"].as_i64(), Some(401 | 403))
                || [
                    "401",
                    "unauthorized",
                    "not logged in",
                    "sign in again",
                    "authentication required",
                    "refresh token expired",
                    "login required",
                ]
                .iter()
                .any(|s| message.contains(s))
            {
                return Some(Reply::SignedOut);
            }
            // A transient error reading limits can arrive before account/read.
            // Still identify the account or report a null (signed-out) login.
            if id != 3 {
                return None;
            }
            limits = Some(None);
        } else {
            let result = frame.get("result")?;
            match id {
                1 => {
                    writeln!(input, "{}", json!({"method":"initialized"})).ok()?;
                    for (id, method) in [(2, "account/read"), (3, "account/rateLimits/read")] {
                        if !enabled() {
                            return None;
                        }
                        writeln!(input, "{}", json!({"method":method, "id":id, "params":{}}))
                            .ok()?;
                    }
                    input.flush().ok()?;
                }
                2 => {
                    if result.get("account").is_none_or(Value::is_null) {
                        return Some(Reply::SignedOut);
                    }
                    account = Some(Identity {
                        id: str_at(result, "/workspaceRouting/chatgptAccountId")?.into(),
                        email: str_at(result, "/account/email").map(str::to_owned),
                        plan: str_at(result, "/account/planType").map(str::to_owned),
                        plan_at: None,
                    });
                }
                3 => {
                    // The account names the plan its login was made with. The limits are current.
                    plan = str_at(codex_main(result), "/planType").map(str::to_owned);
                    limits = Some(codex_usage(result));
                }
                _ => unreachable!(),
            }
        }
        if let (Some(who), Some(figure)) = (&mut account, &limits) {
            if let Some(plan) = plan {
                who.plan = Some(plan);
                who.plan_at = Some(now_ms());
            }
            return Some(Reply::Reading(reading(
                QuotaProvider::Codex,
                who,
                None,
                figure.as_ref(),
            )));
        }
    }
    None
}

pub(super) fn codex(
    gate: &QuotaGate,
    path: &Path,
    account: &mut Account,
) -> Result<bool, PassAborted> {
    let mut cmd = Provider::Codex.command(path);
    cmd.arg("app-server");
    // The app server can take time to initialize. Check the same live
    // permission again on the I/O thread before each account RPC.
    let policy = gate.collector_policy.get().cloned().ok_or(PassAborted)?;
    match exchange(gate, cmd, move |input, output| {
        codex_rpc(input, output, || policy.enabled())
    })? {
        Some(Reply::SignedOut) => account.logged_out = true,
        Some(Reply::Limited) => return Ok(true),
        Some(Reply::Reading(r)) => {
            account.logged_out = false;
            account.accept(r);
        }
        None => {}
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::super::tests::Temp;
    use super::*;
    use crate::core::quota::{account_key, rfc3339_ms, CLAUDE_ACCOUNT_CACHE};

    #[test]
    fn codex_matches_ids_through_notifications_and_selects_by_duration() {
        let week = json!({"usedPercent": 31, "windowDurationMins":10080, "resetsAt":12345});
        let other = json!({"usedPercent": 99, "windowDurationMins":300});
        for (primary, secondary) in [(&week, &other), (&other, &week)] {
            let frames = [
                json!({"method":"configWarning"}),
                json!({"method":"request","id":1}),
                json!({"method":"request","id":2,"result":{}}),
                json!({"method":"request","id":3,"error":{"code":429}}),
                json!({"id":1,"result":{}}),
                json!({"method":"account/updated"}),
                json!({"id":3,"result":{"rateLimitsByLimitId":{"codex":{"planType":"plus","primary":primary, "secondary":secondary}}}}),
                json!({"method":"remoteControl/status/changed"}),
                json!({"id":2,"result":{"account":{"planType":"pro","email":"a@example.test"},
                    "workspaceRouting":{"chatgptAccountId":"id"}}}),
            ];
            let lines = frames
                .iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n");
            let mut requests = vec![];
            let Some(Reply::Reading(r)) = codex_rpc(&mut requests, lines.as_bytes(), || true)
            else {
                panic!()
            };
            assert_eq!(r.used_pct, Some(31.0));
            assert_eq!(r.resets_at, Some(rfc3339_ms(12345000)));
            let limits = r.limits.unwrap();
            assert_eq!(limits.len(), 2);
            assert_eq!(limits.iter().find(|w| w.kind == "5h").unwrap().used_pct, 99.0);
            assert_eq!(r.account, account_key("codex", "id"));
            assert_eq!(r.plan.as_deref(), Some("plus"));
            assert!(r.plan_at.is_some());
            let methods: Vec<_> = String::from_utf8(requests)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str::<Value>(line).unwrap()["method"].clone())
                .collect();
            assert_eq!(
                methods,
                [
                    "initialize",
                    "initialized",
                    "account/read",
                    "account/rateLimits/read"
                ]
            );
        }
    }

    #[test]
    fn codex_keeps_partial_and_unfamiliar_windows_without_inventing_a_week() {
        assert!(codex_usage(&json!({"rateLimitsByLimitId":null})).is_none());
        let fig = codex_usage(&json!({"rateLimitsByLimitId":{
            "codex":{"primary":null,"secondary":{"windowDurationMins":90,"usedPercent":9}},
            "other":{"primary":{"windowDurationMins":10080,"usedPercent":5}},
            "unknown":{"secondary":{"windowDurationMins":300,"usedPercent":null}}
        }})).unwrap();
        assert!(fig.week().is_none());
        assert_eq!(fig.limits.len(), 2);
        assert_eq!(fig.limits[0].kind, "90m");
        assert_eq!(fig.limits[1].kind, "week:other");
    }

    #[test]
    fn codex_rechecks_policy_before_each_account_rpc() {
        for stop in 1..=3 {
            let mut requests = Vec::new();
            let mut calls = 0;
            codex_rpc(&mut requests, &br#"{"id":1,"result":{}}"#[..], || {
                calls += 1;
                calls < stop
            });
            let sent = String::from_utf8(requests).unwrap();
            assert_eq!(sent.contains("initialize"), stop > 1);
            assert_eq!(sent.contains("account/read"), stop > 2);
            assert!(!sent.contains("account/rateLimits/read"));
        }
    }

    #[test]
    fn distinguishes_logout_from_transient_errors_and_rate_limits() {
        let reply = |v: Value| codex_rpc(Vec::new(), v.to_string().as_bytes(), || true);
        assert!(matches!(
            reply(json!({"id":2,"result":{}})),
            Some(Reply::SignedOut)
        ));
        assert!(matches!(
            reply(json!({"id":2,"result":{"account":null}})),
            Some(Reply::SignedOut)
        ));
        assert!(matches!(
            reply(json!({"id":3,"error":{"code":429}})),
            Some(Reply::Limited)
        ));
        assert!(reply(json!({"id":3,"error":{"code":500}})).is_none());
        for message in [
            "codex account authentication required to read rate limits",
            "unavailable",
        ] {
            let lines = format!(
                "{}\n{}",
                json!({"id":3,"error":{"code":-32600,"message":message}}),
                json!({"id":2,"result":{"account":null}})
            );
            assert!(matches!(
                codex_rpc(Vec::new(), lines.as_bytes(), || true),
                Some(Reply::SignedOut)
            ));
        }
    }

    #[test]
    fn claude_renews_only_near_expiry_cleans_its_session_and_uses_private_cache() {
        let tmp = Temp::new();
        let path = &tmp.0;
        let projects = path.join("projects").join("test");
        fs::create_dir_all(&projects).unwrap();
        fs::write(projects.join("existing.jsonl"), []).unwrap();
        fs::write(
            path.join(".claude.json"),
            br#"{"oauthAccount":{"accountUuid":"local"}}"#,
        )
        .unwrap();
        let expiry = |delta| {
            fs::write(
                path.join(".credentials.json"),
                json!({"claudeAiOauth":{"expiresAt":now_ms()+delta}}).to_string(),
            )
            .unwrap()
        };
        let mut claude = Claude::default();
        let mut account = Account::default();
        let gate = QuotaGate::new();
        let before = CLAUDE_ACCOUNT_CACHE.lock().unwrap().clone();
        let mut calls = Vec::new();
        let mut run = |_: &QuotaGate, _: &Path, args: &[&str]| {
            calls.push(args.join(" "));
            if args.first() == Some(&"-p") {
                fs::write(projects.join("new.jsonl"), []).unwrap();
                return Ok(None);
            }
            Ok(Some(
                json!({"loggedIn":true,"loginExpiresAt":"2030-01-01T00:00:00Z"}),
            ))
        };
        expiry(HOUR_MS);
        assert_eq!(
            claude.read_using(&gate, path, &mut account, &mut run),
            Err(PassAborted)
        );
        gate.set_enabled(true, || {});
        claude
            .read_using(&gate, path, &mut account, &mut run)
            .unwrap();
        assert_eq!(
            account.reading().unwrap().login_expires_at.as_deref(),
            Some("2030-01-01T00:00:00Z")
        );
        // A matching cached profile under backoff exercises the verified identity
        // write in read_with, without any HTTP access.
        use sha2::{Digest, Sha256};
        fs::write(
            path.join(".credentials.json"),
            json!({"claudeAiOauth":{"expiresAt":now_ms()+HOUR_MS/2, "accessToken":"fixture"}})
                .to_string(),
        )
        .unwrap();
        claude.live.profile = Some((
            Sha256::digest(b"fixture").into(),
            Identity {
                id: "local".into(),
                email: None,
                plan: None,
                plan_at: None,
            },
        ));
        claude.live.quiet_until = Some(Instant::now() + Duration::from_secs(60));
        claude
            .read_using(&gate, path, &mut account, &mut run)
            .unwrap();
        assert!(projects.join("existing.jsonl").is_file());
        assert!(!projects.join("new.jsonl").exists());
        assert_eq!(calls, ["auth status --json", "-p /usage"]);
        assert!(claude.verified());
        let reading = account.reading();
        account.logged_out = true;
        claude.apply_result(&mut account, reading);
        assert!(!account.logged_out);
        claude.live.refused = Some([0; 32]);
        claude.apply_result(&mut account, None);
        assert!(account.logged_out);
        assert_eq!(before, *CLAUDE_ACCOUNT_CACHE.lock().unwrap());
        assert!(needs_renewal(Some(1), 2));
        assert!(!needs_renewal(None, 2));
    }

    #[test]
    fn disabled_gate_aborts_between_renewal_and_status() {
        let tmp = Temp::new();
        fs::write(
            tmp.0.join(".credentials.json"),
            br#"{"claudeAiOauth":{"expiresAt":1}}"#,
        )
        .unwrap();
        let gate = QuotaGate::new();
        gate.set_enabled(true, || {});
        let mut n = 0;
        let result =
            Claude::default().read_using(&gate, &tmp.0, &mut Account::default(), |gate, _, _| {
                n += 1;
                gate.set_enabled(false, || {});
                Ok(None)
            });
        assert_eq!(result, Err(PassAborted));
        assert_eq!(n, 1);
    }

    #[test]
    fn expired_access_retries_with_backoff_and_only_a_refusal_marks_logout() {
        let tmp = Temp::new();
        fs::write(
            tmp.0.join(".credentials.json"),
            br#"{"claudeAiOauth":{"expiresAt":1}}"#,
        )
        .unwrap();
        let mut claude = Claude::default();
        let mut account = Account::default();
        let gate = QuotaGate::new();
        gate.set_enabled(true, || {});
        let renewals = std::cell::Cell::new(0);
        let mut run = |_: &QuotaGate, _: &Path, args: &[&str]| {
            if args[0] == "-p" {
                renewals.set(renewals.get() + 1);
            }
            Ok(None)
        };
        for _ in 0..2 {
            claude
                .read_using(&gate, &tmp.0, &mut account, &mut run)
                .unwrap();
            assert!(!account.logged_out);
        }
        assert_eq!(renewals.get(), 1);
        let delay = claude.retry_delay;
        claude.retry_at = Some(Instant::now());
        claude
            .read_using(&gate, &tmp.0, &mut account, &mut run)
            .unwrap();
        assert_eq!(renewals.get(), 2);
        assert!(claude.retry_delay > delay);
        assert!(!account.logged_out);
        account.status_at = 0;
        claude
            .read_using(&gate, &tmp.0, &mut account, |_, _, args| {
                assert_eq!(args, ["auth", "status", "--json"]);
                Ok(Some(json!({"loggedIn":false})))
            })
            .unwrap();
        assert!(account.logged_out);
    }

    #[test]
    fn each_child_uses_its_own_home_and_codex_always_disables_plugins_and_updates() {
        let tmp = Temp::new();
        for (provider, var) in [
            (Provider::Codex, "CODEX_HOME"),
            (Provider::Grok, "GROK_HOME"),
            (Provider::Claude, "CLAUDE_CONFIG_DIR"),
        ] {
            let cmd = provider.command(&tmp.0);
            for key in [var, "HOME"] {
                assert!(cmd
                    .get_envs()
                    .any(|(k, v)| k == key && v == Some(tmp.0.as_os_str())));
            }
            if provider == Provider::Claude {
                for key in PRIVACY {
                    assert!(cmd
                        .get_envs()
                        .any(|(k, v)| k == key && v == Some(std::ffi::OsStr::new("1"))));
                }
            }
            if provider == Provider::Grok {
                for (key, value) in [
                    ("GROK_REMOTE_FETCH", "false"),
                    ("GROK_TELEMETRY_ENABLED", "false"),
                    ("GROK_TELEMETRY_TRACE_UPLOAD", "false"),
                    ("GROK_ERROR_REPORTING", "false"),
                    ("GROK_EXTERNAL_OTEL", "false"),
                    ("GROK_DISABLE_AUTOUPDATER", "1"),
                    ("GROK_DISABLE_EXPERIMENTS", "1"),
                ] {
                    assert!(cmd.get_envs().any(|(k, v)| k == key && v == Some(std::ffi::OsStr::new(value))));
                }
            }
            if provider == Provider::Codex {
                let args = cmd
                    .get_args()
                    .map(|s| s.to_str().unwrap())
                    .collect::<Vec<_>>();
                assert!(args.windows(2).any(|a| a == ["--disable", "plugins"]));
                assert!(args.contains(&"check_for_update_on_startup=false"));
                assert!(args.contains(&"analytics.enabled=false"));
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn disabled_mid_renewal_waits_for_the_cli_to_save_then_stops() {
        let tmp = Temp::new();
        let gate = QuotaGate::new();
        gate.set_enabled(true, || {});
        let mut cmd = Command::new("sh");
        cmd.current_dir(&tmp.0)
            .args(["-c", "touch started; sleep 0.4; touch saved"]);
        thread::scope(|scope| {
            scope.spawn(|| {
                let start = Instant::now();
                while !tmp.0.join("started").exists() {
                    assert!(start.elapsed() < Duration::from_secs(5));
                    thread::sleep(Duration::from_millis(5));
                }
                gate.set_enabled(false, || {});
            });
            assert_eq!(renew(&gate, cmd), Err(PassAborted));
        });
        assert!(tmp.0.join("saved").exists());
    }

    #[cfg(unix)]
    #[test]
    fn login_is_bounded_and_lingering_app_server_cannot_discard_a_reply() {
        let gate = QuotaGate::new();
        gate.set_enabled(true, || {});
        let mut login = Command::new("sleep");
        login.arg("15");
        let start = Instant::now();
        assert_eq!(
            wait_login(&gate, login, Duration::from_millis(100)),
            Ok(false)
        );
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "echo ready; exec sleep 15"]);
        let reply = exchange(&gate, cmd, |_, out| {
            BufReader::new(out).lines().next()?.ok()
        })
        .unwrap();
        assert_eq!(reply.as_deref(), Some("ready"));
        assert!(start.elapsed() < Duration::from_secs(5));
    }
}
