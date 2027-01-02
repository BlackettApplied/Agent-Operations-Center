//! Only Grok's CLI talks to the provider or renews a login.
use std::collections::HashMap;
use std::env;
use std::fs::File;
use std::process::{Command, Stdio};
use std::thread;

use serde::Deserialize;

use super::*;
use crate::core::platform::{grok_home, hidden_command, user_home_dir};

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

fn binary(home: &Path) -> Option<PathBuf> {
    let name = format!("grok{}", env::consts::EXE_SUFFIX);
    let mut dirs = vec![home.join("bin")];
    if let Some(user) = user_home_dir() {
        dirs.extend([user.join(".grok/bin"), user.join(".local/bin")]);
    }
    dirs.extend(env::split_paths(&env::var_os("PATH").unwrap_or_default()));
    #[cfg(unix)]
    dirs.extend(["/usr/local/bin", "/opt/homebrew/bin"].map(PathBuf::from));
    dirs.into_iter()
        .filter(|p| p.is_absolute())
        .map(|p| p.join(&name))
        .find(|p| p.is_file())
}

pub(super) fn private(cmd: &mut Command, home: &Path) {
    cmd.env("GROK_HOME", home)
        .env("DISABLE_TELEMETRY", "1")
        .env("DISABLE_ERROR_REPORTING", "1")
        .env("GROK_TELEMETRY_ENABLED", "false")
        .env("GROK_ERROR_REPORTING", "false")
        .env("GROK_TELEMETRY_TRACE_UPLOAD", "false")
        .env("GROK_EXTERNAL_OTEL", "false")
        .env("GROK_DISABLE_AUTOUPDATER", "1")
        .env("GROK_DISABLE_EXPERIMENTS", "1");
}

fn machine_command(home: &Path) -> Option<Command> {
    let mut cmd = hidden_command(binary(home)?);
    cmd.current_dir(home);
    // Query the login in this home, even if the service inherited an API key.
    for name in [
        "GROK_AUTH_PATH",
        "GROK_AUTH",
        "GROK_AUTH_PROVIDER_COMMAND",
        "CURSOR_AUTH_TOKEN",
        "XAI_API_KEY",
    ] {
        cmd.env_remove(name);
    }
    private(&mut cmd, home);
    Some(cmd)
}

fn output(mut cmd: Command, timeout: Duration) -> Option<Vec<u8>> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let reader = thread::spawn(move || {
        let mut buf = Vec::new();
        stdout.take(OUTPUT_CAP + 1).read_to_end(&mut buf).ok()?;
        (buf.len() <= OUTPUT_CAP as usize).then_some(buf)
    });
    let start = Instant::now();
    while start.elapsed() < timeout {
        match child.try_wait() {
            Ok(Some(status)) if status.success() && reader.is_finished() => {
                return reader.join().ok()?
            }
            Ok(Some(status)) if !status.success() => return None,
            Err(_) => break,
            _ => thread::sleep(Duration::from_millis(10)),
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    None
}

pub(crate) fn version() -> Option<String> {
    let mut cmd = machine_command(&grok_home()?)?;
    cmd.arg("--version");
    let out = output(cmd, Duration::from_secs(1))?;
    let version = std::str::from_utf8(&out).ok()?.split_whitespace().nth(1)?;
    (version.len() <= 40 && version.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
        .then(|| version.into())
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
    // A successful device login in a fresh home can precede the first plan reading.
    pub(super) fn login_identity(&self) -> Option<QuotaReading> {
        Some(reading(QuotaProvider::Grok, self.who.as_ref()?, None, None))
    }

    pub(super) fn machine(
        &mut self,
        gate: &QuotaGate,
    ) -> Result<Option<QuotaReading>, PassAborted> {
        let Some(home) = grok_home() else {
            return Ok(None);
        };
        self.read(gate, &home, || machine_command(&home))
    }

    pub(super) fn read(
        &mut self,
        gate: &QuotaGate,
        home: &Path,
        command: impl Fn() -> Option<Command>,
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
        let ask = |args: &[&str]| {
            let mut cmd = command()?;
            cmd.args(args);
            output(cmd, TIMEOUT)
        };
        self.next = Some(Instant::now() + BACKOFF);
        if self.who.is_none() {
            let Some(id) = user_id(&path) else {
                return Ok(None);
            };
            // Older releases treat an unknown subcommand as a prompt.
            let mut email = None;
            if ask(&["help", "whoami"]).is_some() {
                gate.ensure_enabled()?;
                let Some(body) = ask(&["whoami", "--format", "json"])
                    .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                else {
                    return Ok(None);
                };
                if body["isAuthenticated"] != true {
                    self.signed_out = body["isAuthenticated"] == false;
                    return Ok(None);
                }
                email = str_at(&body, "/userInfo/email").map(String::from);
            }
            self.signed_out = false;
            self.who = Some(Identity {
                id,
                email,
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
echo "$*" >> calls
case "$*" in
  "help whoami") exit 0 ;;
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
        let poll = |live: &mut Live| live.read(&gate, &home, || machine_command(&home));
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
        assert_eq!(live.login_identity().unwrap().account, first.account);
        assert_eq!(first.label.as_deref(), Some("label"));
        assert_eq!(poll(&mut live).unwrap(), Some(first.clone()));
        assert_eq!(calls().matches("usage --json").count(), 1);
        assert!(live.next.unwrap().duration_since(Instant::now()).as_secs() >= 298);
        live.next = None;
        fs::write(home.join("fail"), []).unwrap();
        assert_eq!(poll(&mut live).unwrap(), Some(first));
        assert!(live.next.unwrap().duration_since(Instant::now()).as_secs() >= 598);
        assert_eq!(calls().matches("whoami --format json").count(), 1);
        fs::write(&auth, r#"{"issuer":{"user_id":"second"}}"#).unwrap();
        assert!(poll(&mut live).unwrap().is_none());
        assert_eq!(account(&home), Some(account_key("grok", "second")));
        fs::remove_file(home.join("fail")).unwrap();
        live.next = None;
        assert_eq!(
            poll(&mut live).unwrap().unwrap().account,
            account(&home).unwrap()
        );
        assert_eq!(calls().matches("whoami --format json").count(), 2);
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
        assert!(live.login_identity().is_none());
        assert_eq!(calls().matches("usage --json").count(), 3);
        fs::remove_dir_all(home).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn overlong_failed_and_stalled_commands_do_not_supply_readings() {
        let run = |script, timeout| {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", script]);
            output(cmd, timeout)
        };
        assert!(run("head -c 65537 /dev/zero", TIMEOUT).is_none());
        assert!(run("echo '{}'; exit 1", TIMEOUT).is_none());
        let start = Instant::now();
        assert!(run("exec sleep 10", Duration::from_millis(60)).is_none());
        assert!(start.elapsed() < Duration::from_secs(4));
    }
}
