use super::*;
use aoc_protocol::wire::{AccountPlan, AccountStatus, HeldAccount, ProviderPlan, QuotaReading};
use AccountAutomation::{Off, On, PausedByHand};
use SwitchDeferred as Wait;

pub(super) const MIN: i64 = 60_000;
const STATE: &str = "auto.json";
const CANCELLED: &str = "The account plan changed.";

#[derive(Serialize, Deserialize, Clone, Default)]
pub(super) struct Retry {
    after: i64,
    failures: u32,
    refused: Option<i64>,
}

impl Slot {
    fn failed(&mut self, error: &str, now: i64) {
        let retry = self.retry.get_or_insert_default();
        if error == SIGNED_OUT {
            if retry
                .refused
                .is_some_and(|at| (MIN..=30 * MIN).contains(&(now - at)))
            {
                self.needs_sign_in = true;
                self.retry = None;
                return;
            }
            retry.refused = Some(now);
        }
        if now > retry.after + 30 * MIN {
            retry.failures = 0;
        }
        retry.after = now + MIN * (1 << retry.failures.min(4));
        retry.failures = retry.failures.saturating_add(1);
    }
}

#[derive(Serialize, Deserialize, PartialEq, Clone, Default)]
struct Waiting {
    through: i64,
    unread: Option<i64>,
    pending: Option<(String, i64)>,
}

impl Provider {
    pub(super) fn wire(self) -> aoc_protocol::Provider {
        match self {
            Self::Claude => aoc_protocol::Provider::ClaudeCode,
            Self::Codex => aoc_protocol::Provider::Codex,
        }
    }
}

#[derive(Serialize, Deserialize, PartialEq, Clone)]
struct Stop {
    account: String,
    at: i64,
    reset: Option<i64>,
}

#[derive(Serialize, Deserialize, PartialEq, Clone, Default)]
pub(super) struct Control {
    automation: AccountAutomation,
    since: i64,
    moves: Vec<i64>,
    version: i64,
    #[serde(default)]
    waiting: Waiting,
    stopped: Vec<Stop>,
    last_switch: Option<AccountSwitch>,
}

impl Control {
    pub fn load(root: &Path) -> Result<Self> {
        Ok(files::json(&root.join(STATE))?.unwrap_or_default())
    }

    fn save(&self, root: &Path) -> Result<()> {
        files::save(&root.join(STATE), self)
    }

    pub fn status(root: &Path) -> &'static str {
        match Self::load(root).map(|c| c.automation) {
            Ok(Off) => "off",
            Ok(On) => "on",
            Ok(PausedByHand) => "paused by hand",
            Err(_) => "off (cannot read auto.json)",
        }
    }

    fn reset(&mut self) {
        self.waiting = Waiting::default();
    }

    pub fn pause(root: &Path) -> Result<()> {
        let mut c = Self::load(root).unwrap_or_default();
        if c.automation == On {
            c.reset();
            c.automation = PausedByHand;
            c.save(root)?;
        }
        Ok(())
    }

    // Journal recovery can reach the commit decision more than once.
    pub fn commit(root: &Path, movement: &AccountSwitch) -> Result<()> {
        // An unreadable automation file must not strand a verified login in the journal.
        let Ok(mut c) = Self::load(root) else {
            return Ok(());
        };
        if c.last_switch.as_ref() == Some(movement) {
            return Ok(());
        }
        c.reset();
        let at = rfc3339_to_ms(&movement.at).ok_or(CHANGED)?;
        if movement.provider == Provider::Claude.wire() {
            c.since = at;
        }
        if movement.reason == SwitchReason::Manual {
            if c.automation == On {
                c.automation = PausedByHand;
            }
        } else {
            c.moves.retain(|t| *t > at - 60 * MIN);
            c.moves.push(at);
        }
        c.last_switch = Some(movement.clone());
        c.save(root)
    }

    fn accept<'a>(&mut self, plan: Option<&'a AccountPlan>, now: i64) -> Option<&'a ProviderPlan> {
        let p = plan?;
        let expires = rfc3339_to_ms(&p.expires_at)?;
        if p.version < self.version || p.version <= 0 || expires <= now {
            return None;
        }
        if now > self.waiting.through {
            self.waiting = Waiting::default();
        }
        self.waiting.through = expires.min(now + 5 * MIN);
        self.version = p.version;
        p.providers
            .iter()
            .find(|r| r.provider == Provider::Claude.wire())
    }

    fn stop(&mut self, account: &str, at: i64, kind: Limit, reading: Option<&QuotaReading>) {
        if at < self.since || kind == Limit::Refresh {
            return;
        }
        let reset = reading
            .and_then(|q| {
                let window = match kind {
                    Limit::Week => return q.resets_at.as_deref().and_then(rfc3339_to_ms),
                    Limit::Session => "5h",
                    _ => return None,
                };
                q.limits
                    .as_ref()?
                    .iter()
                    .find(|w| w.kind == window)?
                    .resets_at
                    .as_deref()
                    .and_then(rfc3339_to_ms)
            })
            .filter(|t| *t > at);
        self.stopped.retain(|s| s.account != account);
        self.stopped.push(Stop {
            account: account.into(),
            at,
            reset,
        });
    }

    fn assess<'a>(
        &mut self,
        ctx: &Tick<'a>,
        current: &str,
    ) -> std::result::Result<(&'a ProviderPlan, bool), Wait> {
        let now = ctx.now;
        let reading = ctx.reading.filter(|q| q.account == current);
        if let Some((at, kind)) = ctx.stop {
            self.stop(current, at, kind, reading);
        }
        let Some(p) = self.accept(ctx.plan, now) else {
            self.waiting = Waiting::default();
            return Err(Wait::NoPlan);
        };
        let recent = |s: &str| ctx.recent(s);
        let live = p
            .ranked
            .iter()
            .find(|r| r.account == current && recent(&r.observed_at));
        let open =
            |reset: Option<&str>| reset.is_none_or(|s| rfc3339_to_ms(s).is_some_and(|t| t > now));
        let local = reading.filter(|q| {
            q.observed_at.as_deref().is_some_and(recent) && open(q.resets_at.as_deref())
        });
        let local_at = local
            .and_then(|q| q.observed_at.as_deref())
            .and_then(rfc3339_to_ms);
        let local_out = local.is_some_and(|q| {
            q.used_pct.is_some_and(|pct| pct >= 97.0)
                || q.limits.iter().flatten().any(|w| {
                    w.used_pct >= 97.0
                        && open(w.resets_at.as_deref())
                        && w.kind
                            .split_once(':')
                            .is_none_or(|(_, model)| ctx.models.iter().any(|m| m.contains(model)))
                })
        });
        self.stopped.retain(|s| {
            let new_room = s.account == current
                && !local_out
                && local.is_some_and(|q| q.used_pct.is_some())
                && local_at.is_some_and(|t| t > s.at && t <= now);
            !new_room
                && s.reset.is_none_or(|t| now < t)
                && !p.ranked.iter().any(|r| {
                    r.account == s.account
                        && recent(&r.observed_at)
                        && !ctx.blocked(&r.blocked_models)
                        && rfc3339_to_ms(&r.observed_at).is_some_and(|t| t > s.at && t <= now)
                })
        });
        let out = (p.current_out && live.is_none())
            || (local_out && local_at >= live.and_then(|r| rfc3339_to_ms(&r.observed_at)))
            || self.stopped.iter().any(|s| s.account == current)
            || live.is_some_and(|r| ctx.blocked(&r.blocked_models));
        if live.is_some() || out {
            self.waiting.unread = None;
        } else if now - *self.waiting.unread.get_or_insert(now) < 30 * MIN {
            return Err(Wait::NoPlan);
        }
        Ok((p, out))
    }

    // Recheck the move itself. A quota refresh or a change to another provider is harmless.
    fn check(
        &self,
        ctx: &Tick<'_>,
        held: &[HeldAccount],
        slots: &[Slot],
        index: usize,
        reason: SwitchReason,
    ) -> Result<i64> {
        let (now, plan, reading) = (ctx.latest)().ok_or(CANCELLED)?;
        let next = Tick {
            now,
            plan: Some(&plan),
            reading: reading.as_ref(),
            stop: None,
            ..*ctx
        };
        let target = &held[index].account;
        let models = ctx.blocks(target).ok_or(CANCELLED)?;
        let latest = next.blocks(target).ok_or(CANCELLED)?;
        if models.len() != latest.len() || latest.iter().any(|m| !models.contains(m)) {
            return Err(CANCELLED);
        }
        let mut control = self.clone();
        if reason == SwitchReason::Limit {
            let live = held
                .iter()
                .find(|h| h.in_use && h.provider == Provider::Claude.wire())
                .ok_or(CANCELLED)?;
            if !matches!(control.assess(&next, &live.account), Ok((_, true))) {
                return Err(CANCELLED);
            }
        } else if control.choose(&next, held, slots) != Ok(Some((index, reason))) {
            return Err(CANCELLED);
        }
        Ok(now)
    }

    fn choose(
        &mut self,
        ctx: &Tick<'_>,
        held: &[HeldAccount],
        slots: &[Slot],
    ) -> std::result::Result<Option<(usize, SwitchReason)>, Wait> {
        let Some(current) = held
            .iter()
            .find(|h| h.provider == Provider::Claude.wire() && h.in_use && h.usable)
            .map(|h| &h.account)
        else {
            self.waiting = Waiting::default();
            return Err(Wait::LoginChanged);
        };
        let now = ctx.now;
        let (p, out) = self.assess(ctx, current)?;
        let mut missing = Wait::NoLogin;
        let target = p.ranked.iter().find_map(|r| {
            if !ctx.recent(&r.observed_at)
                || ctx.blocked(&r.blocked_models)
                || (out && &r.account == current)
                || self.stopped.iter().any(|s| s.account == r.account)
            {
                return None;
            }
            let i = held
                .iter()
                .position(|h| h.provider == p.provider && h.usable && h.account == r.account)?;
            if slots[i]
                .retry
                .as_ref()
                .is_some_and(|retry| now < retry.after)
            {
                missing = Wait::Verification;
                return None;
            }
            Some(i)
        });
        let Some(index) = target else {
            self.waiting.pending = None;
            return Err(missing);
        };
        let id = &held[index].account;
        if id == current {
            self.waiting.pending = None;
            return Ok(None);
        }
        if self.moves.iter().filter(|t| **t > now - 60 * MIN).count() >= 2 {
            return Err(Wait::HourlyCap);
        }
        if out {
            return Ok(Some((index, SwitchReason::Limit)));
        }
        if now - self.since < 30 * MIN {
            self.waiting.pending = None;
            return Err(Wait::Dwell);
        }
        let (key, since) = self
            .waiting
            .pending
            .get_or_insert_with(|| (id.clone(), now));
        if key != id {
            key.clone_from(id);
            *since = now;
        }
        if now - *since < ctx.delay {
            return Err(Wait::Delay);
        }
        Ok(Some((index, SwitchReason::Fleet)))
    }
}

#[derive(Clone, Copy)]
pub(super) struct Tick<'a> {
    pub now: i64,
    pub plan: Option<&'a AccountPlan>,
    pub reading: Option<&'a QuotaReading>,
    pub stop: Option<(i64, Limit)>,
    pub models: &'a [String],
    pub delay: i64,
    pub latest: &'a dyn Fn() -> Option<(i64, AccountPlan, Option<QuotaReading>)>,
}

impl Tick<'_> {
    fn blocks(&self, target: &str) -> Option<&[String]> {
        let claude = self
            .plan?
            .providers
            .iter()
            .find(|p| p.provider == Provider::Claude.wire())?;
        claude
            .ranked
            .iter()
            .find(|r| r.account == target)
            .map(|r| r.blocked_models.as_slice())
    }

    fn recent(&self, s: &str) -> bool {
        rfc3339_to_ms(s).is_some_and(|t| t >= self.now - 5 * MIN && t <= self.now + MIN)
    }

    fn blocked(&self, models: &[String]) -> bool {
        models
            .iter()
            .any(|m| self.models.iter().any(|model| model.contains(m)))
    }
}

impl AccountsDb<'_> {
    fn inventory(&self, now: i64, inspect: bool) -> Result<Vec<HeldAccount>> {
        self.slots
            .iter()
            .map(|s| {
                let mut expires = s.expires.clone();
                let mut usable = !s.needs_sign_in && s.replaces_live.is_none();
                if inspect && usable {
                    let who = if s.checked_out {
                        self.storage
                            .load(self.live(s.provider))
                            .and_then(|l| l.identity(s.provider))
                    } else {
                        self.parked_identity(s)
                    };
                    let who = match who {
                        Err(e)
                            if e == keychain::ERROR
                                || (s.checked_out && s.provider == Provider::Claude) =>
                        {
                            return Err(e)
                        }
                        other => other.unwrap_or_default(),
                    };
                    if let Some(w) = who.filter(|w| w.id == s.id) {
                        expires = expires.or(w.expires);
                    } else {
                        usable = false;
                    }
                }
                usable &= expires
                    .as_deref()
                    .and_then(rfc3339_to_ms)
                    .is_none_or(|t| t > now);
                Ok(HeldAccount {
                    provider: s.provider.wire(),
                    account: s.id.clone(),
                    in_use: s.checked_out,
                    usable,
                    login_expires_at: expires,
                })
            })
            .collect()
    }

    pub(super) fn auto(&self, action: Auto, now: i64) -> Result<()> {
        if !matches!(action, Auto::Status) {
            let mut c = Control::load(&self.root).unwrap_or_default();
            if matches!(action, Auto::On) {
                let held = self.inventory(now, true)?;
                let usable = |h: &&HeldAccount| h.provider == Provider::Claude.wire() && h.usable;
                if held.iter().filter(usable).count() < 2
                    || !held.iter().filter(usable).any(|h| h.in_use)
                {
                    return Err("Record the current Claude login and add a second usable Claude login first.");
                }
                let _locks = locks::Locks::take(&self.claude)?;
                switch::enable_dialog(&self.claude)?;
                c.automation = On;
                if c.since == 0 {
                    c.since = now;
                }
            } else {
                c.automation = Off;
            }
            c.reset();
            c.save(&self.root)?;
        }
        println!(
            "Automatic Claude switching: {}",
            Control::status(&self.root)
        );
        Ok(())
    }

    pub(super) fn unavailable(&self, now: i64) -> Result<AccountStatus> {
        let c = Control::load(&self.root).unwrap_or_default();
        Ok(AccountStatus {
            automation: c.automation,
            held: self.inventory(now, false)?,
            last_switch: c.last_switch,
            deferred: Some(Wait::Unavailable),
        })
    }

    #[cfg(test)]
    pub(super) fn tick(&mut self, ctx: &Tick<'_>) -> Result<AccountStatus> {
        self.tick_cached(ctx, &mut Cache::default())
    }

    pub(super) fn tick_cached(
        &mut self,
        ctx: &Tick<'_>,
        cache: &mut Cache,
    ) -> Result<AccountStatus> {
        let mut c = Control::load(&self.root).unwrap_or_default();
        let old = c.clone();
        let mut deferred = None;
        let on = c.automation == On;
        let reuse = on && cache.reusable(self, ctx.now);
        let mut refresh = !reuse;
        let mut held = if reuse {
            cache.held.clone()
        } else {
            self.inventory(ctx.now, on)?
        };
        if on {
            let mut choice = c.choose(ctx, &held, &self.slots);
            if reuse && matches!(choice, Ok(Some(_))) {
                refresh = true;
                held = self.inventory(ctx.now, true)?;
                c = old.clone();
                choice = c.choose(ctx, &held, &self.slots);
            }
            match choice {
                Err(reason) => deferred = Some(reason),
                Ok(None) => (),
                Ok(Some((i, reason))) => {
                    c.save(&self.root)?;
                    let slots = self.slots.clone();
                    let allowed = || c.check(ctx, &held, &slots, i, reason);
                    let attempt = switch::Attempt {
                        reason,
                        allowed: &allowed,
                    };
                    match allowed().and_then(|_| self.attempt(i, attempt, |_| ())) {
                        Ok(()) => c = Control::load(&self.root).unwrap_or_default(),
                        Err(err) => {
                            // A verified move can still be finishing cleanup. Its journal owns the decision.
                            if self.root.join("switch.json").exists() {
                                return Err(err);
                            }
                            match allowed() {
                                Ok(at) if err != CANCELLED => {
                                    deferred = Some(if err == CHANGED {
                                        Wait::LoginChanged
                                    } else {
                                        Wait::Verification
                                    });
                                    self.slots[i].failed(err, at);
                                    self.save()?;
                                }
                                _ => {
                                    c.reset();
                                    deferred = Some(Wait::NoPlan);
                                }
                            }
                        }
                    }
                    held = self.inventory(ctx.now, true)?;
                }
            }
            if c != old {
                c.save(&self.root)?;
            }
        }
        if refresh {
            cache.refresh(self, ctx.now, on, &held);
        }
        Ok(AccountStatus {
            automation: c.automation,
            held,
            last_switch: c.last_switch,
            deferred,
        })
    }
}

type Stamp = Option<(std::time::SystemTime, u64)>;

fn stamp(path: &Path) -> Stamp {
    let info = fs::symlink_metadata(path).ok()?;
    Some((info.modified().ok()?, info.len()))
}

// Cache only the reported inventory. The switch itself always reads the logins again.
#[derive(Default)]
pub(super) struct Cache {
    at: Option<i64>,
    on: bool,
    control: Stamp,
    index: Stamp,
    live: [Stamp; 2],
    held: Vec<HeldAccount>,
}

impl Cache {
    fn fresh(&self, root: &Path, now: i64) -> bool {
        self.at.is_some_and(|at| (0..3 * MIN).contains(&(now - at)))
            && self.index == stamp(&root.join(INDEX))
    }

    pub fn idle(&self, root: &Path, now: i64) -> bool {
        !self.on
            && self.fresh(root, now)
            && self.control == stamp(&root.join(STATE))
            && !root.join("switch.json").exists()
            && !root.join(STAGE).exists()
    }

    fn live(db: &AccountsDb<'_>) -> [Stamp; 2] {
        [
            stamp(&db.claude.credentials()),
            db.claude.config.as_deref().and_then(stamp),
        ]
    }

    fn reusable(&self, db: &AccountsDb<'_>, now: i64) -> bool {
        self.on
            && self.fresh(&db.root, now)
            && self.live == Self::live(db)
            && self.held.len() == db.slots.len()
            && self.held.iter().zip(&db.slots).all(|(h, s)| {
                h.account == s.id
                    && h.in_use == s.checked_out
                    && (!h.usable
                        || h.login_expires_at
                            .as_deref()
                            .and_then(rfc3339_to_ms)
                            .is_none_or(|at| at > now))
            })
    }

    fn refresh(&mut self, db: &AccountsDb<'_>, now: i64, on: bool, held: &[HeldAccount]) {
        self.at = Some(now);
        self.on = on;
        self.index = stamp(&db.root.join(INDEX));
        self.control = stamp(&db.root.join(STATE));
        if on {
            self.live = Self::live(db);
            self.held = held.to_vec();
        }
    }
}
