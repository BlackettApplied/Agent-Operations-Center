//! Snapshot delivery replaces the last offer. Only this thread touches the logins.
use super::{
    auto::{Tick, MIN},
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
    status: Option<AccountStatus>,
    plan: Option<AccountPlan>,
    version: i64,
    generation: u64,
    stop: Option<(String, i64, Limit)>,
    refresh: i64,
}

impl Mailbox {
    fn update(&mut self, response: Option<&SnapshotResponse>, now: i64) {
        let plan = response
            .filter(|r| r.role == Some(ObserverRole::Machine) && r.quota_enabled == Some(true))
            .and_then(|r| r.account_plan.as_ref())
            .filter(|p| {
                p.version >= self.version && rfc3339_to_ms(&p.expires_at).is_some_and(|t| t > now)
            });
        if let Some(p) = plan {
            self.version = p.version;
        }
        // A renewed offer with the same order may arrive during a slow CLI check.
        if plan.is_none() || self.plan.as_ref().map(|p| &p.providers) != plan.map(|p| &p.providers)
        {
            self.generation += 1;
        }
        self.plan = plan.cloned();
    }

    fn allowed(&self, generation: u64, now: i64) -> Result<i64> {
        if self.generation == generation
            && self
                .plan
                .as_ref()
                .and_then(|p| rfc3339_to_ms(&p.expires_at))
                .is_some_and(|t| t > now)
        {
            Ok(now)
        } else {
            Err(TRY_LATER)
        }
    }
}

pub(crate) struct Worker {
    shared: Arc<Mutex<Mailbox>>,
    wake: SyncSender<()>,
}

fn recent_models(data: &Path, now: i64) -> rusqlite::Result<Vec<String>> {
    use rusqlite::{Connection, OpenFlags};
    let db = Connection::open_with_flags(data.join("aoc.db"), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut stmt = db.prepare(
        "SELECT DISTINCT model FROM token_usage_buckets
        WHERE bucket_at_ms >= ?1 AND provider = 'claude_code' LIMIT 32",
    )?;
    let rows = stmt.query_map([now - 5 * MIN], |row| row.get(0))?;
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
        let shared = Arc::new(Mutex::new(Mailbox::default()));
        let worker = Self {
            shared: shared.clone(),
            wake,
        };
        let _ = std::thread::Builder::new()
            .name("accounts".into())
            .spawn(move || {
                let mut retry = 0;
                while rx.recv().is_ok() {
                    let now = now_ms();
                    if now < retry || !data.join("logins").is_dir() {
                        continue;
                    }
                    let (plan, generation, stop) = {
                        let m = shared.lock().unwrap();
                        (m.plan.clone(), m.generation, m.stop.clone())
                    };
                    let allowed = || shared.lock().unwrap().allowed(generation, now_ms());
                    let models = if plan.is_some() {
                        recent_models(&data, now).unwrap_or_default()
                    } else {
                        vec![]
                    };
                    let readings = quota::readings();
                    let mut ctx = Tick {
                        plan: plan.as_ref(),
                        now,
                        models: &models,
                        delay,
                        stop: None,
                        allowed: &allowed,
                        reading: readings
                            .iter()
                            .find(|q| q.provider == QuotaProvider::ClaudeCode),
                    };
                    let result = with_db(&data, true, |db| {
                        // A queued hook may outlive a manual change or journal recovery.
                        ctx.stop = stop.as_ref().and_then(|(id, at, kind)| {
                            db.slots
                                .iter()
                                .any(|s| {
                                    s.provider == Provider::Claude && s.checked_out && s.id == *id
                                })
                                .then_some((*at, *kind))
                        });
                        db.tick(&ctx).or_else(|_| {
                            retry = now_ms() + MIN;
                            db.unavailable(now)
                        })
                    });
                    let mut m = shared.lock().unwrap();
                    match result {
                        Ok(status) => {
                            if m.status.as_ref().and_then(|s| s.last_switch.as_ref())
                                != status.last_switch.as_ref()
                            {
                                m.update(None, now);
                            }
                            if status.deferred != Some(SwitchDeferred::Unavailable)
                                && m.stop == stop
                            {
                                m.stop = None;
                            }
                            m.status = Some(status);
                        }
                        Err(err) => {
                            retry = now_ms() + MIN;
                            if let Some(status) = &mut m.status {
                                status.deferred = Some(if err == BUSY {
                                    SwitchDeferred::Busy
                                } else {
                                    SwitchDeferred::Unavailable
                                });
                            }
                        }
                    }
                }
            });
        let _ = worker.wake.try_send(());
        worker
    }

    pub fn status(&self) -> Option<AccountStatus> {
        self.shared.lock().unwrap().status.clone()
    }

    pub fn update(&self, response: Option<&SnapshotResponse>) {
        self.shared.lock().unwrap().update(response, now_ms());
        let _ = self.wake.try_send(());
    }

    pub fn stopped(&self, at: i64, limit: Limit) {
        let mut m = self.shared.lock().unwrap();
        let now = now_ms();
        if now - at > 5 * MIN
            || at > now
            || m.status
                .as_ref()
                .is_none_or(|s| s.automation != AccountAutomation::On)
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
        self.shared.lock().unwrap().update(None, now_ms());
    }
}

#[test]
fn withdrawn_expired_or_older_plan_cancels_in_flight_work() {
    let mut mailbox = Mailbox::default();
    let mut reply: SnapshotResponse = serde_json::from_str(include_str!(
        "../../../../../fixtures/protocol/snapshot-response.json"
    ))
    .unwrap();
    let now = rfc3339_to_ms(&reply.received_at).unwrap();
    mailbox.update(Some(&reply), now);
    let generation = mailbox.generation;
    assert_eq!(mailbox.allowed(generation, now), Ok(now));
    assert!(mailbox.allowed(generation, now + 5 * MIN).is_err());
    mailbox.update(None, now);
    assert!(mailbox.allowed(generation, now).is_err());
    mailbox.update(Some(&reply), now);
    assert!(mailbox.allowed(generation, now).is_err());
    reply.quota_enabled = Some(false);
    mailbox.update(Some(&reply), now);
    assert!(mailbox.plan.is_none());
    reply.quota_enabled = Some(true);
    reply.account_plan.as_mut().unwrap().version -= 1;
    mailbox.update(Some(&reply), now);
    assert!(mailbox.plan.is_none());
}
