//! Linux quota-only observer. One provider-owned home per login. The only
//! persisted AOC data in a home is the last public reading and login status.
pub(in crate::core) mod homes;
mod policy;
pub(in crate::core) mod providers;
use homes::{lock, recover, scan, try_account};
pub(crate) use policy::acknowledged;
pub(super) use policy::Policy;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use aoc_protocol::{wire::QuotaReading, ObserverRole};
use clap::{Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};

use super::{
    read_capped, PassAborted, QuotaGate, QuotaPass, BACKOFF, GATE, MAX_SMALL, NEVER_STOP, REFRESH,
};
use crate::core::{identity, run_as, RunArgs};
use crate::outbox::api::default_data_dir;

// Let an in-flight grant rotation and its session cleanup finish before
// normal process shutdown tears down the worker thread.
static RENEWAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
const MAX_ACCOUNTS: usize = 64;
const PAUSED: &str = "waiting for collector approval and an enabled server quota policy";
const STATE: &str = ".aoc-account.json";

#[derive(Debug, Subcommand)]
pub enum Collect {
    /// Enroll and report quota from the folders under AOC_DATA_DIR/accounts
    Run(RunArgs),
    /// Sign in to an additional account
    Add { provider: Provider },
    /// Renew a sign-in for the same account
    Reauth { folder: String },
    /// List the logins and their last known status
    List,
    /// Delete one local login
    Remove { folder: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Claude,
    Codex,
    Grok,
}

impl Provider {
    pub(in crate::core) fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Grok => "grok",
        }
    }
}

#[derive(Debug, Clone)]
struct Folder {
    name: String,
    provider: Provider,
    path: PathBuf,
}

#[derive(Default, Serialize, Deserialize)]
struct Account {
    last: Option<QuotaReading>,
    status_at: i64,
    expires: Option<String>,
    logged_out: bool,
}

impl Account {
    fn load(path: &Path) -> io::Result<Self> {
        let state = path.join(STATE);
        if !state.try_exists()? {
            // Imported CLI homes have no observer state until the first pass.
            return Ok(Self::default());
        }
        let bytes = read_capped(&state, MAX_SMALL)
            .ok_or_else(|| io::Error::other("unreadable account state"))?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    fn save(&self, path: &Path) -> io::Result<()> {
        homes::save(path, STATE, &serde_json::to_vec(self)?)
    }

    fn accept(&mut self, reading: QuotaReading) {
        // Pin the identity through sign-out and restarts. Only a verified reauth
        // may replace the login, and it must yield the same opaque account key.
        if self
            .last
            .as_ref()
            .is_some_and(|r| r.account != reading.account)
        {
            self.logged_out = true;
        } else {
            self.last = Some(reading);
        }
    }

    fn reading(&self) -> Option<QuotaReading> {
        let mut r = self.last.clone()?;
        r.login_expires_at = self.expires.clone();
        r.signed_out = self.logged_out;
        if r.signed_out {
            r.used_pct = None;
            r.limits = None;
            r.extra_usage = None;
            r.observed_at = None;
            r.resets_at = None;
            r.source = "none".into();
        }
        Some(r)
    }

    fn refresh(
        &mut self,
        folder: &Folder,
        claude: &mut providers::Claude,
        grok: &mut super::grok::Live,
        gate: &QuotaGate,
    ) -> Result<bool, PassAborted> {
        gate.ensure_enabled()?;
        let limited = match folder.provider {
            Provider::Claude => claude.read(gate, &folder.path, self)?,
            Provider::Codex => providers::codex(gate, &folder.path, self)?,
            Provider::Grok => {
                let path = &folder.path;
                if !path.join("auth.json").is_file() {
                    self.logged_out = true;
                } else if super::now_ms().saturating_sub(self.status_at)
                    >= super::grok::INTERVAL.as_millis() as i64
                {
                    let r = grok.read(gate, path, || Some(Provider::Grok.command(path)))?;
                    if grok.signed_out {
                        self.logged_out = true;
                    } else if let Some(r) = r {
                        self.logged_out = false;
                        self.status_at = r
                            .observed_at
                            .as_deref()
                            .and_then(crate::outbox::time::rfc3339_to_ms)
                            .unwrap_or_default();
                        self.accept(r);
                    }
                }
                false
            }
        };
        gate.ensure_enabled()?;
        self.save(&folder.path).map_err(|_| {
            tracing::warn!(folder = %folder.name, "could not save collector account status");
            PassAborted
        })?;
        Ok(limited)
    }
}

pub(crate) fn snapshot_readings() -> (Vec<QuotaReading>, Option<bool>) {
    GATE.completed_pass()
        .map(|pass| (pass.readings, pass.complete.then_some(true)))
        .unwrap_or_default()
}

pub(crate) fn set_enabled(data_dir: &Path, registration: Option<&str>) {
    let saved = Policy::attach(&GATE, data_dir)
        .and_then(|p| p.publish(registration).map_err(|e| e.to_string()));
    if saved.is_err() {
        tracing::warn!("could not update collector quota policy");
    }
    GATE.set_enabled(registration.is_some() && saved.is_ok(), || {
        let root = data_dir.join("accounts");
        let grok_root = root.clone();
        let mut grok = Worker { grok_only: true, ..Worker::default() };
        GATE.spawn_grok(move || grok.pass(&grok_root, &GATE));
        std::thread::spawn(move || {
            let mut worker = Worker::default();
            while let Some(generation) = GATE.wait_until_enabled(&NEVER_STOP) {
                let start = Instant::now();
                GATE.poll_scan(|| worker.pass(&root, &GATE));
                // Staggering and requests are part of the minute, not added to it.
                GATE.wait_refresh(
                    generation,
                    REFRESH.saturating_sub(start.elapsed()),
                    &NEVER_STOP,
                );
            }
        });
    });
}

#[derive(Default)]
struct Worker {
    grok_only: bool,
    claude: HashMap<PathBuf, providers::Claude>,
    grok: HashMap<PathBuf, super::grok::Live>,
    /// Per account: one account's rate limit must not silence the others.
    quiet_until: HashMap<PathBuf, Instant>,
    /// Tests: never start provider commands; reuse each account's last answer.
    #[cfg(test)]
    offline: bool,
}

impl Worker {
    fn quiet(&self, path: &Path) -> bool {
        #[cfg(test)]
        if self.offline {
            return true;
        }
        self.quiet_until
            .get(path)
            .is_some_and(|until| Instant::now() < *until)
    }

    fn pass(&mut self, root: &Path, gate: &QuotaGate) -> Result<QuotaPass, PassAborted> {
        gate.ensure_enabled()?;
        let start = Instant::now();
        let mut folders = inventory(root).map_err(|_| {
            tracing::warn!("could not secure or scan collector account folders");
            PassAborted
        })?;
        let count = folders.len();
        folders.retain(|f| !f.name.starts_with(".previous-"));
        let mut complete = count == folders.len() && count <= MAX_ACCOUNTS;
        folders.truncate(MAX_ACCOUNTS);
        folders.retain(|f| (f.provider == Provider::Grok) == self.grok_only);
        self.grok.retain(|path, _| folders.iter().any(|f| f.path == *path));
        self.claude
            .retain(|path, _| folders.iter().any(|f| f.path == *path));
        let now = Instant::now();
        self.quiet_until.retain(|_, until| *until > now);
        let mut readings = Vec::new();
        for (i, folder) in folders.iter().enumerate() {
            let due = REFRESH * i as u32 / folders.len() as u32;
            gate.sleep_while_enabled(due.saturating_sub(start.elapsed()))?;
            let Some(_guard) = try_account(root, &folder.name).map_err(|_| PassAborted)? else {
                // A login in progress does not stall the other accounts.
                complete = false;
                continue;
            };
            gate.ensure_enabled()?;
            if homes::secure_home(&folder.path).is_err() {
                complete = false;
                continue;
            }
            let Ok(mut account) = Account::load(&folder.path) else {
                tracing::warn!(folder = %folder.name, "could not read collector account state");
                complete = false;
                continue;
            };
            folder
                .provider
                .configure(&folder.path)
                .map_err(|_| PassAborted)?;
            if !self.quiet(&folder.path) {
                let cache = self.claude.entry(folder.path.clone()).or_default();
                let grok = self.grok.entry(folder.path.clone()).or_default();
                if account.refresh(folder, cache, grok, gate)? {
                    self.quiet_until
                        .insert(folder.path.clone(), Instant::now() + BACKOFF);
                }
            }
            match account.reading() {
                Some(r) => readings.push(r),
                None => complete = false,
            }
        }
        Ok(QuotaPass { readings, complete })
    }
}

fn inventory(root: &Path) -> io::Result<Vec<Folder>> {
    let _guard = lock(root)?;
    recover(root)?;
    scan(root)
}

fn prepare(dir: &Path) -> io::Result<PathBuf> {
    homes::directory(dir)?;
    let dir = dir.canonicalize()?;
    homes::directory(&dir.join("accounts"))?;
    Ok(dir)
}

impl Collect {
    pub fn execute(self) -> Result<(), String> {
        if !cfg!(target_os = "linux") {
            return Err("the account collector runs on Linux only".into());
        }
        let data = match &self {
            Self::Run(args) => args.data_dir.clone().unwrap_or_else(default_data_dir),
            _ => default_data_dir(),
        };
        let dir = prepare(&data).map_err(|e| e.to_string())?;
        let root = dir.join("accounts");
        let folders = inventory(&root).map_err(|e| e.to_string())?;
        match self {
            Self::Run(mut args) => {
                args.data_dir = Some(dir);
                let result = run_as(args, ObserverRole::Collector);
                GATE.set_enabled(false, || {});
                drop(RENEWAL.lock());
                result
            }
            Self::List => {
                println!("Folder\tProvider\tAccount\tPlan\tLogin expires\tState");
                for f in folders {
                    let provider = match f.provider {
                        Provider::Claude => "Claude Code",
                        Provider::Codex => "Codex",
                        Provider::Grok => "Grok",
                    };
                    if let Some(active) = f.name.strip_prefix(".previous-") {
                        println!("Conflicting logins: {} and {active}. Inspect both before removing either.", f.name);
                    }
                    let Ok(account) = Account::load(&f.path) else {
                        println!("{}\t{}\t-\t-\t-\tunreadable", f.name, provider);
                        continue;
                    };
                    let r = account.last.as_ref();
                    let label = r
                        .map(|r| r.label.as_deref().unwrap_or(&r.account))
                        .unwrap_or("-");
                    let plan = r.and_then(|r| r.plan.as_deref()).unwrap_or("-");
                    let state = if account.logged_out {
                        "signed out"
                    } else if r.is_none() {
                        "pending"
                    } else {
                        "signed in"
                    };
                    println!(
                        "{}\t{}\t{}\t{}\t{}\t{}",
                        f.name,
                        provider,
                        label,
                        plan,
                        account.expires.as_deref().unwrap_or("-"),
                        state
                    );
                }
                Ok(())
            }
            Self::Remove { folder } => {
                let _guard = lock(&root).map_err(|e| e.to_string())?;
                let f = folders
                    .iter()
                    .find(|f| f.name == folder)
                    .ok_or("unknown account folder")?;
                let _account =
                    account_lock(&root, folder.strip_prefix(".previous-").unwrap_or(&folder))?;
                fs::remove_dir_all(&f.path).map_err(|e| e.to_string())?;
                println!("Removed {folder}. Sign this session out in the provider's settings too.");
                Ok(())
            }
            Self::Add { provider } => interactive(&dir, &root, provider, None),
            Self::Reauth { folder } => {
                if folder.starts_with(".previous-")
                    || root.join(format!(".previous-{folder}")).exists()
                {
                    return Err("resolve the conflicting logins shown by collect list first".into());
                }
                let f = folders
                    .iter()
                    .find(|f| f.name == folder)
                    .ok_or("unknown account folder")?;
                interactive(&dir, &root, f.provider, Some(f))
            }
        }
    }
}

fn account_lock(root: &Path, name: &str) -> Result<File, String> {
    try_account(root, name)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("{name} is busy, try again shortly"))
}

fn interactive(
    dir: &Path,
    root: &Path,
    provider: Provider,
    target: Option<&Folder>,
) -> Result<(), String> {
    let gate = QuotaGate::new();
    Policy::attach(&gate, dir)?;
    gate.set_enabled(true, || {});
    gate.ensure_enabled().map_err(|_| PAUSED)?;
    let terminal = terminal()?;
    staged_login(root, provider, target, |folder, locks| {
        login(folder, &gate, terminal, locks)
    })
}

fn terminal() -> Result<File, String> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() || !io::stderr().is_terminal() {
        return Err("sign-in needs an interactive terminal (docker exec -it)".into());
    }
    File::options()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .map_err(|_| "could not open the controlling terminal".into())
}

fn login(
    folder: &Folder,
    gate: &QuotaGate,
    terminal: File,
    locks: &[&File],
) -> Result<QuotaReading, String> {
    folder
        .provider
        .configure(&folder.path)
        .map_err(|e| e.to_string())?;
    let mut cmd = providers::login_command(folder.provider, &folder.path, locks);
    match folder.provider {
        Provider::Claude => cmd.args(["auth", "login"]),
        Provider::Codex | Provider::Grok => cmd.args(["login", "--device-auth"]),
    };
    cmd.stdin(terminal.try_clone().map_err(|e| e.to_string())?)
        .stdout(terminal.try_clone().map_err(|e| e.to_string())?)
        .stderr(terminal);
    if !providers::wait_login(gate, cmd, Duration::from_secs(15 * 60)).map_err(|_| PAUSED)? {
        return Err("sign-in failed or timed out".into());
    }
    let mut account = Account::default();
    let mut claude = providers::Claude::default();
    let mut grok = super::grok::Live::default();
    account
        .refresh(folder, &mut claude, &mut grok, gate)
        .map_err(|_| PAUSED)?;
    if folder.provider == Provider::Claude && !claude.verified() {
        return Err("could not verify the signed-in Claude profile".into());
    }
    let r = account
        .reading()
        .filter(|r| !r.signed_out)
        .ok_or("could not verify sign-in")?;
    gate.ensure_enabled().map_err(|_| PAUSED)?;
    Ok(r)
}

fn known_key(folder: &Folder) -> Result<String, String> {
    Account::load(&folder.path)
        .ok()
        .and_then(|a| a.last)
        .map(|r| r.account)
        .ok_or_else(|| format!("waiting for the collector to identify {}", folder.name))
}

fn staged_login(
    root: &Path,
    provider: Provider,
    target: Option<&Folder>,
    sign_in: impl FnOnce(&Folder, &[&File]) -> Result<QuotaReading, String>,
) -> Result<(), String> {
    let (stage, stage_lock, target_lock, expected) = {
        let _guard = lock(root).map_err(|e| e.to_string())?;
        recover(root).map_err(|e| e.to_string())?;
        let folders = scan(root).map_err(|e| e.to_string())?;
        if target.is_none() && folders.len() >= MAX_ACCOUNTS {
            return Err(format!("the collector already has {MAX_ACCOUNTS} accounts"));
        }
        let target_lock = target.map(|f| account_lock(root, &f.name)).transpose()?;
        let expected = target.map(known_key).transpose()?;
        let name = homes::stage_name();
        let stage_lock = account_lock(root, &name)?;
        let stage = Folder {
            path: root.join(&name),
            name,
            provider,
        };
        homes::directory(&stage.path).map_err(|e| e.to_string())?;
        (stage, stage_lock, target_lock, expected)
    };
    // The user can spend minutes in the browser. Only the staging slot and
    // (for reauth) the old login are locked until verification finishes.
    let mut locks = vec![&stage_lock];
    locks.extend(target_lock.as_ref());
    let signed_in = sign_in(&stage, &locks);
    let _guard = lock(root).map_err(|e| e.to_string())?;
    let result = signed_in.and_then(|r| {
        recover(root).map_err(|e| e.to_string())?;
        let folders = scan(root).map_err(|e| e.to_string())?;
        if let Some(f) = target {
            if expected.as_deref() != Some(&r.account) {
                return Err("different account, keeping the previous login".into());
            }
            homes::swap(&stage.path, &f.path).map_err(|e| e.to_string())?;
            println!("Signed in {}", f.name);
        } else {
            if folders.len() >= MAX_ACCOUNTS {
                return Err(format!("the collector already has {MAX_ACCOUNTS} accounts"));
            }
            for f in folders.iter().filter(|f| f.provider == provider) {
                if known_key(f)? == r.account {
                    return Err("this account is already present".into());
                }
            }
            let name = homes::available(root, provider.name()).map_err(|e| e.to_string())?;
            fs::rename(&stage.path, root.join(&name)).map_err(|e| e.to_string())?;
            println!("Added {name}");
        }
        Ok(())
    });
    // After an exchange the staging path holds the previous home. An
    // interrupted cleanup is retried by the next inventory.
    homes::clear_stage(root, &stage.name)
        .map_err(|e| format!("could not clear staging folder: {e}"))?;
    result
}
