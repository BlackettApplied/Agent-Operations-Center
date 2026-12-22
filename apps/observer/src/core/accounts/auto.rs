use super::*;
use aoc_protocol::wire::{AccountPlan, AccountStatus, HeldAccount, ProviderPlan, QuotaReading};
use AccountAutomation::{Off, On, PausedByHand};
use SwitchDeferred as Wait;

pub(super) const MIN: i64 = 60_000;
const STATE: &str = "auto.json";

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
    pending: Option<(String, i64)>,
    unread: Option<i64>,
    stopped: Vec<Stop>,
    retry_at: i64,
    failures: u32,
    refused: Option<(String, i64)>,
    last_switch: Option<AccountSwitch>,
    deferred: Option<Wait>,
}

impl Control {
    pub fn load(root: &Path) -> Result<Self> {
        Ok(files::json(&root.join(STATE))?.unwrap_or_default())
    }

    fn save(&self, root: &Path) -> Result<()> {
        files::save(&root.join(STATE), self)
    }

    pub fn label(&self) -> &'static str {
        match self.automation {
            Off => "off",
            On => "on",
            PausedByHand => "paused by hand",
        }
    }

    fn reset(&mut self) {
        self.pending = None;
        self.unread = None;
        self.refused = None;
        self.retry_at = 0;
        self.failures = 0;
        self.deferred = None;
    }

    pub fn pause(root: &Path) -> Result<()> {
        let mut c = Self::load(root)?;
        if c.automation == On {
            c.reset();
            c.automation = PausedByHand;
            c.save(root)?;
        }
        Ok(())
    }

    // Journal recovery can reach the commit decision more than once.
    pub fn commit(root: &Path, movement: &AccountSwitch) -> Result<()> {
        let mut c = Self::load(root)?;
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
        if p.version < self.version || p.version <= 0 || rfc3339_to_ms(&p.expires_at)? <= now {
            return None;
        }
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

    fn choose(
        &mut self,
        ctx: &Tick<'_>,
        held: &[HeldAccount],
        current: &str,
    ) -> std::result::Result<Option<(usize, SwitchReason)>, Wait> {
        let now = ctx.now;
        let reading = ctx.reading.filter(|q| q.account == current);
        if let Some((at, kind)) = ctx.stop {
            self.stop(current, at, kind, reading);
        }
        let Some(p) = self.accept(ctx.plan, now) else {
            self.pending = None;
            return Err(Wait::NoPlan);
        };
        let blocked = |models: &[String]| {
            models
                .iter()
                .any(|m| ctx.models.iter().any(|model| model.contains(m)))
        };
        let recent =
            |s: &str| rfc3339_to_ms(s).is_some_and(|t| t >= now - 5 * MIN && t <= now + MIN);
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
                        && !blocked(&r.blocked_models)
                        && rfc3339_to_ms(&r.observed_at).is_some_and(|t| t > s.at && t <= now)
                })
        });
        // An in-flight response can still describe the account we just left.
        let out = (p.current_out && live.is_none())
            || (local_out && local_at >= live.and_then(|r| rfc3339_to_ms(&r.observed_at)))
            || self.stopped.iter().any(|s| s.account == current)
            || live.is_some_and(|r| blocked(&r.blocked_models));
        if live.is_some() || out {
            self.unread = None;
        } else if now - *self.unread.get_or_insert(now) < 30 * MIN {
            return Err(Wait::NoPlan);
        }
        let target = p.ranked.iter().find_map(|r| {
            if !recent(&r.observed_at)
                || blocked(&r.blocked_models)
                || (out && r.account == current)
                || self.stopped.iter().any(|s| s.account == r.account)
            {
                return None;
            }
            held.iter()
                .position(|h| h.provider == p.provider && h.usable && h.account == r.account)
        });
        let Some(index) = target else {
            self.pending = None;
            return Err(Wait::NoLogin);
        };
        let id = &held[index].account;
        if id == current {
            self.pending = None;
            return Ok(None);
        }
        if self.moves.iter().filter(|t| **t > now - 60 * MIN).count() >= 2 {
            return Err(Wait::HourlyCap);
        }
        if out {
            return Ok(Some((index, SwitchReason::Limit)));
        }
        if self.pending.as_ref().is_none_or(|(key, _)| key != id) {
            self.pending = Some((id.clone(), now));
        }
        if now - self.since < 30 * MIN {
            return Err(Wait::Dwell);
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|(_, at)| now - at < ctx.delay)
        {
            return Err(Wait::Delay);
        }
        Ok(Some((index, SwitchReason::Fleet)))
    }
}

pub(super) struct Tick<'a> {
    pub now: i64,
    pub plan: Option<&'a AccountPlan>,
    pub reading: Option<&'a QuotaReading>,
    pub stop: Option<(i64, Limit)>,
    pub models: &'a [String],
    pub delay: i64,
    pub allowed: &'a dyn Fn() -> Result<i64>,
}

impl AccountsDb<'_> {
    fn inventory(&self, now: i64, inspect: bool) -> Result<Vec<HeldAccount>> {
        self.slots
            .iter()
            .map(|s| {
                let mut expires = s.expires.clone();
                let mut usable = !s.needs_sign_in && s.replaces_live.is_none();
                if inspect {
                    let who = if s.checked_out {
                        self.storage
                            .load(self.live(s.provider))
                            .and_then(|l| l.identity(s.provider))
                    } else {
                        self.parked_identity(s)
                    };
                    let who = if s.provider == Provider::Claude {
                        who?
                    } else {
                        who.unwrap_or_default()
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
        let mut c = Control::load(&self.root)?;
        if !matches!(action, Auto::Status) {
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
        println!("Automatic Claude switching: {}", c.label());
        Ok(())
    }

    pub(super) fn unavailable(&self, now: i64) -> Result<AccountStatus> {
        let c = Control::load(&self.root)?;
        Ok(AccountStatus {
            automation: c.automation,
            held: self.inventory(now, false)?,
            last_switch: c.last_switch,
            deferred: Some(Wait::Unavailable),
        })
    }

    pub(super) fn tick(&mut self, ctx: &Tick<'_>) -> Result<AccountStatus> {
        let mut c = Control::load(&self.root)?;
        let old = c.clone();
        let mut held = self.inventory(ctx.now, c.automation == On)?;
        if c.automation == On {
            let live = held
                .iter()
                .find(|h| h.provider == Provider::Claude.wire() && h.in_use);
            let choice = match live {
                Some(h) if h.usable => c.choose(ctx, &held, &h.account),
                _ => Err(Wait::LoginChanged),
            };
            match choice {
                Err(reason) => c.deferred = Some(reason),
                Ok(None) => c.deferred = None,
                Ok(Some((i, reason))) if ctx.now >= c.retry_at => {
                    c.save(&self.root)?;
                    (ctx.allowed)()?;
                    let attempt = switch::Attempt {
                        reason,
                        allowed: ctx.allowed,
                    };
                    match self.attempt(i, attempt, |_| ()) {
                        Ok(()) => c = Control::load(&self.root)?,
                        Err(err) => {
                            // A verified move can still be finishing cleanup. Its journal owns the decision.
                            if self.root.join("switch.json").exists() {
                                return Err(err);
                            }
                            c.deferred = Some(if err == CHANGED {
                                Wait::LoginChanged
                            } else {
                                Wait::Verification
                            });
                            let finished = (ctx.allowed)();
                            let at = finished.unwrap_or(ctx.now);
                            let name = self.slots[i].name();
                            if err == SIGNED_OUT && finished.is_ok() {
                                if c.refused
                                    .as_ref()
                                    .is_some_and(|(key, first)| *key == name && at - first >= MIN)
                                {
                                    self.slots[i].needs_sign_in = true;
                                    self.save()?;
                                    c.refused = None;
                                } else {
                                    c.refused = Some((name, at));
                                }
                            }
                            c.retry_at = at + MIN * (1 << c.failures.min(4));
                            c.failures = c.failures.saturating_add(1);
                        }
                    }
                    held = self.inventory(ctx.now, true)?;
                }
                Ok(Some(_)) => c.deferred = Some(Wait::Verification),
            }
            if c != old {
                c.save(&self.root)?;
            }
        }
        Ok(AccountStatus {
            automation: c.automation,
            held,
            last_switch: c.last_switch,
            deferred: c.deferred,
        })
    }
}
