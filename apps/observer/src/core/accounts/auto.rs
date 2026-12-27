use super::*;
use aoc_protocol::wire::{AccountPlan, HeldAccount, ProviderPlan, ProviderStatus, QuotaReading};
use AccountAutomation::{Off, On, PausedByHand};
use SwitchDeferred as Wait;

pub(super) const MIN: i64 = 60_000;
const LEAVE_PCT: f64 = 97.0;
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

pub(super) const PROVIDERS: [Provider; 2] = [Provider::Claude, Provider::Codex];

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

#[derive(Default, Serialize, Deserialize)]
struct Controls {
    claude: Control,
    codex: Control,
}

impl Controls {
    fn load(root: &Path) -> Result<Self> {
        let Some(bytes) = files::read(&root.join(STATE))? else {
            return Ok(Self::default());
        };
        if let Ok(states) = serde_json::from_slice(&bytes) {
            return Ok(states);
        }
        let mut claude: Control =
            serde_json::from_slice(&bytes).map_err(|_| "Cannot read auto.json.")?;
        let mut codex = Control::default();
        // The old file could also record the last manual Codex switch.
        if claude
            .last_switch
            .as_ref()
            .is_some_and(|m| m.provider == Provider::Codex.wire())
        {
            codex.last_switch = claude.last_switch.take();
        }
        Ok(Self { claude, codex })
    }

    fn get(&mut self, provider: Provider) -> &mut Control {
        match provider {
            Provider::Claude => &mut self.claude,
            Provider::Codex => &mut self.codex,
        }
    }

    fn save(&self, root: &Path) -> Result<()> {
        files::save(&root.join(STATE), self)
    }
}

// The quota reader needs only a timestamp, never the accounts lock or logins.
pub(crate) fn codex_switched_at(root: &Path) -> Option<i64> {
    // If the cutoff is unreadable, no session can be proved newer.
    let Ok(states) = Controls::load(root) else {
        return Some(i64::MAX);
    };
    let movement = states.codex.last_switch?;
    Some(rfc3339_to_ms(&movement.at).unwrap_or(i64::MAX))
}

impl Control {
    fn load(root: &Path, provider: Provider) -> Self {
        Controls::load(root)
            .unwrap_or_default()
            .get(provider)
            .clone()
    }

    fn save(&self, root: &Path, provider: Provider) -> Result<()> {
        let mut states = Controls::load(root)?;
        *states.get(provider) = self.clone();
        states.save(root)
    }

    fn reset(&mut self) {
        self.waiting = Waiting::default();
    }

    pub fn pause(root: &Path, provider: Provider) -> Result<()> {
        let mut c = Self::load(root, provider);
        if c.automation == On {
            c.reset();
            c.automation = PausedByHand;
            c.save(root, provider)?;
        }
        Ok(())
    }

    // Journal recovery can reach the commit decision more than once.
    pub fn commit(root: &Path, movement: &AccountSwitch) -> Result<()> {
        // An unreadable automation file must not strand a verified login in the journal.
        let Ok(mut states) = Controls::load(root) else {
            return Ok(());
        };
        let provider = if movement.provider == Provider::Codex.wire() {
            Provider::Codex
        } else {
            Provider::Claude
        };
        let c = states.get(provider);
        if c.last_switch.as_ref() == Some(movement) {
            return Ok(());
        }
        c.reset();
        let at = rfc3339_to_ms(&movement.at).ok_or(CHANGED)?;
        c.since = at;
        if movement.reason == SwitchReason::Manual {
            if c.automation == On {
                c.automation = PausedByHand;
            }
        } else {
            c.moves.retain(|t| *t > at - 60 * MIN);
            c.moves.push(at);
        }
        c.last_switch = Some(movement.clone());
        states.save(root)
    }

    fn accept<'a>(&mut self, ctx: &Tick<'a>) -> Option<&'a ProviderPlan> {
        let p = ctx.plan?;
        let now = ctx.now;
        let offer = p
            .providers
            .iter()
            .find(|r| r.provider == ctx.provider.wire())?;
        let expires = rfc3339_to_ms(&p.expires_at)?;
        if p.version < self.version || p.version <= 0 || expires <= now {
            return None;
        }
        if now > self.waiting.through {
            self.waiting = Waiting::default();
        }
        self.waiting.through = expires.min(now + 5 * MIN);
        self.version = p.version;
        Some(offer)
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
        if let Some((at, kind)) = ctx.stop.filter(|_| ctx.provider == Provider::Claude) {
            self.stop(current, at, kind, reading);
        }
        let Some(p) = self.accept(ctx) else {
            self.waiting = Waiting::default();
            return Err(Wait::NoPlan);
        };
        let recent = |s: &str| ctx.recent(s);
        let live = p
            .ranked
            .iter()
            .find(|r| r.account == current && ctx.offered(&r.observed_at));
        let open =
            |reset: Option<&str>| reset.is_none_or(|s| rfc3339_to_ms(s).is_some_and(|t| t > now));
        let local = reading.filter(|q| {
            q.observed_at.as_deref().is_some_and(recent) && open(q.resets_at.as_deref())
        });
        let local_at = local
            .and_then(|q| q.observed_at.as_deref())
            .and_then(rfc3339_to_ms);
        let leave_at = p.leave_at.unwrap_or(LEAVE_PCT);
        let local_out = local.is_some_and(|q| {
            q.used_pct.is_some_and(|pct| f64::from(pct) >= leave_at)
                || q.limits.iter().flatten().any(|w| {
                    let used = f64::from(w.used_pct);
                    open(w.resets_at.as_deref())
                        && match w.kind.split_once(':') {
                            None => used >= leave_at,
                            Some((_, model)) => {
                                used >= LEAVE_PCT && ctx.models.iter().any(|m| m.contains(model))
                            }
                        }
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
            // A quota pass during the switch leaves Codex out. That is not a newer reading.
            reading: reading.as_ref().or(ctx.reading),
            stop: None,
            ..*ctx
        };
        let target = &slots[index].id;
        let models = ctx.blocks(target).ok_or(CANCELLED)?;
        let latest = next.blocks(target).ok_or(CANCELLED)?;
        if models.len() != latest.len() || latest.iter().any(|m| !models.contains(m)) {
            return Err(CANCELLED);
        }
        let mut control = self.clone();
        if reason == SwitchReason::Limit {
            let live = held
                .iter()
                .find(|h| h.in_use && h.provider == ctx.provider.wire())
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
            .find(|h| h.provider == ctx.provider.wire() && h.in_use && h.usable)
            .map(|h| &h.account)
        else {
            self.waiting = Waiting::default();
            return Err(Wait::LoginChanged);
        };
        let now = ctx.now;
        let (p, out) = self.assess(ctx, current)?;
        let mut missing = Wait::NoLogin;
        // Without need, only the account the server chose. The rest are for when this one is out,
        // or has gone unread for so long that it might be.
        let needed = out || self.waiting.unread.is_some();
        let options = if p.paced && !needed { 1 } else { p.ranked.len() };
        let target = p.ranked.iter().take(options).find_map(|r| {
            if !ctx.offered(&r.observed_at)
                || ctx.blocked(&r.blocked_models)
                || (out && &r.account == current)
                || self.stopped.iter().any(|s| s.account == r.account)
            {
                return None;
            }
            if !held
                .iter()
                .any(|h| h.provider == p.provider && h.usable && h.account == r.account)
            {
                return None;
            }
            let i = slots
                .iter()
                .position(|s| s.provider == ctx.provider && s.id == r.account)?;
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
        let id = &slots[index].id;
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
        // The server already spaced this move out from the other machines'.
        if p.paced {
            return Ok(Some((index, SwitchReason::Fleet)));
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
    pub provider: Provider,
    pub now: i64,
    pub plan: Option<&'a AccountPlan>,
    /// The server is down and `plan` is the last one it gave.
    pub offline: bool,
    pub reading: Option<&'a QuotaReading>,
    pub stop: Option<(i64, Limit)>,
    pub models: &'a [String],
    pub delay: i64,
    pub latest: &'a dyn Fn() -> Option<(i64, AccountPlan, Option<QuotaReading>)>,
}

impl Tick<'_> {
    fn blocks(&self, target: &str) -> Option<&[String]> {
        let offer = self
            .plan?
            .providers
            .iter()
            .find(|p| p.provider == self.provider.wire())?;
        offer
            .ranked
            .iter()
            .find(|r| r.account == target)
            .map(|r| r.blocked_models.as_slice())
    }

    fn recent(&self, s: &str) -> bool {
        rfc3339_to_ms(s).is_some_and(|t| t >= self.now - 5 * MIN && t <= self.now + MIN)
    }

    /// An outage excuses an old figure. It never makes one new enough to clear a limit stop.
    fn offered(&self, s: &str) -> bool {
        self.offline || self.recent(s)
    }

    fn blocked(&self, models: &[String]) -> bool {
        models
            .iter()
            .any(|m| self.models.iter().any(|model| model.contains(m)))
    }
}

pub(super) struct Report {
    pub state: ProviderStatus,
    pub held: Vec<HeldAccount>,
}

impl AccountsDb<'_> {
    fn inventory(&self, provider: Provider, now: i64, inspect: bool) -> Result<Vec<HeldAccount>> {
        self.slots
            .iter()
            .filter(|s| s.provider == provider)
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
                        Err(e) if e == keychain::ERROR || s.checked_out => return Err(e),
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

    pub(super) fn auto_status(&self, only: Option<Provider>) -> String {
        use std::fmt::Write;
        let mut states = Controls::load(&self.root);
        let mut out = String::new();
        for provider in PROVIDERS
            .into_iter()
            .filter(|p| only.is_none_or(|one| one == *p))
        {
            let c = states.as_mut().ok().map(|pair| pair.get(provider));
            let label = match c.as_ref().map(|c| c.automation) {
                Some(Off) => "off",
                Some(On) => "on",
                Some(PausedByHand) => "paused by hand",
                None => "off (cannot read auto.json)",
            };
            let name = if provider == Provider::Claude {
                "Claude"
            } else {
                "Codex"
            };
            let _ = writeln!(out, "Automatic {name} switching: {label}");
            if provider == Provider::Codex {
                if let Some(m) = c.and_then(|c| c.last_switch.as_ref()) {
                    let _ = writeln!(
                        out,
                        "VS Code windows opened before {} keep the old account until reloaded.",
                        m.at
                    );
                }
            }
        }
        out
    }

    fn qualify(&self, provider: Provider, now: i64) -> Result<()> {
        let held = self.inventory(provider, now, true)?;
        if !held.iter().any(|h| h.usable && h.in_use) {
            return Err("Record the current login first.");
        }
        if !held.iter().any(|h| h.usable && !h.in_use) {
            return Err("Add another usable login first.");
        }
        if provider == Provider::Claude {
            let _locks = locks::Locks::take(&self.claude)?;
            switch::enable_dialog(&self.claude)?;
        }
        Ok(())
    }

    pub(super) fn auto(&self, action: Auto, only: Option<Provider>, now: i64) -> Result<()> {
        if !matches!(action, Auto::Status) {
            // Only turning both off may replace a file we cannot read.
            let mut states = match Controls::load(&self.root) {
                Err(_) if only.is_none() && matches!(action, Auto::Off) => Controls::default(),
                states => states?,
            };
            let mut changed = false;
            for provider in PROVIDERS
                .into_iter()
                .filter(|p| only.is_none_or(|one| one == *p))
            {
                let c = states.get(provider);
                if matches!(action, Auto::On) {
                    if let Err(err) = self.qualify(provider, now) {
                        if only.is_some() {
                            return Err(err);
                        }
                        println!("Skipped {}. {err}", provider.name());
                        continue;
                    }
                    c.automation = On;
                    if c.since == 0 {
                        c.since = now;
                    }
                } else {
                    c.automation = Off;
                }
                c.reset();
                changed = true;
            }
            if !changed {
                return Err("No provider has two usable logins.");
            }
            states.save(&self.root)?;
        }
        print!("{}", self.auto_status(only));
        Ok(())
    }

    pub(super) fn unavailable(&self, provider: Provider, now: i64) -> Result<Report> {
        let c = Control::load(&self.root, provider);
        Ok(Report {
            state: ProviderStatus {
                provider: provider.wire(),
                automation: c.automation,
                last_switch: c.last_switch,
                deferred: Some(Wait::Unavailable),
            },
            held: self.inventory(provider, now, false)?,
        })
    }

    #[cfg(test)]
    pub(super) fn tick(&mut self, ctx: &Tick<'_>) -> Result<Report> {
        self.tick_cached(ctx, &mut Cache::default())
    }

    pub(super) fn tick_cached(&mut self, ctx: &Tick<'_>, cache: &mut Cache) -> Result<Report> {
        let mut c = Control::load(&self.root, ctx.provider);
        let old = c.clone();
        let mut deferred = None;
        let on = c.automation == On;
        let reuse = on && cache.reusable(self, ctx.provider, ctx.now);
        let mut refresh = !reuse;
        let mut held = if reuse {
            cache.held.clone()
        } else {
            self.inventory(ctx.provider, ctx.now, on)?
        };
        if on {
            let mut choice = c.choose(ctx, &held, &self.slots);
            if reuse && matches!(choice, Ok(Some(_))) {
                refresh = true;
                held = self.inventory(ctx.provider, ctx.now, true)?;
                c = old.clone();
                choice = c.choose(ctx, &held, &self.slots);
            }
            match choice {
                Err(reason) => deferred = Some(reason),
                Ok(None) => (),
                Ok(Some((i, reason))) => {
                    c.save(&self.root, ctx.provider)?;
                    let slots = self.slots.clone();
                    let allowed = || c.check(ctx, &held, &slots, i, reason);
                    let attempt = switch::Attempt {
                        reason,
                        allowed: &allowed,
                    };
                    match allowed().and_then(|_| self.attempt(i, attempt, |_| ())) {
                        Ok(()) => c = Control::load(&self.root, ctx.provider),
                        Err(err)
                            if err == login::RENEWING
                                || (ctx.provider == Provider::Codex && err == locks::BUSY) =>
                        {
                            deferred = Some(Wait::Busy);
                        }
                        Err(err) => {
                            // A verified move can still be finishing cleanup. Its journal owns the decision.
                            if self.root.join(switch::journal(ctx.provider)).exists() {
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
                    held = self.inventory(ctx.provider, ctx.now, true)?;
                }
            }
            if c != old {
                c.save(&self.root, ctx.provider)?;
            }
        }
        if refresh {
            cache.refresh(self, ctx.provider, ctx.now, on, &held);
        }
        Ok(Report {
            state: ProviderStatus {
                provider: ctx.provider.wire(),
                automation: c.automation,
                last_switch: c.last_switch,
                deferred,
            },
            held,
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

    pub fn idle(&self, root: &Path, provider: Provider, now: i64) -> bool {
        !self.on
            && self.fresh(root, now)
            && self.control == stamp(&root.join(STATE))
            && !root.join(switch::journal(provider)).exists()
            && !root.join(STAGE).exists()
    }

    fn live(db: &AccountsDb<'_>, provider: Provider) -> [Stamp; 2] {
        let home = db.live(provider);
        [
            stamp(&home.credentials()),
            home.config.as_deref().and_then(stamp),
        ]
    }

    fn reusable(&self, db: &AccountsDb<'_>, provider: Provider, now: i64) -> bool {
        let slots = db.slots.iter().filter(|s| s.provider == provider);
        self.on
            && self.fresh(&db.root, now)
            && self.live == Self::live(db, provider)
            && self.held.len() == slots.clone().count()
            && self.held.iter().zip(slots).all(|(h, s)| {
                h.account == s.id
                    && h.in_use == s.checked_out
                    && (!h.usable
                        || h.login_expires_at
                            .as_deref()
                            .and_then(rfc3339_to_ms)
                            .is_none_or(|at| at > now))
            })
    }

    fn refresh(
        &mut self,
        db: &AccountsDb<'_>,
        provider: Provider,
        now: i64,
        on: bool,
        held: &[HeldAccount],
    ) {
        self.at = Some(now);
        self.on = on;
        self.index = stamp(&db.root.join(INDEX));
        self.control = stamp(&db.root.join(STATE));
        if on {
            self.live = Self::live(db, provider);
            self.held = held.to_vec();
        }
    }
}
