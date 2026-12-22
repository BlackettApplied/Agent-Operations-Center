use std::env;
use std::fs;
use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::{providers, Provider, Result, SIGN_IN};

pub(super) trait Cli {
    fn login(&self, provider: Provider, dir: &Path, device: bool) -> Result<()>;
    fn check(&self, provider: Provider, dir: &Path) -> Result<Value>;
}

pub(super) struct Native<'a> {
    pub home: &'a Path,
    #[cfg(unix)]
    pub lock: &'a fs::File,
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

impl Native<'_> {
    fn isolated(&self, program: &Path, provider: Provider, dir: &Path) -> Result<Command> {
        provider
            .configure(dir)
            .map_err(|_| "Cannot prepare the private sign-in folder.")?;
        let mut cmd = provider.with_env(Command::new(program), dir);
        cmd.current_dir(dir);
        #[cfg(windows)]
        {
            cmd.env("USERPROFILE", dir);
            for key in ["SystemRoot", "COMSPEC", "PATHEXT", "TEMP", "TMP"] {
                if let Some(value) = env::var_os(key) {
                    cmd.env(key, value);
                }
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::{io::AsRawFd, process::CommandExt};
            // As in the collector, a surviving child keeps recovery out of its home.
            let fd = self.lock.as_raw_fd();
            // SAFETY: only async-signal-safe calls between fork and exec.
            unsafe {
                cmd.pre_exec(move || {
                    if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        #[cfg(unix)]
        for key in ["USER", "LOGNAME"] {
            if let Some(value) = env::var_os(key) {
                cmd.env(key, value);
            }
        }
        #[cfg(target_os = "linux")]
        for key in [
            "DISPLAY",
            "WAYLAND_DISPLAY",
            "XDG_RUNTIME_DIR",
            "DBUS_SESSION_BUS_ADDRESS",
        ] {
            if let Some(value) = env::var_os(key) {
                cmd.env(key, value);
            }
        }
        if provider == Provider::Codex {
            cmd.args(["-c", "cli_auth_credentials_store=\"file\""]);
        }
        Ok(cmd)
    }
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

    fn check(&self, provider: Provider, dir: &Path) -> Result<Value> {
        self.verify(&find(self.home, provider)?, provider, dir)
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
        let mut cmd = self.isolated(program, provider, dir)?;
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

    pub(super) fn verify(&self, program: &Path, provider: Provider, dir: &Path) -> Result<Value> {
        let run = |args: &[&str], capture: bool| {
            let mut cmd = self.isolated(program, provider, dir)?;
            let mut child = cmd
                .args(args)
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .stdout(if capture {
                    Stdio::piped()
                } else {
                    Stdio::null()
                })
                .spawn()
                .map_err(|_| SIGN_IN)?;
            let start = Instant::now();
            loop {
                match child.try_wait() {
                    Ok(Some(status)) => {
                        if capture {
                            let output = child.wait_with_output().map_err(|_| SIGN_IN)?;
                            let reply: Value =
                                serde_json::from_slice(&output.stdout).map_err(|_| SIGN_IN)?;
                            if reply["loggedIn"] == false {
                                return Err(super::SIGNED_OUT);
                            }
                            if status.success() {
                                return Ok(reply);
                            }
                        } else if status.success() {
                            return Ok(Value::Null);
                        }
                        return Err(SIGN_IN);
                    }
                    Ok(None) if start.elapsed() < Duration::from_secs(60) => {
                        std::thread::sleep(Duration::from_millis(50))
                    }
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err("Could not check the sign-in. Try again.");
                    }
                }
            }
        };
        if provider == Provider::Codex {
            return run(&["login", "status"], false);
        }
        let before = providers::sessions(dir);
        let result = run(&["-p", "/usage"], false);
        for session in providers::sessions(dir).difference(&before) {
            let _ = fs::remove_file(session);
        }
        let status = run(&["auth", "status", "--json"], true)?;
        result?;
        Ok(status)
    }
}
