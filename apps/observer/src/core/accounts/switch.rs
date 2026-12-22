use serde::{Deserialize, Serialize};

use super::{
    files, locks::Locks, login::digest, AccountsDb, Home, Login, Provider, Result, Slot, CHANGED,
    SIGN_IN,
};

const JOURNAL: &str = "switch.json";
const UNKNOWN: &str =
    "The current login is unknown or changed. Record it with aoc accounts add first.";
const CONFLICT: &str =
    "A login changed during the switch. Recovery stopped. Check both logins before retrying.";

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum State {
    Prepared,
    OutgoingSaved,
    Installed,
    Verified,
    Committed,
}

#[derive(PartialEq, Serialize, Deserialize)]
struct Generation {
    auth: String,
    profile: String,
}

impl Generation {
    fn of(login: &Login) -> Self {
        Self {
            auth: digest(login.auth.to_string().as_bytes()),
            profile: digest(login.profile.to_string().as_bytes()),
        }
    }

    // A kill may split either a save or a cleanup across the two documents.
    fn partial(&self, login: &Login) -> bool {
        let current = Self::of(login);
        (login.auth.is_null() || self.auth == current.auth)
            && (login.profile.is_null() || self.profile == current.profile)
    }
}

#[derive(Serialize, Deserialize)]
struct Journal {
    state: State,
    provider: Provider,
    location: String,
    from: Option<String>,
    to: String,
    old: Generation,
    new: Generation,
}

fn location(live: &Home) -> String {
    digest(format!("{:?}/{:?}", live.dir, live.config).as_bytes())
}

impl AccountsDb<'_> {
    pub(super) fn switch(&mut self, target: usize) -> Result<()> {
        self.switch_with(target, |_| ())
    }

    pub(super) fn switch_with(&mut self, target: usize, checkpoint: impl Fn(State)) -> Result<()> {
        let slot = self.slots[target].clone();
        let provider = slot.provider;
        let live = self.live(provider).clone();
        let before = self.storage.load(&live)?;
        let current = before.identity(provider)?;
        let outgoing = self
            .slots
            .iter()
            .find(|s| s.provider == provider && s.checked_out)
            .cloned();
        if current.as_ref().map(|c| &c.id) != outgoing.as_ref().map(|s| &s.id)
            || (current.is_none() && !before.profile.is_null())
        {
            return Err(UNKNOWN);
        }
        if slot.checked_out {
            if provider == Provider::Claude {
                let _locks = Locks::take(&live)?;
                if self.storage.load(&live)? != before {
                    return Err(CHANGED);
                }
                enable_dialog(&live)?;
            }
            println!("{} is already in use.", slot.label);
            return Ok(());
        }
        let parked = self.parked(&slot);
        if !self.signed_in(&slot)? {
            return Err(SIGN_IN);
        }
        let checked = self.cli.check(provider, &parked.dir);
        let incoming = self.storage.load(&parked)?;
        let who = match checked.and_then(|status| incoming.verified(provider, &status)) {
            Ok(who) if who.id == slot.id => who,
            Ok(_) => return Err(CHANGED),
            Err(error) => {
                if error == super::SIGNED_OUT {
                    self.slots[target].needs_sign_in = true;
                    self.save()?;
                }
                return Err(error);
            }
        };
        self.slots[target].expires = who.expires.or(slot.expires.clone());
        if !live.dir.try_exists().map_err(|_| CHANGED)? {
            files::directory(&live.dir)?;
        }
        let locks = Locks::take(&live)?;
        if self.storage.load(&live)? != before {
            return Err(CHANGED);
        }
        let source = outgoing.as_ref().map(|s| self.parked(s));
        if let Some(home) = &source {
            if self.storage.load(home)? != Login::default() {
                return Err(CONFLICT);
            }
        }
        let mut j = Journal {
            state: State::Prepared,
            provider,
            location: location(&live),
            from: outgoing.map(|s| s.id),
            to: slot.id,
            old: Generation::of(&before),
            new: Generation::of(&incoming),
        };
        let run = (|| {
            let mut record = |state| {
                locks.check()?;
                j.state = state;
                files::save(&self.root.join(JOURNAL), &j)?;
                checkpoint(state);
                Ok::<_, &'static str>(())
            };
            record(State::Prepared)?;
            if let Some(home) = &source {
                self.storage.put(home, &Login::default(), &before, &locks)?;
                if self.storage.load(home)? != before {
                    return Err(CHANGED);
                }
            }
            record(State::OutgoingSaved)?;
            if self.storage.load(&parked)? != incoming {
                return Err(CHANGED);
            }
            self.storage.put(&live, &before, &incoming, &locks)?;
            record(State::Installed)?;
            if self.storage.load(&live)? != incoming {
                return Err(CHANGED);
            }
            if provider == Provider::Claude {
                enable_dialog(&live)?;
            }
            record(State::Verified)
        })();
        if let Err(error) = run {
            self.recover_locked(&locks)?;
            return Err(error);
        }
        self.finish(&mut j, &locks, &checkpoint)?;
        println!("Using {}.", slot.label);
        Ok(())
    }

    pub(super) fn recover(&mut self) -> Result<()> {
        if let Some(j) = files::json::<Journal>(&self.root.join(JOURNAL))? {
            let locks = Locks::take(self.live(j.provider))?;
            self.recover_locked(&locks)?;
            println!("Recovered the interrupted account switch.");
        }
        Ok(())
    }

    fn resolve(&self, j: &Journal, id: &str) -> Result<Slot> {
        self.slots
            .iter()
            .find(|s| s.provider == j.provider && s.id == id)
            .cloned()
            .ok_or(CONFLICT)
    }

    fn recover_locked(&mut self, locks: &Locks) -> Result<()> {
        let Some(mut j) = files::json::<Journal>(&self.root.join(JOURNAL))? else {
            return Ok(());
        };
        let live = self.live(j.provider);
        if j.location != location(live) {
            return Err(CONFLICT);
        }
        if matches!(j.state, State::Verified | State::Committed) {
            return self.finish(&mut j, locks, &|_| ());
        }

        let target = self.parked(&self.resolve(&j, &j.to)?);
        let incoming = self.storage.load(&target)?;
        if Generation::of(&incoming) != j.new {
            return Err(CONFLICT);
        }
        let source = j
            .from
            .as_ref()
            .map(|id| self.resolve(&j, id).map(|s| self.parked(&s)))
            .transpose()?;
        let saved = match &source {
            Some(home) => self.storage.load(home)?,
            None => Login::default(),
        };
        let current = self.storage.load(live)?;
        let seen = Generation::of(&current);
        if !j.old.partial(&saved) {
            return Err(CONFLICT);
        }
        if seen != j.old {
            if j.state == State::Prepared
                || Generation::of(&saved) != j.old
                || seen.auth != j.new.auth
                || (seen.profile != j.old.profile && seen.profile != j.new.profile)
            {
                return Err(CONFLICT);
            }
            // Undo config first. A second interruption then looks like a partial install.
            let split = Login {
                auth: incoming.auth,
                profile: saved.profile.clone(),
            };
            self.storage.put(live, &current, &split, locks)?;
            self.storage.put(live, &split, &saved, locks)?;
        }
        if Generation::of(&self.storage.load(live)?) != j.old {
            return Err(CONFLICT);
        }
        if let Some(home) = source {
            self.storage.put(&home, &saved, &Login::default(), locks)?;
            home.clear_temps()?;
        }
        live.clear_temps()?;
        files::remove(&self.root.join(JOURNAL))
    }

    // Verified is the commit decision. Everything after it is idempotent.
    fn finish(&mut self, j: &mut Journal, locks: &Locks, checkpoint: &dyn Fn(State)) -> Result<()> {
        locks.check()?;
        let target = self.parked(&self.resolve(j, &j.to)?);
        let copy = self.storage.load(&target)?;
        if !j.new.partial(&copy) {
            return Err(CONFLICT);
        }
        if let Some(id) = &j.from {
            let source = self.parked(&self.resolve(j, id)?);
            if Generation::of(&self.storage.load(&source)?) != j.old {
                return Err(CONFLICT);
            }
        }
        if Generation::of(&self.storage.load(self.live(j.provider))?) != j.new {
            return Err(CONFLICT);
        }
        for s in self.slots.iter_mut().filter(|s| s.provider == j.provider) {
            s.checked_out = s.id == j.to;
        }
        self.save()?;
        j.state = State::Committed;
        files::save(&self.root.join(JOURNAL), j)?;
        checkpoint(j.state);
        if Generation::of(&self.storage.load(self.live(j.provider))?) != j.new {
            return Err(CONFLICT);
        }
        self.storage.put(&target, &copy, &Login::default(), locks)?;
        target.clear_temps()?;
        files::remove(&self.root.join(JOURNAL))?;
        if j.provider == Provider::Codex {
            println!("Open VS Code windows keep the old account until reloaded.");
        }
        Ok(())
    }
}

fn enable_dialog(live: &Home) -> Result<()> {
    if files::dialog(&live.dir)? {
        println!("Set CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG=1 in Claude user settings.");
    }
    Ok(())
}
