use std::env;
use std::fs;
use std::io::{self, IsTerminal, Read};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::{providers, Home, Provider, Result, SIGNED_OUT, TRY_LATER};

pub(super) trait Cli {
    fn login(&self, provider: Provider, dir: &Path, device: bool) -> Result<()>;
    fn check(&self, provider: Provider, dir: &Path, live: Option<&Home>) -> Result<Value>;
}

pub(super) struct Native<'a> {
    pub home: &'a Path,
}

fn executable(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(windows)]
    true
}

fn binary(provider: Provider) -> String {
    format!("{}{}", provider.name(), env::consts::EXE_SUFFIX)
}

pub(super) fn bundled(home: &Path, provider: Provider) -> Option<PathBuf> {
    let os = match env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    };
    let arch = match env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    let platform = format!("{os}-{arch}");
    let native = format!("{}-{}", env::consts::OS, env::consts::ARCH);
    let (prefix, folders) = match provider {
        Provider::Claude => (
            "anthropic.claude-code-",
            vec!["resources/native-binary".into()],
        ),
        Provider::Codex => (
            "openai.chatgpt-",
            vec![format!("bin/{native}"), format!("bin/{platform}")],
        ),
    };
    fs::read_dir(home.join(".vscode/extensions"))
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let (version, suffix) = name.strip_prefix(prefix)?.split_once('-')?;
            if suffix != platform && suffix != native {
                return None;
            }
            let numbers = version
                .split('.')
                .map(|s| s.parse::<u64>().ok())
                .collect::<Option<Vec<_>>>()?;
            let path = folders
                .iter()
                .map(|folder| entry.path().join(folder).join(binary(provider)))
                .find(|path| executable(path))?;
            Some((numbers, path))
        })
        .max()
        .map(|(_, path)| path)
}

fn find(home: &Path, provider: Provider) -> Result<PathBuf> {
    let mut dirs: Vec<_> = env::split_paths(&env::var_os("PATH").unwrap_or_default()).collect();
    dirs.extend([
        home.join(".local/bin"),
        home.join(".npm-global/bin"),
        home.join(".cargo/bin"),
    ]);
    if provider == Provider::Claude {
        dirs.push(home.join(".claude/local"));
    }
    #[cfg(unix)]
    dirs.extend(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"].map(PathBuf::from));
    #[cfg(windows)]
    if let Some(appdata) = env::var_os("APPDATA") {
        dirs.push(PathBuf::from(appdata).join("npm"));
    }
    for dir in dirs.into_iter().filter(|p| p.is_absolute()) {
        let path = dir.join(binary(provider));
        if executable(&path) {
            return Ok(path);
        }
        #[cfg(windows)]
        if executable(&path.with_extension("cmd")) {
            return Ok(path.with_extension("cmd"));
        }
    }
    bundled(home, provider).ok_or("Install the provider CLI or its VS Code extension first.")
}

pub(super) fn overrides_login(name: &str) -> bool {
    #[cfg(windows)]
    let upper = name.to_ascii_uppercase();
    #[cfg(windows)]
    let name = upper.as_str();
    [
        "ANTHROPIC_",
        "CLAUDE",
        "CODEX_",
        "OPENAI_",
        "AZURE_OPENAI_",
        "CHATGPT_",
    ]
    .iter()
    .any(|prefix| name.starts_with(prefix))
        || matches!(
            name,
            "API_KEY"
                | "AUTH_TOKEN"
                | "AWS_BEARER_TOKEN_BEDROCK"
                | "GOOGLE_APPLICATION_CREDENTIALS"
                | "GEMINI_API_KEY"
                | "GOOGLE_API_KEY"
                | "NODE_OPTIONS"
                | "NODE_PATH"
                | "BUN_OPTIONS"
                | "BASH_ENV"
                | "ENV"
                | "LD_PRELOAD"
                | "DYLD_INSERT_LIBRARIES"
                | "SSLKEYLOGFILE"
        )
}

// Keep the OS home and desktop session. Only a duplicate check can target a live login.
fn command(mut cmd: Command, provider: Provider, dir: &Path, live: Option<&Home>) -> Command {
    cmd.current_dir(dir);
    for (key, _) in env::vars_os() {
        if overrides_login(&key.to_string_lossy()) {
            cmd.env_remove(key);
        }
    }
    let path = live.map_or(dir, |h| h.dir.as_path());
    match provider {
        Provider::Claude => {
            if live.is_none_or(|h| h.config.as_ref() == Some(&path.join(".claude.json"))) {
                cmd.env("CLAUDE_CONFIG_DIR", path);
            }
            cmd.args(["--setting-sources", "user"]);
        }
        Provider::Codex => {
            cmd.env("CODEX_HOME", path).args([
                "--disable",
                "plugins",
                "-c",
                "analytics.enabled=false",
                "-c",
                "check_for_update_on_startup=false",
                "-c",
                "cli_auth_credentials_store=\"file\"",
            ]);
        }
    }
    cmd
}

pub(super) fn terminal() -> Result<()> {
    if io::stdin().is_terminal() && io::stdout().is_terminal() && io::stderr().is_terminal() {
        Ok(())
    } else {
        Err("Sign-in needs an interactive terminal.")
    }
}

impl Cli for Native<'_> {
    fn login(&self, provider: Provider, dir: &Path, device: bool) -> Result<()> {
        terminal()?;
        let mut cmd = self.login_command(&find(self.home, provider)?, provider, dir, device)?;
        // Inherit the console handles on Windows as well as Unix.
        if cmd.status().is_ok_and(|s| s.success()) {
            Ok(())
        } else {
            Err("Sign-in did not finish.")
        }
    }

    fn check(&self, provider: Provider, dir: &Path, live: Option<&Home>) -> Result<Value> {
        self.verify(&find(self.home, provider)?, provider, dir, live)
    }
}

impl Native<'_> {
    pub(super) fn login_command(
        &self,
        program: &Path,
        provider: Provider,
        dir: &Path,
        device: bool,
    ) -> Result<Command> {
        provider.collector()
            .configure(dir)
            .map_err(|_| "Cannot prepare the private sign-in folder.")?;
        let mut cmd = command(Command::new(program), provider, dir, None);
        match provider {
            Provider::Claude => {
                cmd.args(["auth", "login"]);
            }
            Provider::Codex => {
                cmd.arg("login");
                if device {
                    cmd.arg("--device-auth");
                }
            }
        }
        Ok(cmd)
    }

    pub(super) fn verify(
        &self,
        program: &Path,
        provider: Provider,
        dir: &Path,
        live: Option<&Home>,
    ) -> Result<Value> {
        provider.collector()
            .configure(dir)
            .map_err(|_| "Cannot prepare the private sign-in folder.")?;
        let run = |kind| {
            let hidden = crate::core::platform::hidden_command(program);
            let mut cmd = command(hidden, provider, dir, live);
            match kind {
                Check::Usage => cmd.args(["-p", "/usage"]),
                Check::Status => cmd.args(["auth", "status", "--json"]),
                Check::Codex => cmd.arg("app-server"),
            };
            run_check(cmd, kind, Duration::from_secs(60))
        };
        if provider == Provider::Codex {
            return run(Check::Codex);
        }
        // Never clean up sessions in a user's live folder.
        let before = live.is_none().then(|| providers::sessions(dir));
        let result = run(Check::Usage);
        if let Some(before) = before {
            for session in providers::sessions(dir).difference(&before) {
                let _ = fs::remove_file(session);
            }
        }
        if result == Err(SIGNED_OUT) {
            return result;
        }
        // A silent /usage failure can still have an explicit signed-out status.
        let status = run(Check::Status)?;
        result?;
        Ok(status)
    }
}

#[derive(Clone, Copy)]
pub(super) enum Check {
    Usage,
    Status,
    Codex,
}

pub(super) fn codex(input: impl io::Write, output: impl Read) -> Result<Value> {
    use providers::Reply;
    match providers::codex_rpc(input, output, || true) {
        // The collector can still report an identity when the limits request failed.
        Some(Reply::Reading(r)) if r.limits.is_some() => Ok(Value::String(r.account)),
        Some(Reply::SignedOut) => Err(SIGNED_OUT),
        _ => Err(TRY_LATER),
    }
}

fn claude(kind: Check, output: impl Read) -> Result<Value> {
    let mut bytes = vec![];
    output
        .take(1024 * 1024)
        .read_to_end(&mut bytes)
        .map_err(|_| TRY_LATER)?;
    if matches!(kind, Check::Status) {
        let status: Value = serde_json::from_slice(&bytes).map_err(|_| TRY_LATER)?;
        return if status["loggedIn"] == false {
            Err(SIGNED_OUT)
        } else {
            Ok(status)
        };
    }
    // /usage can report an OAuth refusal while local auth status still says logged in.
    let msg = String::from_utf8_lossy(&bytes).to_ascii_lowercase();
    let contains = |terms: &[&str]| terms.iter().any(|s| msg.contains(s));
    if contains(&["429", "too many requests", "rate_limit_error"]) {
        Err(TRY_LATER)
    } else if contains(&[
        "http 401",
        "http 403",
        "error: 401",
        "error: 403",
        "unauthorized",
        "authentication_error",
        "invalid_grant",
        "invalid oauth token",
        "token revoked",
        "token has been revoked",
        "refresh token expired",
        "refresh token has expired",
        "not logged in",
    ]) {
        Err(SIGNED_OUT)
    } else {
        Ok(Value::Null)
    }
}

// The caller can close the app server's stdin even while the reader waits for a reply.
#[derive(Clone)]
struct ProbeInput(Arc<Mutex<Option<ChildStdin>>>);

impl io::Write for ProbeInput {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .unwrap()
            .as_mut()
            .ok_or(io::ErrorKind::BrokenPipe)?
            .write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(()) // ChildStdin is unbuffered.
    }
}

pub(super) fn run_check(mut cmd: Command, kind: Check, timeout: Duration) -> Result<Value> {
    use std::thread;
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let (output, writer) = io::pipe().map_err(|_| TRY_LATER)?;
    let stderr = if matches!(kind, Check::Usage) {
        Stdio::from(writer.try_clone().map_err(|_| TRY_LATER)?)
    } else {
        Stdio::null()
    };
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(writer)
        .stderr(stderr)
        .spawn()
        .map_err(|_| TRY_LATER)?;
    drop(cmd);
    let mut probe = None;
    let worker = if matches!(kind, Check::Codex) {
        let input = ProbeInput(Arc::new(Mutex::new(child.stdin.take())));
        probe = Some(input.clone());
        thread::spawn(move || codex(input, output))
    } else {
        drop(child.stdin.take());
        thread::spawn(move || claude(kind, output))
    };
    let start = Instant::now();
    while !worker.is_finished() && start.elapsed() < timeout {
        thread::sleep(Duration::from_millis(20));
    }
    let result = worker
        .is_finished()
        .then(|| worker.join().unwrap_or(Err(TRY_LATER)));
    if let Some(input) = &probe {
        input.0.lock().unwrap().take();
    }
    let grace = if probe.is_some() {
        // Codex exits on its own once stdin closes. A busy machine can make that slow.
        start.elapsed() + Duration::from_secs(10)
    } else {
        (start.elapsed() + Duration::from_secs(1)).min(timeout)
    };
    while start.elapsed() < grace {
        if let Ok(Some(status)) = child.try_wait() {
            let reply = result.ok_or(TRY_LATER)??;
            return if status.success() || matches!(kind, Check::Codex) {
                Ok(reply)
            } else {
                Err(TRY_LATER)
            };
        }
        thread::sleep(Duration::from_millis(20));
    }
    // Only our own check is stopped here. Left alone, it could renew a login that has since moved.
    #[cfg(unix)]
    // SAFETY: the unreaped child leads its own process group.
    unsafe {
        libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
    }
    #[cfg(windows)]
    let _ = crate::core::platform::hidden_command("taskkill")
        .args(["/PID", &child.id().to_string(), "/T", "/F"])
        .output();
    let _ = child.kill();
    let _ = child.wait();
    match kind {
        Check::Codex => result.unwrap_or(Err(TRY_LATER)),
        _ => Err(TRY_LATER),
    }
}
