//! Manual, machine-local account switching. A checked-out slot has no login.
mod cli;
mod files;
mod keychain;
mod locks;
mod login;
mod switch;
#[cfg(test)]
mod tests;

use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;

use clap::Subcommand;
use serde::{Deserialize, Serialize};

use super::quota::{
    self,
    collector::{homes, providers, Provider},
};
use crate::outbox::{
    api::default_data_dir,
    time::{now_ms, rfc3339_to_ms},
};
use login::{Home, Identity, Login, Storage};

type Result<T> = std::result::Result<T, &'static str>;
const CHANGED: &str = "The login changed. Check the provider account before retrying.";
const SIGN_IN: &str = "Could not verify the login. Sign in again with aoc accounts add.";
const SIGNED_OUT: &str = "This account is signed out. Run aoc accounts add.";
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
    /// Switch to a label, a unique part of it, or a slot name
    Use { account: String },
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
}

impl Slot {
    fn name(&self) -> String {
        format!("{}-{}", self.provider.name(), self.number)
    }

    fn expired(&self) -> bool {
        self.expires
            .as_deref()
            .and_then(rfc3339_to_ms)
            .is_some_and(|at| at <= now_ms())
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

impl Accounts {
    pub fn execute(self) -> std::result::Result<(), String> {
        let home = quota::home_dir()
            .filter(|p| p.is_absolute())
            .ok_or("Cannot find your home folder.")?;
        let (config, dir) = quota::claude_paths().ok_or("Cannot find Claude's folder.")?;
        let codex = quota::codex_home_dir().ok_or("Cannot find Codex's folder.")?;
        let root = std::path::absolute(default_data_dir().join("logins"))
            .map_err(|_| "Invalid data folder.")?;
        let _machine = homes::try_account(&home, "aoc-accounts")
            .map_err(|_| "Cannot lock accounts.")?
            .ok_or(BUSY)?;
        files::directory(&root)?;
        let _lock = homes::try_account(&root, "accounts")
            .map_err(|_| "Cannot lock logins.")?
            .ok_or(BUSY)?;
        let mut db = AccountsDb {
            root,
            claude: Home {
                dir,
                config: Some(config),
            },
            codex: Home::parked(codex, Provider::Codex),
            storage: Storage {
                #[cfg(target_os = "macos")]
                keys: Some(&keychain::Login::default()),
                #[cfg(not(target_os = "macos"))]
                keys: None,
                rename: files::rename,
            },
            cli: &cli::Native {
                home: &home,
                #[cfg(unix)]
                lock: &_machine,
            },
            slots: vec![],
        };
        db.open()?;
        match self {
            Self::Add {
                provider,
                device_auth,
            } => db.add(provider, device_auth, offer),
            Self::List => db.list(),
            Self::Use { account } => db.select(&account).and_then(|i| db.switch(i)),
        }
        .map_err(String::from)
    }
}

fn offer(label: &str) -> Result<bool> {
    cli::terminal()?;
    print!("Record {label} as the current login? [Y/n] ");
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
    fn open(&mut self) -> Result<()> {
        let root = self
            .root
            .canonicalize()
            .map_err(|_| "Cannot open the logins folder.")?;
        for home in [&self.claude, &self.codex] {
            let dir = home.dir.canonicalize().unwrap_or_else(|_| home.dir.clone());
            if dir.starts_with(&root) || root.starts_with(&dir) || home.dir.starts_with(&self.root)
            {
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
            {
                return Err("Conflicting account slots. Check the local index.");
            }
            files::directory(&self.parked(slot).dir)?;
        }
        self.recover()?;
        self.clear_stage()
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
                if found.next().is_some() {
                    return Err("Several accounts match. Use the slot name.");
                }
                return Ok(i);
            }
        }
        Err("Unknown account. Run aoc accounts list.")
    }

    fn signed_in(&self, slot: &Slot) -> Result<bool> {
        let parked = self.parked(slot);
        let home = if slot.checked_out {
            self.live(slot.provider)
        } else {
            &parked
        };
        let login = self.storage.load(home)?;
        let Some(who) = login.identity(slot.provider)? else {
            return Ok(false);
        };
        if who.id != slot.id {
            return Err(CHANGED);
        }
        Ok(!slot.needs_sign_in && !slot.expired())
    }

    fn list(&self) -> Result<()> {
        println!("Slot\tProvider\tAccount\tState\tLogin expires");
        for slot in &self.slots {
            let state = if !self.signed_in(slot)? {
                "needs sign-in"
            } else if slot.checked_out {
                "in use"
            } else {
                "parked"
            };
            println!(
                "{}\t{}\t{}\t{}\t{}",
                slot.name(),
                slot.provider.name(),
                slot.label,
                state,
                slot.expires.as_deref().unwrap_or("-")
            );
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
        if self.live(provider).dir.canonicalize().ok() == home.dir.canonicalize().ok() {
            return Err("Keep the provider home separate from the sign-in folder.");
        }
        Ok((number, home))
    }

    fn add(
        &mut self,
        provider: Provider,
        device: bool,
        ask: impl FnOnce(&str) -> Result<bool>,
    ) -> Result<()> {
        if provider == Provider::Claude && device {
            return Err("--device-auth is for Codex only.");
        }
        let live = self.live(provider).clone();
        let before = self.storage.load(&live)?;
        let current = before.identity(provider)?;
        if let Some(who) = current.as_ref() {
            if !self
                .slots
                .iter()
                .any(|s| s.provider == provider && s.id == who.id)
                && ask(&who.label)?
            {
                let (number, _) = self.available(provider)?;
                if self.storage.load(&live)? != before {
                    return Err(CHANGED);
                }
                for slot in self
                    .slots
                    .iter_mut()
                    .filter(|s| s.provider == provider && s.checked_out)
                {
                    slot.checked_out = false;
                    slot.needs_sign_in = true;
                }
                let slot = Slot::new(provider, number, who.clone(), true);
                let name = slot.name();
                self.slots.push(slot);
                self.save()?;
                println!("Recorded {name} in use.");
                return Ok(());
            }
        }
        // The staging path is final. Renaming it would orphan a Keychain entry.
        let (number, stage) = self.available(provider)?;
        let mut marker = Stage {
            provider,
            number,
            replaces: None,
        };
        files::save(&self.root.join(STAGE), &marker)?;
        let result = (|| {
            self.cli.login(provider, &stage.dir, device)?;
            let status = self.cli.check(provider, &stage.dir)?;
            let who = self.storage.load(&stage)?.verified(provider, &status)?;
            if self.storage.load(&live)? != before {
                return Err(CHANGED);
            }
            if current.as_ref().is_some_and(|c| c.id == who.id) {
                println!("Already signed in as {}.", who.label);
                return Ok(());
            }
            let slot = Slot::new(provider, number, who, false);
            let name = slot.name();
            if let Some(i) = self
                .slots
                .iter()
                .position(|s| s.provider == provider && s.id == slot.id)
            {
                let old = &self.slots[i];
                if self.signed_in(old)? {
                    let held = self.parked(old);
                    if provider != Provider::Claude
                        || old.checked_out
                        || self.cli.check(provider, &held.dir) != Err(SIGNED_OUT)
                    {
                        println!("Already signed in as {}.", old.label);
                        return Ok(());
                    }
                }
                marker.replaces = Some(old.number);
                files::save(&self.root.join(STAGE), &marker)?;
                self.slots[i] = slot;
            } else {
                self.slots.push(slot);
            }
            self.save()?;
            println!("Added {name}.");
            Ok(())
        })();
        self.clear_stage()?;
        result
    }

    // Only the durable index can authorize discarding the previous folder.
    fn clear_stage(&self) -> Result<()> {
        let path = self.root.join(STAGE);
        let Some(stage) = files::json::<Stage>(&path)? else {
            return Ok(());
        };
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
