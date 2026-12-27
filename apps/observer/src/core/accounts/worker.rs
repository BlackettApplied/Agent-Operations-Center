//! Snapshot delivery replaces the last offer. Only this thread touches the logins.
use super::{
    auto::{Cache, Report, Tick, MIN, PROVIDERS},
    *,
};
use aoc_protocol::{
    wire::{AccountPlan, AccountStatus, RankedAccount, SnapshotResponse},
    ObserverRole, QuotaProvider,
};
use std::sync::{
    mpsc::{sync_channel, SyncSender},
    Arc, Mutex,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Limit {
    Refresh,
    Usage,
    Week,
    Session,
}

/// How long the server must be silent before a machine relies on the last plan it was given.
const SILENT: i64 = 5 * MIN;
/// After this the other accounts have probably changed too much.
const KEEP: i64 = 12 * 60 * MIN;

/// The last plan, kept for an outage.
#[derive(Clone)]
struct Kept {
    plan: AccountPlan,
    at: i64,
    /// Accounts this machine has left since.
    left: Vec<String>,
}

#[derive(Default)]
struct Mailbox {
    status: Option<Report>,
    plan: Option<AccountPlan>,
    kept: Option<Kept>,
    silent: Option<i64>,
    version: i64,
    epoch: u64,
    stop: Option<(String, i64, Limit)>,
    refresh: i64,
}

impl Mailbox {
    fn publish(&mut self, status: Report) {
        if self.status.as_ref().is_none_or(|old| {
            old.state.automation != status.state.automation
                || old.state.last_switch != status.state.last_switch
                || old.held != status.held
        }) {
            self.epoch += 1;
            self.plan = None;
        }
        let before = self.live().cloned();
        self.status = Some(status);
        if let (Some(kept), Some(before)) = (&mut self.kept, before) {
            if self.status.as_ref().and_then(live) != Some(&before) {
                kept.left.push(before);
            }
        }
    }

    /// Stop whatever is under way. A heartbeat already on its way must not bring the plan back.
    fn cancel(&mut self) {
        self.plan = None;
        self.epoch += 1;
    }

    fn live(&self) -> Option<&String> {
        self.status.as_ref().and_then(live)
    }

    fn reply(
        &mut self,
        provider: Provider,
        epoch: u64,
        response: Option<&SnapshotResponse>,
        now: i64,
    ) {
        if response.is_some() {
            self.silent = None;
            self.kept = None;
        } else {
            self.silent.get_or_insert(now);
        }
        if self.epoch != epoch {
            return;
        }
        self.plan = response
            .filter(|r| r.role == Some(ObserverRole::Machine) && r.quota_enabled == Some(true))
            .and_then(|r| local_plan(r, now, provider))
            .filter(|p| p.version >= self.version);
        if let Some(p) = &self.plan {
            self.version = p.version;
            // Only a server that plans each machine separately gives each its own fallbacks.
            self.kept = p
                .providers
                .first()
                .is_some_and(|offer| offer.paced)
                .then(|| Kept { plan: p.clone(), at: now, left: vec![] });
        }
    }

    /// The plan to follow now, and whether it is only the one kept for an outage.
    fn offer(&self, now: i64) -> Option<(AccountPlan, bool)> {
        match &self.plan {
            Some(plan) => Some((plan.clone(), false)),
            None => self.offline(now).map(|plan| (plan, true)),
        }
    }

    /// The server is down, so stay on this account until it runs out, then try this machine's own
    /// fallbacks in order. Each machine has a different list, and never returns to one it has left.
    fn offline(&self, now: i64) -> Option<AccountPlan> {
        use crate::outbox::time::ms_to_rfc3339_utc;
        let Kept { mut plan, at, left } = self.kept.clone()?;
        if now - self.silent? < SILENT || now - at > KEEP {
            return None;
        }
        let live = self.live()?;
        let offer = plan.providers.first_mut()?;
        // Old limits say nothing about the account in use. This machine's own readings and stops do.
        let here = RankedAccount {
            account: live.clone(),
            blocked_models: vec![],
            observed_at: ms_to_rfc3339_utc(at),
        };
        offer.ranked.retain(|r| &r.account != live && !left.contains(&r.account));
        offer.ranked.insert(0, here);
        offer.current_out = false;
        offer.paced = true;
        offer.leave_at = None;
        plan.expires_at = ms_to_rfc3339_utc(now + 5 * MIN);
        Some(plan)
    }
}

fn live(status: &Report) -> Option<&String> {
    status.held.iter().find(|h| h.in_use).map(|h| &h.account)
}

pub(super) fn local_plan(
    response: &SnapshotResponse,
    now: i64,
    provider: Provider,
) -> Option<AccountPlan> {
    use crate::outbox::time::ms_to_rfc3339_utc;
    let mut plan = response.account_plan.clone()?;
    let offset = now - rfc3339_to_ms(&response.received_at)?;
    let expiry = rfc3339_to_ms(&plan.expires_at)? + offset;
    if expiry <= now || plan.version <= 0 {
        return None;
    }
    // The version is an ordering key. Only timestamps belong on this machine's clock.
    plan.expires_at = ms_to_rfc3339_utc(expiry);
    plan.providers.retain(|p| p.provider == provider.wire());
    for r in &mut plan.providers.first_mut()?.ranked {
        r.observed_at = ms_to_rfc3339_utc(rfc3339_to_ms(&r.observed_at)? + offset);
    }
    Some(plan)
}

fn local_reading(provider: Provider) -> Option<aoc_protocol::wire::QuotaReading> {
    quota::readings()
        .into_iter()
        .find(|q| q.provider == QuotaProvider::from(provider.wire()))
}

pub(crate) struct Worker {
    shared: Arc<Mutex<[Mailbox; 2]>>,
    wake: SyncSender<()>,
}

fn recent_models(data: &Path, now: i64, provider: Provider) -> rusqlite::Result<Vec<String>> {
    use rusqlite::{Connection, OpenFlags};
    let db = Connection::open_with_flags(data.join("aoc.db"), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(std::time::Duration::from_millis(50))?;
    let mut stmt = db.prepare(
        "SELECT DISTINCT model FROM token_usage_buckets
        WHERE bucket_at_ms BETWEEN ?1 AND ?2 AND provider = ?3 LIMIT 32",
    )?;
    let provider = QuotaProvider::from(provider.wire());
    let rows = stmt.query_map(
        rusqlite::params![now - 5 * MIN, now + MIN, provider.as_str()],
        |row| row.get(0),
    )?;
    rows.collect()
}

pub(super) fn delay(machine: &str) -> i64 {
    let key = login::digest(machine.as_bytes());
    i64::from_str_radix(&key[..8], 16).unwrap() % (5 * MIN + 1)
}

impl Worker {
    pub fn start(data: &Path, machine: &str) -> Self {
        let data = data.to_owned();
        let delay = delay(machine);
        let (wake, rx) = sync_channel(1);
        let shared = Arc::new(Mutex::new(PROVIDERS.map(|_| Mailbox::default())));
        let worker = Self {
            shared: shared.clone(),
            wake,
        };
        let _ = std::thread::Builder::new()
            .name("accounts".into())
            .spawn(move || {
                let root = data.join("logins");
                let mut workers = PROVIDERS.map(|_| (Cache::default(), 0));
                while rx.recv().is_ok() {
                    if !root.is_dir() {
                        continue;
                    }
                    for (i, provider) in PROVIDERS.into_iter().enumerate() {
                        let (cache, retry) = &mut workers[i];
                        let now = now_ms();
                        if now < *retry || cache.idle(&root, provider, now) {
                            continue;
                        }
                        let (offer, reported, stop) = {
                            let m = &shared.lock().unwrap()[i];
                            (m.offer(now), m.live().cloned(), m.stop.clone())
                        };
                        let (plan, offline) = offer.unzip();
                        let offline = offline == Some(true);
                        let latest = || {
                            let now = now_ms();
                            let (plan, down) = shared.lock().unwrap()[i].offer(now)?;
                            // The server came back or went away meanwhile: decide again.
                            (down == offline).then(|| (now, plan, local_reading(provider)))
                        };
                        let models = if plan.is_some() {
                            recent_models(&data, now, provider).unwrap_or_default()
                        } else {
                            vec![]
                        };
                        let reading = local_reading(provider);
                        let result = with_db(&data, Some(provider), |db| {
                            let live = db
                                .slots
                                .iter()
                                .find(|s| s.provider == provider && s.checked_out);
                            let mut ctx = Tick {
                                provider,
                                plan: plan
                                    .as_ref()
                                    .filter(|_| live.map(|s| &s.id) == reported.as_ref()),
                                offline,
                                now,
                                models: &models,
                                delay,
                                stop: None,
                                latest: &latest,
                                reading: reading.as_ref(),
                            };
                            // A queued hook may outlive a manual change or journal recovery.
                            ctx.stop = stop.as_ref().and_then(|(id, at, kind)| {
                                (live.map(|s| &s.id) == Some(id)).then_some((*at, *kind))
                            });
                            db.tick_cached(&ctx, cache).or_else(|_| {
                                *cache = Cache::default();
                                *retry = now_ms() + MIN;
                                db.unavailable(provider, now)
                            })
                        });
                        let m = &mut shared.lock().unwrap()[i];
                        match result {
                            Ok(status) => {
                                if status.state.deferred != Some(SwitchDeferred::Unavailable)
                                    && m.stop == stop
                                {
                                    m.stop = None;
                                }
                                m.publish(status);
                            }
                            Err(err) => {
                                *retry = now_ms() + MIN;
                                if let Some(status) = &mut m.status {
                                    status.state.deferred = Some(if err == BUSY {
                                        SwitchDeferred::Busy
                                    } else {
                                        SwitchDeferred::Unavailable
                                    });
                                }
                            }
                        }
                    }
                }
            });
        let _ = worker.wake.try_send(());
        worker
    }

    pub fn status(&self) -> ([u64; 2], Option<AccountStatus>) {
        let boxes = self.shared.lock().unwrap();
        let epochs = boxes.each_ref().map(|m| m.epoch);
        let mut status = AccountStatus {
            providers: vec![],
            held: vec![],
            paced: true,
        };
        for report in boxes.iter().filter_map(|m| m.status.as_ref()) {
            status.providers.push(report.state.clone());
            status.held.extend_from_slice(&report.held);
        }
        (epochs, (!status.providers.is_empty()).then_some(status))
    }

    pub fn reply(&self, epochs: [u64; 2], response: Option<&SnapshotResponse>) {
        let now = now_ms();
        let mut boxes = self.shared.lock().unwrap();
        for (i, provider) in PROVIDERS.into_iter().enumerate() {
            boxes[i].reply(provider, epochs[i], response, now);
        }
        let _ = self.wake.try_send(());
    }

    pub fn cancel(&self) {
        for m in self.shared.lock().unwrap().iter_mut() {
            m.cancel();
        }
        let _ = self.wake.try_send(());
    }

    /// The server turned this machine away, or the daemon is stopping: no plan applies any more.
    pub fn forget(&self) {
        for m in self.shared.lock().unwrap().iter_mut() {
            m.kept = None;
            m.cancel();
        }
        let _ = self.wake.try_send(());
    }

    pub fn stopped(&self, at: i64, limit: Limit) {
        let m = &mut self.shared.lock().unwrap()[Provider::Claude as usize];
        let now = now_ms();
        if now - at > 5 * MIN
            || at > now
            || m.status
                .as_ref()
                .is_none_or(|s| s.state.automation != AccountAutomation::On)
        {
            return;
        }
        if now >= m.refresh {
            m.refresh = now + MIN;
            quota::request_refresh();
        }
        if limit != Limit::Refresh {
            m.stop = m.status.as_ref().and_then(|s| {
                s.held
                    .iter()
                    .find(|h| h.provider == Provider::Claude.wire() && h.in_use)
                    .map(|h| (h.account.clone(), at, limit))
            });
            let _ = self.wake.try_send(());
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        for m in self.shared.lock().unwrap().iter_mut() {
            m.plan = None;
            m.kept = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outbox::time::ms_to_rfc3339_utc as iso;
    use aoc_protocol::wire::HeldAccount;

    fn response() -> SnapshotResponse {
        serde_json::from_str(include_str!(
            "../../../../../fixtures/protocol/snapshot-response.json"
        ))
        .unwrap()
    }

    #[test]
    fn withdrawn_disabled_expired_or_older_plan_is_not_installed() {
        let mut m = Mailbox::default();
        let mut reply = response();
        let now = rfc3339_to_ms(&reply.received_at).unwrap();
        m.reply(Provider::Claude, 0, Some(&reply), now);
        assert!(m.plan.is_some());
        m.reply(Provider::Claude, 0, None, now);
        assert!(m.plan.is_none());
        reply.quota_enabled = Some(false);
        m.reply(Provider::Claude, 0, Some(&reply), now);
        assert!(m.plan.is_none());
        reply.quota_enabled = Some(true);
        reply.account_plan.as_mut().unwrap().version -= 1;
        m.reply(Provider::Claude, 0, Some(&reply), now);
        assert!(m.plan.is_none());
        reply.account_plan.as_mut().unwrap().version += 2;
        reply.received_at = iso(now + 5 * MIN);
        m.reply(Provider::Claude, 0, Some(&reply), now);
        assert!(m.plan.is_none());
    }

    #[test]
    fn an_outage_leaves_this_machine_its_own_fallbacks() {
        let live = |account: &str| Report {
            state: aoc_protocol::wire::ProviderStatus {
                provider: Provider::Claude.wire(),
                automation: AccountAutomation::On,
                last_switch: None,
                deferred: None,
            },
            held: vec![HeldAccount {
                provider: Provider::Claude.wire(),
                account: account.into(),
                usable: true,
                in_use: true,
                login_expires_at: None,
            }],
        };
        let order = |m: &Mailbox, now: i64| -> Option<Vec<String>> {
            let (p, _) = m.offer(now)?;
            assert!(rfc3339_to_ms(&p.expires_at).unwrap() > now);
            Some(p.providers[0].ranked.iter().map(|r| r.account.clone()).collect())
        };
        let mut reply = response();
        let now = rfc3339_to_ms(&reply.received_at).unwrap();
        let ranked = &mut reply.account_plan.as_mut().unwrap().providers[0].ranked;
        *ranked = ["alpha", "beta", "gamma"]
            .map(|id| RankedAccount {
                account: id.into(),
                blocked_models: vec!["opus".into()],
                ..ranked[0].clone()
            })
            .into();
        let mut m = Mailbox::default();
        m.publish(live("alpha"));
        m.reply(Provider::Claude, m.epoch, Some(&reply), now);
        assert_eq!(order(&m, now).unwrap().len(), 3);

        // A short gap means nothing. A failed event batch cancels the plan too.
        m.reply(Provider::Claude, m.epoch, None, now);
        assert!(m.offer(now + SILENT - 1).is_none());
        m.epoch += 1;
        m.reply(Provider::Claude, 0, None, now + MIN);
        let (p, offline) = m.offer(now + SILENT).unwrap();
        assert!(offline && p.providers[0].paced && !p.providers[0].current_out);
        assert_eq!(p.providers[0].leave_at, None);
        // An old model limit still rules out other accounts, but not the one in use.
        let blocked = p.providers[0].ranked.iter().map(|r| r.blocked_models.len());
        assert_eq!(blocked.collect::<Vec<_>>(), [0, 1, 1]);
        // The figures keep their real age, so they can never outdate a limit stop.
        assert_eq!(p.providers[0].ranked[0].observed_at, iso(now));
        assert_eq!(order(&m, now + SILENT).unwrap(), ["alpha", "beta", "gamma"]);

        // It never returns to an account it left, and an unlisted one still has the whole list.
        m.publish(live("beta"));
        assert_eq!(order(&m, now + SILENT).unwrap(), ["beta", "gamma"]);
        m.publish(live("full"));
        assert_eq!(order(&m, now + SILENT).unwrap(), ["full", "gamma"]);
        assert!(m.offer(now + KEEP).is_some());
        assert!(m.offer(now + KEEP + 1).is_none());

        // The server had asked for beta when it went down, and this machine is still on alpha.
        let ranked = &mut reply.account_plan.as_mut().unwrap().providers[0].ranked;
        ranked.rotate_left(1);
        m.publish(live("alpha"));
        m.reply(Provider::Claude, m.epoch, Some(&reply), now);
        m.reply(Provider::Claude, m.epoch, None, now);
        assert_eq!(order(&m, now + SILENT).unwrap(), ["alpha", "beta", "gamma"]);

        // An older server gives every machine the same list, which is no use in an outage.
        reply.account_plan.as_mut().unwrap().providers[0].paced = false;
        m.reply(Provider::Claude, m.epoch, Some(&reply), now);
        assert!(m.plan.is_some() && m.kept.is_none());
        reply.account_plan.as_mut().unwrap().providers[0].paced = true;
        m.reply(Provider::Claude, m.epoch, Some(&reply), now);
        assert!(m.kept.is_some());

        // Any answer ends the outage, even one without a plan.
        reply.account_plan = None;
        m.reply(Provider::Claude, m.epoch, Some(&reply), now + MIN);
        m.reply(Provider::Claude, m.epoch, None, now + 2 * MIN);
        assert!(m.offer(now + 2 * SILENT).is_none());
    }

    #[test]
    fn only_models_used_in_the_last_few_minutes_count() {
        let dir = std::env::temp_dir().join(format!("aoc-models-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let now = 1_800_000_000_000;
        let db = rusqlite::Connection::open(dir.join("aoc.db")).unwrap();
        db.execute_batch(
            "DROP TABLE IF EXISTS token_usage_buckets;
            CREATE TABLE token_usage_buckets (bucket_at_ms INTEGER, provider TEXT, model TEXT);",
        )
        .unwrap();
        // A clock that ran ahead can leave a bucket dated tomorrow.
        for (age, model) in [(6, "old"), (1, "current"), (-24 * 60, "tomorrow")] {
            db.execute(
                "INSERT INTO token_usage_buckets VALUES (?1, 'claude_code', ?2)",
                rusqlite::params![now - age * MIN, model],
            )
            .unwrap();
        }
        drop(db);
        assert_eq!(recent_models(&dir, now, Provider::Claude).unwrap(), ["current"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_change_on_one_provider_keeps_the_other_snapshot_valid() {
        let (wake, _rx) = sync_channel(1);
        let worker = Worker {
            shared: Arc::new(Mutex::new(PROVIDERS.map(|_| Mailbox::default()))),
            wake,
        };
        let mut reply = response();
        let plans = &mut reply.account_plan.as_mut().unwrap().providers;
        let mut codex = plans[0].clone();
        codex.provider = Provider::Codex.wire();
        plans.push(codex);
        let (before, _) = worker.status();
        worker.shared.lock().unwrap()[0].epoch += 1;
        worker.reply(before, Some(&reply));
        {
            let boxes = worker.shared.lock().unwrap();
            assert!(boxes[0].plan.is_none());
            assert_eq!(
                boxes[1].plan.as_ref().unwrap().providers[0].provider,
                Provider::Codex.wire()
            );
        }
        reply.account_plan.as_mut().unwrap().providers.pop();
        let (after, _) = worker.status();
        worker.reply(after, Some(&reply));
        let boxes = worker.shared.lock().unwrap();
        assert!(boxes[0].plan.is_some());
        assert!(boxes[1].plan.is_none());
        drop(boxes);
        let (sent, _) = worker.status();
        worker.cancel();
        worker.reply(sent, Some(&reply));
        assert!(worker.shared.lock().unwrap()[0].plan.is_none(), "a late reply undid the cancel");
        worker.shared.lock().unwrap()[0].kept =
            reply.account_plan.clone().map(|plan| Kept { plan, at: 0, left: vec![] });
        worker.cancel();
        assert!(worker.shared.lock().unwrap()[0].kept.is_some());
        worker.forget();
        assert!(worker.shared.lock().unwrap()[0].kept.is_none());
    }

    #[test]
    fn late_current_out_belongs_only_to_the_snapshot_that_requested_it() {
        let mut m = Mailbox::default();
        let status = |account: &str| Report {
            state: aoc_protocol::wire::ProviderStatus {
                provider: Provider::Claude.wire(),
                automation: AccountAutomation::On,
                last_switch: None,
                deferred: None,
            },
            held: vec![HeldAccount {
                provider: Provider::Claude.wire(),
                account: account.into(),
                usable: true,
                in_use: true,
                login_expires_at: None,
            }],
        };
        m.publish(status("alpha"));
        let before = m.epoch;
        let mut reply = response();
        reply.account_plan.as_mut().unwrap().providers[0].current_out = true;
        let now = rfc3339_to_ms(&reply.received_at).unwrap();
        m.publish(status("beta"));
        m.reply(Provider::Claude, before, Some(&reply), now);
        assert!(m.plan.is_none());
        let after = m.epoch;
        m.publish(status("beta"));
        m.reply(Provider::Claude, after, Some(&reply), now);
        assert!(m.plan.is_some());
        m.reply(Provider::Claude, before, None, now);
        assert!(m.plan.is_some());
        m.publish(status("alpha"));
        m.reply(Provider::Claude, before, Some(&reply), now);
        assert!(m.plan.is_none());
    }
}
