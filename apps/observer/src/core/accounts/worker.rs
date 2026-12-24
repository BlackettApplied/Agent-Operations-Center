//! Snapshot delivery replaces the last offer. Only this thread touches the logins.
use super::{
    auto::{Cache, Report, Tick, MIN, PROVIDERS},
    *,
};
use aoc_protocol::{
    wire::{AccountPlan, AccountStatus, SnapshotResponse},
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

#[derive(Default)]
struct Mailbox {
    status: Option<Report>,
    plan: Option<AccountPlan>,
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
        self.status = Some(status);
    }

    fn reply(
        &mut self,
        provider: Provider,
        epoch: u64,
        response: Option<&SnapshotResponse>,
        now: i64,
    ) {
        if self.epoch != epoch {
            return;
        }
        self.plan = response
            .filter(|r| r.role == Some(ObserverRole::Machine) && r.quota_enabled == Some(true))
            .and_then(|r| local_plan(r, now, provider))
            .filter(|p| p.version >= self.version);
        if let Some(p) = &self.plan {
            self.version = p.version;
        }
    }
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
        WHERE bucket_at_ms >= ?1 AND provider = ?2 LIMIT 32",
    )?;
    let rows = stmt.query_map(
        rusqlite::params![now - 5 * MIN, QuotaProvider::from(provider.wire()).as_str()],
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
                        let (plan, reported, stop) = {
                            let m = &shared.lock().unwrap()[i];
                            let live = m
                                .status
                                .as_ref()
                                .and_then(|s| s.held.iter().find(|h| h.in_use));
                            (
                                m.plan.clone(),
                                live.map(|h| h.account.clone()),
                                m.stop.clone(),
                            )
                        };
                        let latest = || {
                            let plan = shared.lock().unwrap()[i].plan.clone()?;
                            Some((now_ms(), plan, local_reading(provider)))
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
            m.plan = None;
            // A heartbeat already on its way must not bring the plan back.
            m.epoch += 1;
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
