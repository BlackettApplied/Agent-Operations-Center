//! Machine-local account switching. A checked-out slot has no login.
mod auto;
mod cli;
mod files;
mod keychain;
mod locks;
mod login;
mod switch;
mod worker;
pub(crate) use worker::{Limit, Worker};
#[cfg(test)]
mod tests;

use aoc_protocol::wire::{AccountAutomation, AccountSwitch, SwitchDeferred, SwitchReason};
pub(crate) use auto::codex_switched_at;
use auto::Control;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use clap::Subcommand;
use serde::{Deserialize, Serialize};

use super::quota::{
    self,
    collector::{homes, providers, Provider as Collector},
};
use crate::outbox::{
    api::default_data_dir,
    time::{now_ms, rfc3339_to_ms},
};
use login::{Home, Identity, Login, Storage};
use switch::Generation;
pub(crate) use switch::CODEX_JOURNAL;

// Only providers with machine-local switching have slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Claude,
    Codex,
}

impl Provider {
    fn collector(self) -> Collector {
        match self {
            Self::Claude => Collector::Claude,
            Self::Codex => Collector::Codex,
        }
    }

    fn name(self) -> &'static str {
        self.collector().name()
    }
}

type Result<T> = std::result::Result<T, &'static str>;
const CHANGED: &str = "The login changed. Check the provider account before retrying.";
const SIGN_IN: &str = "Could not verify the login. Sign in again with aoc accounts add.";
const SIGNED_OUT: &str = "This account is signed out. Run aoc accounts add.";
const TRY_LATER: &str = "Could not confirm the login. Try again later.";
const BUSY: &str = "Another accounts command is running.";
const INDEX: &str = "index.json";
const STAGE: &str = "stage.json";

#[derive(Debug, Subcommand)]
pub enum Accounts {
    /// Record the current login or sign in privately
    Add {
        provider: Provider,
        /// Use a device code for Codex sign-in
        #[arg(long)]
        device_auth: bool,
    },
    /// Show local logins
    List,
    /// Switch by label or slot and pause that provider's automation
    Use { account: String },
    /// Control automatic switching for Claude and Codex on this machine
    Auto {
        action: Auto,
        /// Omit to apply to both providers. On enables each with two usable logins.
        provider: Option<Provider>,
    },
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum Auto {
    On,
    Off,
    Status,
}

#[derive(Clone, Serialize, Deserialize)]
struct Slot {
    provider: Provider,
    number: u32,
    id: String,
    label: String,
    checked_out: bool,
    expires: Option<String>,
    needs_sign_in: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retry: Option<auto::Retry>,
    // Retry a parked replacement only against the login it was meant to replace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    replaces_live: Option<Generation>,
}

impl Slot {
    fn name(&self) -> String {
        format!("{}-{}", self.provider.name(), self.number)
    }

    fn needs_login(&self, who: &Identity) -> bool {
        self.needs_sign_in
            || self
                .expires
                .as_deref()
                .and_then(rfc3339_to_ms)
                .map_or_else(|| who.expired(), |at| at <= now_ms())
    }

    fn replaces(&self, login: &Login) -> bool {
        self.replaces_live
            .as_ref()
            .is_some_and(|g| *g == Generation::of(login))
    }

    fn new(provider: Provider, number: u32, who: Identity, checked_out: bool) -> Self {
        Self {
            provider,
            number,
            id: who.id,
            label: who.label,
            expires: who.expires,
            checked_out,
            needs_sign_in: false,
            retry: None,
            replaces_live: None,
        }
    }
}

struct AccountsDb<'a> {
    root: PathBuf,
    claude: Home,
    codex: Home,
    storage: Storage<'a>,
    cli: &'a dyn cli::Cli,
    slots: Vec<Slot>,
}

fn resolve(path: PathBuf) -> Result<PathBuf> {
    use std::path::Component;
    let mut result = PathBuf::new();
    for part in std::path::absolute(path)
        .map_err(|_| "Invalid account folder.")?
        .components()
    {
        match part {
            Component::CurDir => (),
            Component::ParentDir => {
                result.pop();
            }
            _ => result.push(part),
        }
    }
    Ok(result)
}

impl Accounts {
    pub fn execute(self) -> std::result::Result<(), String> {
        with_db(&default_data_dir(), None, |db| match self {
            Self::Add {
                provider,
                device_auth,
            } => db.add(provider, device_auth, offer),
            Self::List => {
                print!("{}", db.list());
                Ok(())
            }
            Self::Use { account } => db.select(&account).and_then(|i| db.switch(i)),
            Self::Auto { action, provider } => db.auto(action, provider, now_ms()),
        })
        .map_err(String::from)
    }
}

fn machine_lock(home: &Path) -> Result<fs::File> {
    homes::try_account(home, "aoc-accounts")
        .map_err(|_| "Cannot lock accounts.")?
        .ok_or(BUSY)
}

fn with_db<T>(
    data: &Path,
    background: Option<Provider>,
    run: impl FnOnce(&mut AccountsDb<'_>) -> Result<T>,
) -> Result<T> {
    let home = quota::home_dir()
        .filter(|p| p.is_absolute())
        .ok_or("Cannot find your home folder.")?;
    let (config, dir) = quota::claude_paths().ok_or("Cannot find Claude's folder.")?;
    let codex = quota::codex_home_dir().ok_or("Cannot find Codex's folder.")?;
    let root = resolve(data.into())?.join("logins");
    let _machine = machine_lock(&home)?;
    if background.is_some() {
        homes::directory(&root).map_err(|_| "Cannot secure the login folder.")?;
    } else {
        files::directory(&root)?;
    }
    let _lock = homes::try_account(&root, "accounts")
        .map_err(|_| "Cannot lock logins.")?
        .ok_or(BUSY)?;
    let mut db = AccountsDb {
        root,
        claude: Home {
            dir: resolve(dir)?,
            config: Some(resolve(config)?),
        },
        codex: Home::parked(resolve(codex)?, Provider::Codex),
        storage: Storage {
            #[cfg(target_os = "macos")]
            keys: Some(&keychain::Login::default()),
            #[cfg(not(target_os = "macos"))]
            keys: None,
            rename: files::rename,
        },
        cli: &cli::Native { home: &home },
        slots: vec![],
    };
    db.open_for(background)?;
    run(&mut db)
}

fn offer(question: &str) -> Result<bool> {
    cli::terminal()?;
    print!("{question} [Y/n] ");
    io::stdout()
        .flush()
        .map_err(|_| "Cannot open the terminal.")?;
    let mut reply = String::new();
    if io::stdin()
        .read_line(&mut reply)
        .map_err(|_| "No answer.")?
        == 0
    {
        return Err("No answer.");
    }
    match reply.trim().to_ascii_lowercase().as_str() {
        "" | "y" | "yes" => Ok(true),
        "n" | "no" => Ok(false),
        _ => Err("Please answer yes or no."),
    }
}

#[derive(Serialize, Deserialize)]
struct Stage {
    provider: Provider,
    number: u32,
    replaces: Option<u32>,
}

impl AccountsDb<'_> {
    #[cfg(test)]
    fn open(&mut self) -> Result<()> {
        self.open_for(None)
    }

    fn open_for(&mut self, only: Option<Provider>) -> Result<()> {
        for home in [&self.claude, &self.codex] {
            if home.dir.starts_with(&self.root) || self.root.starts_with(&home.dir) {
                return Err("Keep provider homes separate from the logins folder.");
            }
        }
        self.slots = files::json(&self.root.join(INDEX))?.unwrap_or_default();
        for (i, slot) in self.slots.iter().enumerate() {
            if self.slots[..i].iter().any(|s| {
                s.provider == slot.provider
                    && (s.number == slot.number
                        || s.id == slot.id
                        || (s.checked_out && slot.checked_out))
            }) || slot.label.chars().any(char::is_control)
                || slot.id.len() != 16
                || !slot.id.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return Err("Conflicting account slots. Check the local index.");
            }
            if only.is_some_and(|p| p != slot.provider) {
                continue;
            }
            let dir = self.parked(slot).dir;
            if !dir.is_dir() {
                files::directory(&dir)?;
            } else {
                homes::directory(&dir).map_err(|_| "Cannot secure the login folder.")?;
            }
        }
        self.recover(only)?;
        self.clear_stage(only)
    }

    fn save(&self) -> Result<()> {
        files::save(&self.root.join(INDEX), &self.slots)
    }

    fn live(&self, provider: Provider) -> &Home {
        match provider {
            Provider::Claude => &self.claude,
            Provider::Codex => &self.codex,
        }
    }

    fn parked(&self, slot: &Slot) -> Home {
        Home::parked(self.root.join(slot.name()), slot.provider)
    }

    fn select(&self, input: &str) -> Result<usize> {
        let key = input.trim().to_lowercase();
        if let Some(i) = self.slots.iter().position(|s| s.name() == key) {
            return Ok(i);
        }
        for exact in [true, false] {
            let mut found = self.slots.iter().enumerate().filter(|(_, s)| {
                let label = s.label.to_lowercase();
                if exact {
                    label == key
                } else {
                    !key.is_empty() && label.contains(&key)
                }
            });
            if let Some((i, _)) = found.next() {
                let names: Vec<_> = std::iter::once(self.slots[i].name())
                    .chain(found.map(|(_, s)| s.name()))
                    .collect();
                if names.len() > 1 {
                    eprintln!("Matching slots: {}", names.join(", "));
                    return Err("Several accounts match. Use the slot name.");
                }
                return Ok(i);
            }
        }
        Err("Unknown account. Run aoc accounts list.")
    }

    fn parked_identity(&self, slot: &Slot) -> Result<Option<Identity>> {
        let who = self
            .storage
            .load(&self.parked(slot))?
            .identity(slot.provider)?;
        if who.as_ref().is_some_and(|w| w.id != slot.id) {
            return Err(CHANGED);
        }
        Ok(who)
    }

    fn check_slot(&self, slot: &Slot, live: Option<&Home>) -> Result<(Login, Identity)> {
        let parked = self.parked(slot);
        let status = self.cli.check(slot.provider, &parked.dir, live)?;
        // The provider may have rotated the login during the check.
        let login = self.storage.load(live.unwrap_or(&parked))?;
        let who = login.verified(slot.provider, &status)?;
        if who.id != slot.id {
            return Err(CHANGED);
        }
        Ok((login, who))
    }

    fn list(&self) -> String {
        use std::fmt::Write;
        let mut out = self.auto_status(None);
        out.push_str("Slot\tProvider\tAccount\tState\tLogin expires\n");
        for p in [Provider::Claude, Provider::Codex] {
            let slots = || self.slots.iter().filter(|s| s.provider == p);
            if slots().next().is_none() {
                continue;
            }
            let login = self.storage.load(self.live(p));
            let pending = login
                .as_ref()
                .ok()
                .and_then(|l| slots().find(|s| s.replaces(l)));
            let live = login.and_then(|l| l.identity(p));
            let current = live.as_ref().ok().and_then(Option::as_ref);
            let changed = current.map(|c| &c.id) != slots().find(|s| s.checked_out).map(|s| &s.id);
            if let Err(error) = live.as_ref() {
                let _ = writeln!(out, "{} login unavailable. {error}", p.name());
            } else if let Some(s) = pending {
                let _ = writeln!(
                    out,
                    "To finish replacing the login, run aoc accounts use {}.",
                    s.name()
                );
            } else if changed {
                let provider = p.name();
                if let Some(who) = current {
                    let _ = writeln!(out, "{provider} changed by hand ({}). Run aoc accounts add {provider} to record it.", who.label);
                } else {
                    let _ = writeln!(
                        out,
                        "{provider} signed out. Run aoc accounts add {provider}."
                    );
                }
            }
            for slot in slots() {
                let replacing = pending.is_some_and(|s| s.id == slot.id);
                let active = current.filter(|c| !replacing && c.id == slot.id);
                let parked = if active.is_none() {
                    self.parked_identity(slot)
                } else {
                    Ok(None)
                };
                let who = active.or_else(|| parked.as_ref().ok()?.as_ref());
                let state = if active.is_some() && changed {
                    "in use (changed by hand)"
                } else if parked.is_err() || (live.is_err() && slot.checked_out) {
                    "unreadable"
                } else if who.is_none_or(|w| slot.needs_login(w)) {
                    "needs sign-in"
                } else if replacing {
                    "replacement parked"
                } else if active.is_some() {
                    "in use"
                } else {
                    "parked"
                };
                let stored = if active.is_some() && changed {
                    None
                } else {
                    slot.expires.as_deref()
                };
                let expires = stored.or_else(|| who?.expires.as_deref()).unwrap_or("-");
                let _ = writeln!(
                    out,
                    "{}\t{}\t{}\t{state}\t{expires}",
                    slot.name(),
                    p.name(),
                    slot.label
                );
            }
        }
        out
    }

    fn displace(&mut self, provider: Provider, id: &str) -> Result<()> {
        if let Some(i) = self
            .slots
            .iter()
            .position(|s| s.provider == provider && s.checked_out && s.id != id)
        {
            let missing = self.parked_identity(&self.slots[i])?.is_none();
            self.slots[i].checked_out = false;
            self.slots[i].needs_sign_in = missing;
        }
        Ok(())
    }

    fn available(&self, provider: Provider) -> Result<(u32, Home)> {
        let name = homes::available(&self.root, provider.name())
            .map_err(|_| "Cannot allocate a login folder.")?;
        let number = name
            .split_once('-')
            .and_then(|(_, n)| n.parse().ok())
            .ok_or("Too many logins.")?;
        let home = Home::parked(self.root.join(name), provider);
        if self.storage.load(&home)? != Login::default() {
            return Err("An unrecorded login already occupies this folder.");
        }
        files::directory(&home.dir)?;
        if locks::open(&home.dir).is_ok_and(|f| locks::same(&f, &self.live(provider).dir)) {
            return Err("Keep the provider home separate from the sign-in folder.");
        }
        Ok((number, home))
    }

    fn add(
        &mut self,
        provider: Provider,
        device: bool,
        mut ask: impl FnMut(&str) -> Result<bool>,
    ) -> Result<()> {
        if provider == Provider::Claude && device {
            return Err("--device-auth is for Codex only.");
        }
        let live = self.live(provider).clone();
        let before = self.storage.load(&live)?;
        let current = before.identity(provider)?;
        if let Some(who) = current.as_ref() {
            let known = self
                .slots
                .iter()
                .find(|s| s.provider == provider && s.id == who.id);
            if known.is_none_or(|s| !s.checked_out && !s.replaces(&before))
                && ask(&format!("Record {} as the current login?", who.label))?
            {
                let displaced = self
                    .slots
                    .iter()
                    .position(|s| s.provider == provider && s.checked_out && s.id != who.id);
                self.record(provider, who.clone(), &before)?;
                if let Some(i) = displaced.filter(|&i| self.slots[i].needs_sign_in) {
                    println!(
                        "{} lost its login. Run aoc accounts add {} to sign it in again.",
                        self.slots[i].label,
                        provider.name()
                    );
                }
                if !ask("Sign in to another account now?")? {
                    return Ok(());
                }
            }
        }
        let saved = self
            .slots
            .iter()
            .filter(|s| {
                s.provider == provider
                    && !s.needs_sign_in
                    && (if s.checked_out {
                        current
                            .as_ref()
                            .is_some_and(|c| c.id == s.id && !s.needs_login(c))
                    } else {
                        self.parked_identity(s)
                            .ok()
                            .flatten()
                            .is_some_and(|w| !s.needs_login(&w))
                    })
            })
            .map(|s| s.label.as_str())
            .collect::<Vec<_>>();
        println!(
            "Saved here for {}: {}.",
            provider.name(),
            if saved.is_empty() {
                "none".into()
            } else {
                saved.join(", ")
            }
        );
        println!("Choose the account in your browser. Its login will be saved privately.");
        // The staging path is final. Renaming it would orphan a Keychain entry.
        let (number, stage) = self.available(provider)?;
        let mut marker = Stage {
            provider,
            number,
            replaces: None,
        };
        files::save(&self.root.join(STAGE), &marker)?;
        let result = self
            .cli
            .login(provider, &stage.dir, device)
            .and_then(|_| self.promote(&mut marker, &stage, &before, current));
        self.clear_stage(None)?;
        result
    }

    fn promote(
        &mut self,
        marker: &mut Stage,
        stage: &Home,
        before: &Login,
        current: Option<Identity>,
    ) -> Result<()> {
        let p = marker.provider;
        let status = self.cli.check(p, &stage.dir, None);
        let fresh = self.storage.load(stage)?;
        let who = match &status {
            Ok(reply) => fresh.verified(p, reply)?,
            Err(e) if *e == TRY_LATER => {
                fresh.identity(p)?.filter(|w| !w.expired()).ok_or(SIGN_IN)?
            }
            Err(error) => return Err(error),
        };
        let live = self.live(p);
        if self.storage.load(live)? != *before {
            return Err(CHANGED);
        }
        let same_live = current.as_ref().is_some_and(|c| c.id == who.id);
        let found = self
            .slots
            .iter()
            .position(|s| s.provider == p && s.id == who.id);
        let mut slot = Slot::new(p, marker.number, who, false);
        if let Some(i) = found {
            let old = &self.slots[i];
            let replace_live = old.checked_out && same_live;
            let pending = old.replaces(before);
            if same_live && !replace_live && !pending {
                return Err("Record the hand-changed login with aoc accounts add first.");
            }
            let held = if replace_live {
                current
            } else {
                self.parked_identity(old)?
            };
            let why = if old.needs_sign_in {
                "was marked signed out"
            } else if held.is_none() {
                "was missing"
            } else if held.as_ref().is_some_and(|w| old.needs_login(w)) {
                "expired"
            } else {
                match self.check_slot(old, replace_live.then_some(live)) {
                    Ok(_) => {
                        println!("Already signed in as {}. Kept the previous login.", old.label);
                        return Ok(());
                    }
                    Err(SIGNED_OUT) => "was refused by the provider",
                    Err(CHANGED) => return Err(CHANGED),
                    Err(_) => return Err("Could not verify the previous login. Kept it and discarded the new sign-in. Try again later."),
                }
            };
            println!("Replacing the login for {} because it {why}.", old.label);
            if replace_live || pending {
                slot.replaces_live = Some(Generation::of(before));
            }
            marker.replaces = Some(old.number);
            files::save(&self.root.join(STAGE), marker)?;
            self.slots[i] = slot;
        } else {
            if let Err(error) = status {
                return Err(error);
            }
            if same_live {
                return Err("Record the current login with aoc accounts add first.");
            }
            self.slots.push(slot);
        }
        self.save()?;
        let i = found.unwrap_or(self.slots.len() - 1);
        let name = self.slots[i].name();
        if status.is_err() {
            println!("Saved the new login in {name}. Try aoc accounts use {name} later.");
        } else if self.slots[i].replaces_live.is_some() {
            if let Err(error) = self.install(i, before, &fresh, None, |_| ()) {
                eprintln!("Saved the new login in {name}. Run aoc accounts list before retrying.");
                return Err(error);
            }
        } else {
            println!("Added {name}.");
        }
        Ok(())
    }

    // Only the durable index can authorize discarding the previous folder.
    fn clear_stage(&self, only: Option<Provider>) -> Result<()> {
        let path = self.root.join(STAGE);
        let Some(stage) = files::json::<Stage>(&path)? else {
            return Ok(());
        };
        if only.is_some_and(|p| p != stage.provider) {
            return Ok(());
        }
        let slots: Vec<Slot> = files::json(&self.root.join(INDEX))?.unwrap_or_default();
        for n in [Some(stage.number), stage.replaces].into_iter().flatten() {
            if slots
                .iter()
                .any(|s| s.provider == stage.provider && s.number == n)
            {
                continue;
            }
            let dir = self.root.join(format!("{}-{n}", stage.provider.name()));
            let home = Home::parked(dir, stage.provider);
            if stage.provider == Provider::Claude {
                if let Some(keys) = self.storage.keys {
                    let service = keychain::service(&home)?;
                    if keys.read(&service)?.is_some() {
                        keys.write(&service, None)?;
                    }
                }
            }
            if home.dir.try_exists().map_err(|_| SIGN_IN)? {
                fs::remove_dir_all(home.dir)
                    .map_err(|_| "Could not clear the sign-in folder. Retry later.")?;
            }
        }
        files::remove(&path)
    }
}
