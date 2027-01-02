//! Only Grok's CLI talks to the provider or renews a login.
use std::collections::HashMap;
use std::env;
use std::fs::File;
use std::process::{Command, Stdio};
use std::thread;

use serde::Deserialize;

use super::*;
use crate::core::platform::{grok_home, hidden_command, isolate_cli, stop_cli, user_home_dir};

pub(super) const INTERVAL: Duration = Duration::from_secs(300);
const TIMEOUT: Duration = Duration::from_secs(20);
const OUTPUT_CAP: u64 = 64 * 1024;

#[derive(Deserialize)]
struct Issuer {
    user_id: Option<String>,
}

// Stream the one public identifier. Serde skips every other field, including credentials.
fn user_id(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    let issuers: HashMap<String, Issuer> =
        serde_json::from_reader(BufReader::new(file.take(MAX_SMALL))).ok()?;
    let mut ids = issuers
        .into_values()
        .filter_map(|i| i.user_id)
        .filter(|id| !id.trim().is_empty());
    let id = ids.next()?;
    ids.all(|other| other == id).then_some(id)
}

pub(crate) fn account(home: &Path) -> Option<String> {
    static CACHE: Mutex<Option<(PathBuf, FileStat, String)>> = Mutex::new(None);
    let path = home.join("auth.json");
    let stat = file_stat(&path)?;
    let mut cached = CACHE.lock().ok()?;
    if let Some((p, stamp, key)) = cached.as_ref() {
        if p == &path && *stamp == stat {
            return Some(key.clone());
        }
    }
    let key = account_key("grok", &user_id(&path)?);
    *cached = Some((path, stat, key.clone()));
    Some(key)
}

fn binary(home: &Path, collector: bool) -> Option<PathBuf> {
    let name = format!("grok{}", env::consts::EXE_SUFFIX);
    let mut dirs = Vec::new();
    // The collector trusts only PATH, never binaries in an imported login.
    if !collector {
        dirs.push(home.join("bin"));
        if let Some(user) = user_home_dir() {
            dirs.extend([user.join(".grok/bin"), user.join(".local/bin")]);
        }
    }
    dirs.extend(env::split_paths(&env::var_os("PATH").unwrap_or_default()));
    #[cfg(unix)]
    if !collector {
        dirs.extend(["/usr/local/bin", "/opt/homebrew/bin"].map(PathBuf::from));
    }
    dirs.into_iter()
        .filter(|p| p.is_absolute())
        .map(|p| p.join(&name))
        .find(|p| p.is_file())?
        .canonicalize().ok()
}

pub(super) fn private(cmd: &mut Command, home: &Path) {
    cmd.env("GROK_HOME", home)
        .env("DISABLE_TELEMETRY", "1")
        .env("DISABLE_ERROR_REPORTING", "1")
        .env("GROK_REMOTE_FETCH", "false")
        .env("GROK_TELEMETRY_ENABLED", "false")
        .env("GROK_ERROR_REPORTING", "false")
        .env("GROK_TELEMETRY_TRACE_UPLOAD", "false")
        .env("GROK_EXTERNAL_OTEL", "false")
        .env("GROK_DISABLE_AUTOUPDATER", "1")
        .env("GROK_DISABLE_EXPERIMENTS", "1");
}

fn command(home: &Path, bin: &Path, collector: bool) -> Command {
    let mut cmd = hidden_command(bin);
    if collector {
        return collector::Provider::Grok.with_env(cmd, home);
    }
    // Inherit no hook markers, API keys, auth paths or endpoint/config overrides.
    cmd.current_dir(home).env_clear();
    for name in [
        "HOME",
        "PATH",
        "LANG",
        "TMPDIR",
        "TEMP",
        "TMP",
        "SystemRoot",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
    ] {
        if let Some(value) = env::var_os(name) {
            cmd.env(name, value);
        }
    }
    private(&mut cmd, home);
    cmd
}

fn output(mut cmd: Command, deadline: Instant, gate: &QuotaGate) -> Option<Vec<u8>> {
    // A quick disable and re-enable between polls still cancels the running CLI.
    gate.cancel_grok.store(false, Ordering::Release);
    let active = || Instant::now() < deadline && !gate.cancel_grok.load(Ordering::Acquire) && gate.is_enabled();
    if !active() {
        return None;
    }
    isolate_cli(&mut cmd);
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let Ok(reader) = thread::Builder::new().spawn(move || {
        let mut buf = Vec::new();
        stdout.take(OUTPUT_CAP + 1).read_to_end(&mut buf).ok()?;
        (buf.len() <= OUTPUT_CAP as usize).then_some(buf)
    }) else {
        stop_cli(&mut child);
        tracing::warn!("could not start Grok output reader");
        return None;
    };
    // Keep the group leader unreaped while a descendant could still hold stdout.
    while active() {
        if reader.is_finished() {
            match child.try_wait() {
                Ok(Some(status)) => return reader.join().ok()?.filter(|_| status.success()),
                Err(_) => break,
                Ok(None) => {}
            }
        }
        thread::sleep(Duration::from_millis(10));
    }
    stop_cli(&mut child);
    // A detached descendant may still hold the pipe open.
    None
}

fn parse_version(out: &[u8]) -> Option<&str> {
    let version = std::str::from_utf8(out)
        .ok()?
        .strip_prefix("grok ")?
        .split_whitespace()
        .next()?;
    (version.len() <= 40 && version.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
        .then_some(version)
}

fn usage(body: &Value, who: &mut Identity, now: i64) -> Option<QuotaReading> {
    let provider = QuotaProvider::Grok;
    match body["status"].as_str()? {
        "ok" => {}
        "managedByTeam" | "apiKey" | "modelEndpoint" | "selfMetered" | "noBillingData" => {
            who.plan = None;
            who.plan_at = None;
            return Some(reading(provider, who, None, None));
        }
        _ => return None,
    }
    who.plan = str_at(body, "/plan").map(String::from);
    who.plan_at = Some(now);
    let mut fig = Figure::new(now, "live");
    let kind = match body["period"].as_str() {
        Some("weekly") => Some("week"),
        Some("monthly") => Some("month"),
        _ => None,
    };
    if let (Some(kind), Some(used)) = (kind, body["usedPercent"].as_f64()) {
        fig.add(
            kind,
            None,
            used,
            str_at(body, "/resetsAt").map(String::from),
        );
    }
    let extra = &body["payAsYouGo"];
    let cents = |key: &str| extra[key].as_f64().filter(|v| *v >= 0.0);
    let mode = extra["mode"].as_str();
    if matches!(
        mode,
        Some("limited" | "unlimited" | "noPersonalLimit" | "disabled")
    ) {
        let enabled = mode != Some("disabled");
        fig.extra_usage = Some(ExtraUsage {
            enabled,
            used_cents: enabled.then(|| cents("usedCents")).flatten(),
            limit_cents: (mode == Some("limited"))
                .then(|| cents("limitCents"))
                .flatten(),
        });
    }
    Some(reading(provider, who, None, Some(&fig)))
}

#[derive(Default)]
pub(super) struct Live {
    stamp: Option<FileStat>,
    who: Option<Identity>,
    next: Option<Instant>,
    last: Option<QuotaReading>,
    pub(super) signed_out: bool,
}

impl Live {
    pub(super) fn machine(
        &mut self,
        gate: &QuotaGate,
    ) -> Result<Option<QuotaReading>, PassAborted> {
        let Some(home) = grok_home() else {
            return Ok(None);
        };
        self.read(gate, &home, false)
    }

    pub(super) fn read(
        &mut self,
        gate: &QuotaGate,
        home: &Path,
        collector: bool,
    ) -> Result<Option<QuotaReading>, PassAborted> {
        self.refresh(gate, home, collector, Instant::now() + TIMEOUT)
    }

    fn refresh(
        &mut self,
        gate: &QuotaGate,
        home: &Path,
        collector: bool,
        deadline: Instant,
    ) -> Result<Option<QuotaReading>, PassAborted> {
        let path = home.join("auth.json");
        gate.ensure_enabled()?;
        let stamp = file_stat(&path);
        if stamp != self.stamp {
            self.stamp = stamp;
            self.who = None;
            self.last = None;
            self.signed_out = false;
        }
        if self.stamp.is_none() || self.next.is_some_and(|t| Instant::now() < t) {
            return Ok(self.last.clone());
        }
        self.next = Some(Instant::now() + BACKOFF);
        let Some(bin) = binary(home, collector) else { return Ok(None) };
        let Some(stat) = file_stat(&bin) else { return Ok(None) };
        let ask = |args: &[&str]| {
            if file_stat(&bin)? != stat {
                return None;
            }
            let mut cmd = command(home, &bin, collector);
            cmd.args(args);
            output(cmd, deadline, gate)
        };
        let major = ask(&["--version"])
            .as_deref()
            .and_then(parse_version)
            .and_then(|v| v.split_once('.')?.0.parse::<u32>().ok());
        gate.ensure_enabled()?;
        if !matches!(major, Some(2..)) {
            return Ok(None);
        }
        if self.who.is_none() {
            let Some(id) = user_id(&path) else {
                return Ok(None);
            };
            let body = ask(&["whoami", "--format", "json"])
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
            gate.ensure_enabled()?;
            let Some(body) = body else {
                return Ok(self.last.clone());
            };
            if body["isAuthenticated"] != true {
                if body["isAuthenticated"] == false {
                    self.signed_out = true;
                    self.last = None;
                }
                return Ok(self.last.clone());
            }
            self.signed_out = false;
            self.who = Some(Identity {
                id,
                email: str_at(&body, "/userInfo/email").map(String::from),
                plan: None,
                plan_at: None,
            });
        }
        gate.ensure_enabled()?;
        let body = ask(&["usage", "--json"]).and_then(|b| serde_json::from_slice::<Value>(&b).ok());
        gate.ensure_enabled()?;
        let after = file_stat(&path);
        if after != self.stamp {
            // A CLI renewal can rewrite the login. Never attach a reply to a different account.
            if self.who.as_ref().map(|w| &w.id) != user_id(&path).as_ref() {
                self.last = None;
                self.who = None;
                return Ok(None);
            }
            self.stamp = after;
        }
        if let Some(r) = body
            .as_ref()
            .and_then(|b| usage(b, self.who.as_mut()?, now_ms()))
        {
            self.last = Some(r);
            self.next = Some(Instant::now() + INTERVAL);
        } else {
            // A revoked login may leave auth.json unchanged. Recheck it after backoff.
            self.who = None;
        }
        Ok(self.last.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn who() -> Identity {
        Identity {
            id: "fixture".into(),
            email: None,
            plan: None,
            plan_at: None,
        }
    }

    #[test]
    fn week_and_month_preserve_percent_and_cents() {
        let mut reply = json!({
            "status":"ok","plan":"Ultra","period":"weekly","usedPercent":0.62,
            "resetsAt":"2027-01-08T16:56:12Z","payAsYouGo":{"mode":"unlimited","usedCents":0},
            "partialFailure":null
        });
        let r = usage(&reply, &mut who(), 1000).unwrap();
        assert_eq!(r.provider, QuotaProvider::Grok);
        assert_eq!(r.account, account_key("grok", "fixture"));
        assert_eq!(r.plan.as_deref(), Some("Ultra"));
        assert_eq!(r.used_pct, Some(0.62));
        assert_eq!(r.resets_at.as_deref(), Some("2027-01-08T16:56:12Z"));
        assert_eq!(r.limits.unwrap()[0].kind, "week");
        assert_eq!(r.observed_at, Some(rfc3339_ms(1000)));
        assert_eq!(r.source, "live");
        assert_eq!(r.extra_usage.unwrap().used_cents, Some(0.0));
        reply["period"] = json!("monthly");
        for mode in [
            "limited",
            "unlimited",
            "noPersonalLimit",
            "disabled",
            "unknown",
        ] {
            reply["payAsYouGo"] = json!({"mode":mode,"usedCents":4,"limitCents":30});
            let r = usage(&reply, &mut who(), 2000).unwrap();
            assert!(r.used_pct.is_none() && r.resets_at.is_none());
            let limit = &r.limits.unwrap()[0];
            assert_eq!(limit.kind, "month");
            assert_eq!(limit.used_pct, 0.62);
            assert_eq!(limit.resets_at.as_deref(), Some("2027-01-08T16:56:12Z"));
            if mode == "unknown" {
                assert!(r.extra_usage.is_none());
            } else {
                let extra = r.extra_usage.unwrap();
                assert_eq!(extra.enabled, mode != "disabled");
                assert_eq!(extra.limit_cents, (mode == "limited").then_some(30.0));
                assert_eq!(extra.used_cents, (mode != "disabled").then_some(4.0));
            }
        }
        for status in [
            "apiKey",
            "noBillingData",
            "managedByTeam",
            "modelEndpoint",
            "selfMetered",
        ] {
            let r = usage(&json!({"status":status}), &mut who(), 0).unwrap();
            assert_eq!(r.source, "none");
            assert!(r.used_pct.is_none() && r.limits.is_none());
        }
        let r = usage(
            &json!({"status":"ok","plan":null,"period":null,"usedPercent":null,"resetsAt":null}),
            &mut who(),
            0,
        )
        .unwrap();
        assert!(r.plan.is_none() && r.used_pct.is_none() && r.resets_at.is_none());
        assert!(usage(&json!({}), &mut who(), 0).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn cli_runs_only_when_enabled_signed_in_and_due() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;
        let home = env::temp_dir().join(crate::outbox::time::new_uuid_v4());
        fs::create_dir_all(home.join("bin")).unwrap();
        let bin = home.join("bin/grok");
        fs::write(
            &bin,
            r#"#!/bin/sh
if read -r line; then exit 1; fi
test "$GROK_HOME" -ef . || exit 1
test "$GROK_TELEMETRY_ENABLED" = false || exit 1
test "$GROK_REMOTE_FETCH" = false || exit 1
test -z "$GROK_CONFIG$GROK_CONFIG_PATH$GROK_XAI_API_BASE_URL$GROK_HOOK_EVENT$GROK_HOOK_NAME$GROK_SESSION_ID" || exit 1
echo "$*" >> calls
case "$*" in
  --version) if test -e legacy; then echo "grok 1.9.0"; else echo "grok 2.0.31"; fi ;;
  "whoami --format json") if test -e signed-out; then echo '{"isAuthenticated":false}'; exit 0; fi
    echo '{"isAuthenticated":true,"userInfo":{"email":"label"}}' ;;
  "usage --json") test ! -e fail || exit 1
    echo '{"status":"ok","period":"weekly","usedPercent":5}' ;;
  *) exit 1 ;;
esac
"#,
        )
        .unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
        let auth = home.join("auth.json");
        let gate = QuotaGate::new();
        let mut live = Live::default();
        let poll = |live: &mut Live| live.read(&gate, &home, false);
        let calls = || fs::read_to_string(home.join("calls")).unwrap_or_default();
        gate.set_enabled(true, || {});
        assert!(poll(&mut live).unwrap().is_none());
        fs::write(&auth, r#"{"issuer":{"user_id":"first"}}"#).unwrap();
        gate.set_enabled(false, || {});
        assert!(poll(&mut live).is_err());
        assert!(calls().is_empty());
        gate.set_enabled(true, || {});
        let first = poll(&mut live).unwrap().unwrap();
        assert_eq!(first.account, account(&home).unwrap());
        assert_eq!(first.label.as_deref(), Some("label"));
        assert_eq!(poll(&mut live).unwrap(), Some(first.clone()));
        assert_eq!(calls().matches("usage --json").count(), 1);
        assert!(live.next.unwrap().duration_since(Instant::now()).as_secs() >= 298);
        // The same wrapper can now point to an older CLI.
        fs::write(home.join("legacy"), []).unwrap();
        live.next = None;
        assert!(poll(&mut live).unwrap().is_none());
        assert_eq!(calls(), "--version\nwhoami --format json\nusage --json\n--version\n");
        fs::remove_file(home.join("legacy")).unwrap();
        live.next = None;
        fs::write(home.join("fail"), []).unwrap();
        assert_eq!(poll(&mut live).unwrap(), Some(first));
        assert!(live.next.unwrap().duration_since(Instant::now()).as_secs() >= 598);
        assert_eq!(calls().matches("whoami --format json").count(), 1);
        fs::write(home.join("signed-out"), []).unwrap();
        live.next = None;
        assert!(poll(&mut live).unwrap().is_none());
        assert!(live.signed_out && live.last.is_none());
        fs::remove_file(home.join("signed-out")).unwrap();
        fs::write(&auth, r#"{"issuer":{"user_id":"second"}}"#).unwrap();
        assert!(poll(&mut live).unwrap().is_none());
        assert_eq!(account(&home), Some(account_key("grok", "second")));
        fs::remove_file(home.join("fail")).unwrap();
        live.next = None;
        assert_eq!(
            poll(&mut live).unwrap().unwrap().account,
            account(&home).unwrap()
        );
        assert_eq!(calls().matches("whoami --format json").count(), 3);
        fs::write(
            &auth,
            r#"{"one":{"user_id":"first"},"two":{"user_id":"second"}}"#,
        )
        .unwrap();
        assert!(account(&home).is_none());
        fs::write(&auth, r#"{"issuer":{"user_id":"third"}}"#).unwrap();
        fs::write(home.join("signed-out"), []).unwrap();
        live.next = None;
        assert!(poll(&mut live).unwrap().is_none());
        assert!(live.signed_out);
        assert!(live.who.is_none());
        assert_eq!(calls().matches("--version").count(), 6);
        assert_eq!(calls().matches("usage --json").count(), 3);
        fs::remove_dir_all(home).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn version_gate_and_one_deadline_cover_all_probes() {
        use std::fs;
        let home = env::temp_dir().join(crate::outbox::time::new_uuid_v4());
        fs::create_dir(&home).unwrap();
        fs::write(
            home.join("auth.json"),
            r#"{"issuer":{"user_id":"fixture"}}"#,
        )
        .unwrap();
        let gate = QuotaGate::new();
        gate.set_enabled(true, || {});
        use std::os::unix::fs::PermissionsExt;
        fs::create_dir(home.join("bin")).unwrap();
        let bin = home.join("bin/grok");
        let install = |version: &str| {
            fs::write(&bin, r#"#!/bin/sh
                echo "$*" >>calls
                case "$1" in
                  --version) echo "grok VERSION" ;;
                  whoami) sleep .15; echo '{"isAuthenticated":true}' ;;
                  usage) sleep .2; echo '{"status":"ok"}' ;;
                esac"#.replace("VERSION", version)).unwrap();
            fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
        };
        install("1.9.0");
        let mut live = Live::default();
        for _ in 0..2 {
            live.next = None;
            assert!(live
                .read(&gate, &home, false)
                .unwrap()
                .is_none());
        }
        assert_eq!(
            fs::read_to_string(home.join("calls")).unwrap(),
            "--version\n--version\n"
        );
        install("2.0.31");
        live.next = None;
        let start = Instant::now();
        assert!(live
            .refresh(
                &gate,
                &home,
                false,
                start + Duration::from_millis(300)
            )
            .unwrap()
            .is_none());
        assert!(fs::read_to_string(home.join("calls"))
            .unwrap()
            .ends_with("usage --json\n"));
        std::thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(50));
                gate.set_enabled(false, || {});
            });
            live.next = None;
            assert_eq!(live.read(&gate, &home, false), Err(PassAborted));
        });
        fs::remove_dir_all(home).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn version_check_pins_the_binary_and_rechecks_a_new_path_with_the_same_stat() {
        use std::fs;
        use std::os::unix::fs::{symlink, PermissionsExt};
        let home = env::temp_dir().join(crate::outbox::time::new_uuid_v4());
        fs::create_dir_all(home.join("bin")).unwrap();
        fs::write(home.join("auth.json"), r#"{"issuer":{"user_id":"fixture"}}"#).unwrap();
        let new = home.join("bin/new");
        fs::write(&new, r#"#!/bin/sh
echo "${0##*/} $*" >> calls
case "${0##*/} $1" in
  "new --version") ln -sf old bin/grok; echo "grok 2.0.31" ;;
  "new whoami") echo '{"isAuthenticated":true}' ;;
  "new usage") echo '{"status":"ok"}' ;;
  "old --version") echo "grok 1.0" ;;
esac
"#).unwrap();
        fs::set_permissions(&new, fs::Permissions::from_mode(0o700)).unwrap();
        fs::hard_link(&new, home.join("bin/old")).unwrap();
        symlink("new", home.join("bin/grok")).unwrap();
        let gate = QuotaGate::new();
        gate.set_enabled(true, || {});
        let mut live = Live::default();
        assert!(live.read(&gate, &home, false).unwrap().is_some());
        live.next = None;
        assert!(live.read(&gate, &home, false).unwrap().is_none());
        assert_eq!(fs::read_to_string(home.join("calls")).unwrap(),
            "new --version\nnew whoami --format json\nnew usage --json\nold --version\n");
        fs::remove_dir_all(home).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn disabling_and_shutting_down_stop_the_running_cli_group() {
        static GATE: QuotaGate = QuotaGate::new();
        let home = env::temp_dir().join(crate::outbox::time::new_uuid_v4());
        std::fs::create_dir(&home).unwrap();
        let dir = home.clone();
        let (done, stopped) = std::sync::mpsc::channel();
        GATE.set_enabled(true, || GATE.spawn_grok(move || {
            let mut cmd = Command::new("sh");
            cmd.current_dir(&dir).args(["-c", "(sleep 1; touch survived) & touch started; wait"]);
            output(cmd, Instant::now() + TIMEOUT, &GATE);
            done.send(()).unwrap();
            Err(PassAborted)
        }));
        for shutdown in [false, true] {
            let start = Instant::now();
            while !home.join("started").exists() {
                assert!(start.elapsed() < Duration::from_secs(3));
                thread::sleep(Duration::from_millis(5));
            }
            if shutdown {
                GATE.shutdown();
                stopped.try_recv().unwrap();
            } else {
                GATE.set_enabled(false, || {});
                stopped.recv_timeout(Duration::from_secs(2)).unwrap();
                std::fs::remove_file(home.join("started")).unwrap();
                GATE.set_enabled(true, || unreachable!());
            }
        }
        thread::sleep(Duration::from_millis(1100));
        assert!(!home.join("survived").exists());
        std::fs::remove_dir_all(home).unwrap();
    }

    #[cfg(all(unix, target_pointer_width = "64"))]
    #[test]
    fn worker_spawn_failure_does_not_panic() {
        static GATE: QuotaGate = QuotaGate::new();
        if env::var_os("AOC_TEST_NO_STACK").is_some() {
            GATE.set_enabled(true, || GATE.spawn_grok(|| unreachable!()));
            assert!(GATE.grok_worker.lock().unwrap().is_none());
            return;
        }
        let result = Command::new(env::current_exe().unwrap())
            .args(["--test-threads=1", "--exact", "core::quota::grok::tests::worker_spawn_failure_does_not_panic"])
            .env("AOC_TEST_NO_STACK", "1")
            .env("RUST_MIN_STACK", (1_u64 << 61).to_string())
            .output().unwrap();
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stdout));
    }

    #[test]
    fn shutdown_bounds_the_wait_for_a_stalled_worker() {
        static GATE: QuotaGate = QuotaGate::new();
        let (started, ready) = std::sync::mpsc::channel();
        let (release, stalled) = std::sync::mpsc::channel();
        GATE.set_enabled(true, || GATE.spawn_grok(move || {
            started.send(()).unwrap();
            let _ = stalled.recv_timeout(Duration::from_secs(5));
            Err(PassAborted)
        }));
        ready.recv_timeout(Duration::from_secs(3)).unwrap();
        let start = Instant::now();
        GATE.shutdown();
        assert!((Duration::from_secs(2)..Duration::from_secs(3)).contains(&start.elapsed()));
        release.send(()).unwrap();
        GATE.grok_worker.lock().unwrap().take().unwrap().join().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn deadline_does_not_wait_for_detached_stdout() {
        use std::os::unix::process::CommandExt;
        if let Some(marker) = env::var_os("AOC_TEST_PIPE_MARKER") {
            let mut detached = Command::new("sleep").arg("2").process_group(0).spawn().unwrap();
            std::fs::write(marker, []).unwrap();
            detached.wait().unwrap();
            return;
        }
        let marker = env::temp_dir().join(crate::outbox::time::new_uuid_v4());
        let gate = QuotaGate::new();
        gate.set_enabled(true, || {});
        let mut cmd = Command::new(env::current_exe().unwrap());
        cmd.args(["--exact", "core::quota::grok::tests::deadline_does_not_wait_for_detached_stdout"])
            .env("AOC_TEST_PIPE_MARKER", &marker);
        let start = Instant::now();
        assert!(output(cmd, start + Duration::from_millis(500), &gate).is_none());
        assert!(start.elapsed() < Duration::from_millis(1500));
        std::fs::remove_file(marker).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn overlong_failed_and_stalled_commands_do_not_supply_readings() {
        let gate = QuotaGate::new();
        gate.set_enabled(true, || {});
        let run = |script, timeout| {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", script]);
            output(cmd, Instant::now() + timeout, &gate)
        };
        assert!(run("head -c 65537 /dev/zero", TIMEOUT).is_none());
        assert!(run("echo '{}'; exit 1", TIMEOUT).is_none());
        let start = Instant::now();
        let marker = env::temp_dir().join(crate::outbox::time::new_uuid_v4());
        let mut cmd = Command::new("sh");
        cmd.args(["-c", r#"(sleep .4; touch "$1") & wait"#, "sh"])
            .arg(&marker);
        assert!(output(cmd, start + Duration::from_millis(100), &gate).is_none());
        thread::sleep(Duration::from_millis(500));
        assert!(!marker.exists());
        assert!(start.elapsed() < Duration::from_secs(4));
    }
}
