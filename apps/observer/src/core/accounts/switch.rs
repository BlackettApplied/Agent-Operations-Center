use serde::{Deserialize, Serialize};

use super::{
    files, locks::Locks, login::digest, now_ms, AccountSwitch, AccountsDb, Control, Home, Identity,
    Login, Provider, Result, Slot, SwitchReason, CHANGED, SIGN_IN,
};

pub(crate) const CODEX_JOURNAL: &str = "codex-switch.json";

pub(super) fn journal(provider: Provider) -> &'static str {
    match provider {
        Provider::Claude => "switch.json",
        Provider::Codex => CODEX_JOURNAL,
    }
}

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

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Generation {
    auth: String,
    profile: String,
}

impl Generation {
    pub(super) fn of(login: &Login) -> Self {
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
    #[serde(default)]
    adopt: bool,
    #[serde(default)]
    movement: Option<AccountSwitch>,
}

pub(super) struct Attempt<'a> {
    pub reason: SwitchReason,
    pub allowed: &'a dyn Fn() -> Result<i64>,
}

impl Attempt<'_> {
    fn allowed(&self) -> Result<i64> {
        (self.allowed)()
    }
}

fn location(live: &Home) -> String {
    digest(format!("{:?}/{:?}", live.dir, live.config).as_bytes())
}

impl AccountsDb<'_> {
    pub(super) fn record(
        &mut self,
        provider: Provider,
        who: Identity,
        before: &Login,
    ) -> Result<()> {
        let live = self.live(provider);
        let locks = Locks::take(live)?;
        if self.storage.load(live)? != *before {
            return Err(CHANGED);
        }
        if let Some(slot) = self
            .slots
            .iter()
            .find(|s| s.provider == provider && s.id == who.id)
        {
            let copy = self.storage.load(&self.parked(slot))?;
            if copy.identity(provider)?.is_some_and(|w| w.id != who.id) {
                return Err(CONFLICT);
            }
            // The live login is already installed. Journal the index change and cleanup.
            let mut j = Journal {
                state: State::Verified,
                provider,
                location: location(live),
                from: None,
                to: who.id,
                old: Generation::of(&copy),
                new: Generation::of(before),
                adopt: true,
                movement: None,
            };
            files::save(&self.root.join(journal(j.provider)), &j)?;
            self.finish(&mut j, &locks, &|_| ())?;
        } else {
            let (number, _) = self.available(provider)?;
            if self.storage.load(live)? != *before {
                return Err(CHANGED);
            }
            self.displace(provider, &who.id)?;
            self.slots.push(Slot::new(provider, number, who, true));
            self.save()?;
        }
        if let Some(slot) = self
            .slots
            .iter()
            .find(|s| s.provider == provider && s.checked_out)
        {
            println!("Recorded {} in use as {}.", slot.label, slot.name());
        }
        Ok(())
    }

    pub(super) fn switch(&mut self, target: usize) -> Result<()> {
        self.switch_with(target, |_| ())
    }

    pub(super) fn switch_with(&mut self, target: usize, checkpoint: impl Fn(State)) -> Result<()> {
        self.attempt(
            target,
            Attempt {
                reason: SwitchReason::Manual,
                allowed: &|| Ok(now_ms()),
            },
            checkpoint,
        )
    }

    pub(super) fn attempt(
        &mut self,
        target: usize,
        attempt: Attempt<'_>,
        checkpoint: impl Fn(State),
    ) -> Result<()> {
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
        let replacing = attempt.reason == SwitchReason::Manual && slot.replaces(&before);
        if (!replacing && current.as_ref().map(|c| &c.id) != outgoing.as_ref().map(|s| &s.id))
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
            if attempt.reason == SwitchReason::Manual {
                Control::pause(&self.root, provider)?;
                println!("{} is already in use.", slot.label);
            }
            return Ok(());
        }
        if provider == Provider::Codex {
            before.check_renewal(attempt.allowed()?)?;
        }
        if self
            .parked_identity(&slot)?
            .is_none_or(|w| slot.needs_login(&w))
        {
            return Err(SIGN_IN);
        }
        let (incoming, who) = match self.check_slot(&slot, None) {
            Ok(pair) => pair,
            Err(error) => {
                if error == super::SIGNED_OUT && attempt.reason == SwitchReason::Manual {
                    self.slots[target].needs_sign_in = true;
                    self.save()?;
                }
                return Err(error);
            }
        };
        self.slots[target].expires = who.expires.or(slot.expires.clone());
        self.install(target, &before, &incoming, Some(attempt), checkpoint)
    }

    pub(super) fn install(
        &mut self,
        target: usize,
        before: &Login,
        incoming: &Login,
        attempt: Option<Attempt<'_>>,
        checkpoint: impl Fn(State),
    ) -> Result<()> {
        let slot = &self.slots[target];
        let provider = slot.provider;
        let live = self.live(provider).clone();
        let parked = self.parked(slot);
        if !live.dir.try_exists().map_err(|_| CHANGED)? {
            files::directory(&live.dir)?;
        }
        let locks = Locks::take(&live)?;
        if self.storage.load(&live)? != *before {
            return Err(CHANGED);
        }
        let replacing = slot.replaces(before);
        let from = if replacing {
            Some(slot.id.clone())
        } else {
            self.slots
                .iter()
                .find(|s| s.provider == provider && s.checked_out)
                .map(|s| s.id.clone())
        };
        let movement = if let Some(a) = &attempt {
            let at = a.allowed()?;
            if provider == Provider::Codex {
                before.check_renewal(at)?;
            }
            Some(AccountSwitch {
                provider: provider.wire(),
                from: from.clone(),
                to: slot.id.clone(),
                at: crate::outbox::time::ms_to_rfc3339_utc(at),
                reason: a.reason,
            })
        } else {
            None
        };
        let mut j = Journal {
            movement,
            state: State::Prepared,
            provider,
            location: location(&live),
            from,
            to: slot.id.clone(),
            old: Generation::of(before),
            new: Generation::of(incoming),
            adopt: false,
        };
        let source = self.source(&j)?;
        if let Some(home) = &source {
            if replacing {
                files::directory(&home.dir)?;
            }
            if self.storage.load(home)? != Login::default() {
                return Err(CONFLICT);
            }
        }
        let run = (|| {
            let record = |j: &mut Journal, state| {
                locks.check()?;
                j.state = state;
                files::save(&self.root.join(journal(j.provider)), &j)?;
                checkpoint(state);
                Ok::<_, &'static str>(())
            };
            record(&mut j, State::Prepared)?;
            if let Some(home) = &source {
                self.storage.put(home, &Login::default(), before, &locks)?;
                if self.storage.load(home)? != *before {
                    return Err(CHANGED);
                }
            }
            record(&mut j, State::OutgoingSaved)?;
            if self.storage.load(&parked)? != *incoming {
                return Err(CHANGED);
            }
            if let Some(a) = &attempt {
                let at = a.allowed()?;
                if provider == Provider::Codex {
                    before.check_renewal(at)?;
                }
            }
            self.storage.put(&live, before, incoming, &locks)?;
            record(&mut j, State::Installed)?;
            if self.storage.load(&live)? != *incoming {
                return Err(CHANGED);
            }
            if let Some(a) = &attempt {
                let at = a.allowed()?;
                if provider == Provider::Codex {
                    if let Some(movement) = &mut j.movement {
                        movement.at = crate::outbox::time::ms_to_rfc3339_utc(at);
                    }
                }
            }
            if provider == Provider::Claude {
                enable_dialog(&live)?;
            }
            record(&mut j, State::Verified)
        })();
        if let Err(error) = run {
            self.recover_locked(provider, &locks)?;
            return Err(error);
        }
        self.finish(&mut j, &locks, &checkpoint)?;
        if attempt.is_none_or(|a| a.reason == SwitchReason::Manual) {
            println!("Using {}.", self.slots[target].label);
        }
        Ok(())
    }

    pub(super) fn recover(&mut self, only: Option<Provider>) -> Result<()> {
        // Older versions used switch.json for either provider.
        let old = self.root.join(journal(Provider::Claude));
        // An unreadable one is Claude's to report. It must not hold up Codex.
        if matches!(files::json::<Journal>(&old), Ok(Some(j)) if j.provider == Provider::Codex) {
            let new = self.root.join(journal(Provider::Codex));
            if new.try_exists().map_err(|_| CONFLICT)? {
                return Err(CONFLICT);
            }
            std::fs::rename(old, new).map_err(|_| CONFLICT)?;
        }
        for provider in super::auto::PROVIDERS {
            let path = self.root.join(journal(provider));
            if only.is_some_and(|p| p != provider) || !path.try_exists().map_err(|_| CONFLICT)? {
                continue;
            }
            let locks = Locks::take(self.live(provider))?;
            self.recover_locked(provider, &locks)?;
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

    // The new login, or a later renewal of it.
    fn installed(&self, j: &Journal, live: &Login) -> bool {
        let seen = Generation::of(live);
        let id = live.identity(j.provider).ok().flatten().map(|w| w.id);
        seen == j.new || (seen.auth != j.old.auth && id.as_ref() == Some(&j.to))
    }

    fn source(&self, j: &Journal) -> Result<Option<Home>> {
        let Some(id) = &j.from else { return Ok(None) };
        let slot = self.resolve(j, id)?;
        // During same-account reauth the numbered slot holds the fresh login.
        if *id == j.to {
            let backup = self.root.join(format!(".previous-{}", slot.name()));
            Ok(Some(Home::parked(backup, j.provider)))
        } else {
            Ok(Some(self.parked(&slot)))
        }
    }

    fn recover_locked(&mut self, provider: Provider, locks: &Locks) -> Result<()> {
        let Some(mut j) = files::json::<Journal>(&self.root.join(journal(provider)))? else {
            return Ok(());
        };
        let live = self.live(j.provider);
        if j.provider != provider || j.location != location(live) {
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
        let source = self.source(&j)?;
        let saved = match &source {
            Some(home) => self.storage.load(home)?,
            None => Login::default(),
        };
        let current = self.storage.load(live)?;
        let seen = Generation::of(&current);
        if !j.old.partial(&saved) {
            return Err(CONFLICT);
        }
        // A provider may renew the live login around the interruption. The account then says
        // which side it is on. (A same-account replacement cannot be told apart.)
        let who = current.identity(j.provider).ok().flatten().map(|w| w.id);
        let renewed =
            seen.auth != j.old.auth && seen.auth != j.new.auth && j.from.as_ref() != Some(&j.to);
        if renewed && who.as_ref() == Some(&j.to) && Generation::of(&saved) == j.old {
            return self.finish(&mut j, locks, &|_| ());
        }
        let kept = renewed && who.is_some() && who == j.from;
        if seen != j.old && !kept {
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
        if !kept && Generation::of(&self.storage.load(live)?) != j.old {
            return Err(CONFLICT);
        }
        if let Some(home) = source {
            self.storage.put(&home, &saved, &Login::default(), locks)?;
            home.clear_temps()?;
            if j.from.as_ref() == Some(&j.to) {
                let _ = std::fs::remove_dir(home.dir);
            }
        }
        live.clear_temps()?;
        files::remove(&self.root.join(journal(j.provider)))
    }

    // Verified is the commit decision. Everything after it is idempotent.
    fn finish(&mut self, j: &mut Journal, locks: &Locks, checkpoint: &dyn Fn(State)) -> Result<()> {
        locks.check()?;
        let target = self.parked(&self.resolve(j, &j.to)?);
        let copy = self.storage.load(&target)?;
        let expected = if j.adopt { &j.old } else { &j.new };
        if !expected.partial(&copy) {
            return Err(CONFLICT);
        }
        let retiring = j.from.as_ref() == Some(&j.to);
        let mut backup = None;
        if let Some(home) = self.source(j)? {
            let saved = self.storage.load(&home)?;
            if retiring && j.state == State::Committed {
                if !j.old.partial(&saved) {
                    return Err(CONFLICT);
                }
            } else if Generation::of(&saved) != j.old {
                return Err(CONFLICT);
            }
            if retiring {
                backup = Some((home, saved));
            }
        }
        let live = self.storage.load(self.live(j.provider))?;
        if !self.installed(j, &live) {
            return Err(CONFLICT);
        }
        if j.adopt {
            self.displace(j.provider, &j.to)?;
        }
        for s in self.slots.iter_mut().filter(|s| s.provider == j.provider) {
            s.checked_out = s.id == j.to;
            if s.checked_out {
                if j.adopt {
                    let who = live.identity(j.provider)?.ok_or(CONFLICT)?;
                    *s = Slot::new(j.provider, s.number, who, true);
                }
                s.replaces_live = None;
                s.retry = None;
            }
        }
        self.save()?;
        if let Some(movement) = &j.movement {
            Control::commit(&self.root, movement)?;
        }
        j.state = State::Committed;
        files::save(&self.root.join(journal(j.provider)), j)?;
        checkpoint(j.state);
        if !self.installed(j, &self.storage.load(self.live(j.provider))?) {
            return Err(CONFLICT);
        }
        self.storage.put(&target, &copy, &Login::default(), locks)?;
        target.clear_temps()?;
        if let Some((home, saved)) = backup {
            self.storage.put(&home, &saved, &Login::default(), locks)?;
            home.clear_temps()?;
            let _ = std::fs::remove_dir(home.dir);
        }
        files::remove(&self.root.join(journal(j.provider)))?;
        if j.provider == Provider::Codex && !j.adopt {
            println!("Open VS Code windows keep the old account until reloaded.");
        }
        Ok(())
    }
}

pub(super) fn enable_dialog(live: &Home) -> Result<()> {
    if files::dialog(&live.dir)? {
        println!("Set CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG=1 in Claude user settings.");
    }
    Ok(())
}
