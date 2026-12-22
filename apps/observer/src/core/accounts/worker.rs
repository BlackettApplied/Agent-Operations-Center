//! Snapshot delivery replaces the last offer. Only this thread touches the logins.
use super::{
    auto::{Cache, Tick, MIN},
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
    epoch: u64,
    stop: Option<(String, i64, Limit)>,
    refresh: i64,
}

impl Mailbox {
    fn publish(&mut self, status: AccountStatus) {
        if self.status.as_ref().is_none_or(|old| {
            old.automation != status.automation
                || old.last_switch != status.last_switch
                || old.held != status.held
        }) {
            self.epoch += 1;
            self.plan = None;
        }
        self.status = Some(status);
    }

    fn reply(&mut self, epoch: u64, response: Option<&SnapshotResponse>, now: i64) {
        if self.epoch != epoch {
            return;
        }
        self.plan = response
            .filter(|r| r.role == Some(ObserverRole::Machine) && r.quota_enabled == Some(true))
            .and_then(|r| local_plan(r, now))
            .filter(|p| p.version >= self.version);
        if let Some(p) = &self.plan {
            self.version = p.version;
        }
    }
}

pub(super) fn local_plan(response: &SnapshotResponse, now: i64) -> Option<AccountPlan> {
    use crate::outbox::time::ms_to_rfc3339_utc;
    let mut plan = response.account_plan.clone()?;
    let offset = now - rfc3339_to_ms(&response.received_at)?;
    let expiry = rfc3339_to_ms(&plan.expires_at)? + offset;
    if expiry <= now || plan.version <= 0 {
        return None;
    }
    // The version is an ordering key. Only timestamps belong on this machine's clock.
    plan.expires_at = ms_to_rfc3339_utc(expiry);
    plan.providers
        .retain(|p| p.provider == Provider::Claude.wire());
    for r in &mut plan.providers.first_mut()?.ranked {
        r.observed_at = ms_to_rfc3339_utc(rfc3339_to_ms(&r.observed_at)? + offset);
    }
    Some(plan)
}

fn local_reading() -> Option<aoc_protocol::wire::QuotaReading> {
    quota::readings()
        .into_iter()
        .find(|q| q.provider == QuotaProvider::ClaudeCode)
}

pub(crate) struct Worker {
    shared: Arc<Mutex<Mailbox>>,
    wake: SyncSender<()>,
}

fn recent_models(data: &Path, now: i64) -> rusqlite::Result<Vec<String>> {
    use rusqlite::{Connection, OpenFlags};
    let db = Connection::open_with_flags(data.join("aoc.db"), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(std::time::Duration::from_millis(50))?;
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
                let root = data.join("logins");
                let mut cache = Cache::default();
                let mut retry = 0;
                while rx.recv().is_ok() {
                    let now = now_ms();
                    if now < retry || !root.is_dir() || cache.idle(&root, now) {
                        continue;
                    }
                    let (plan, reported, stop) = {
                        let m = shared.lock().unwrap();
                        let live = m.status.as_ref().and_then(|s| {
                            s.held
                                .iter()
                                .find(|h| h.provider == Provider::Claude.wire() && h.in_use)
                        });
                        (
                            m.plan.clone(),
                            live.map(|h| h.account.clone()),
                            m.stop.clone(),
                        )
                    };
                    let latest = || {
                        let plan = shared.lock().unwrap().plan.clone()?;
                        Some((now_ms(), plan, local_reading()))
                    };
                    let models = if plan.is_some() {
                        recent_models(&data, now).unwrap_or_default()
                    } else {
                        vec![]
                    };
                    let reading = local_reading();
                    let result = with_db(&data, true, |db| {
                        let live = db
                            .slots
                            .iter()
                            .find(|s| s.provider == Provider::Claude && s.checked_out);
                        let mut ctx = Tick {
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
                        db.tick_cached(&ctx, &mut cache).or_else(|_| {
                            cache = Cache::default();
                            retry = now_ms() + MIN;
                            db.unavailable(now)
                        })
                    });
                    let mut m = shared.lock().unwrap();
                    match result {
                        Ok(status) => {
                            if status.deferred != Some(SwitchDeferred::Unavailable)
                                && m.stop == stop
                            {
                                m.stop = None;
                            }
                            m.publish(status);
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

    pub fn status(&self) -> (u64, Option<AccountStatus>) {
        let m = self.shared.lock().unwrap();
        (m.epoch, m.status.clone())
    }

    pub fn reply(&self, epoch: u64, response: Option<&SnapshotResponse>) {
        self.shared.lock().unwrap().reply(epoch, response, now_ms());
        let _ = self.wake.try_send(());
    }

    pub fn cancel(&self) {
        self.shared.lock().unwrap().plan = None;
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
        self.shared.lock().unwrap().plan = None;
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
        m.reply(0, Some(&reply), now);
        assert!(m.plan.is_some());
        m.reply(0, None, now);
        assert!(m.plan.is_none());
        reply.quota_enabled = Some(false);
        m.reply(0, Some(&reply), now);
        assert!(m.plan.is_none());
        reply.quota_enabled = Some(true);
        reply.account_plan.as_mut().unwrap().version -= 1;
        m.reply(0, Some(&reply), now);
        assert!(m.plan.is_none());
        reply.account_plan.as_mut().unwrap().version += 2;
        reply.received_at = iso(now + 5 * MIN);
        m.reply(0, Some(&reply), now);
        assert!(m.plan.is_none());
    }

    #[test]
    fn late_current_out_belongs_only_to_the_snapshot_that_requested_it() {
        let mut m = Mailbox::default();
        let status = |account: &str| AccountStatus {
            automation: AccountAutomation::On,
            held: vec![HeldAccount {
                provider: Provider::Claude.wire(),
                account: account.into(),
                usable: true,
                in_use: true,
                login_expires_at: None,
            }],
            deferred: None,
            last_switch: None,
        };
        m.publish(status("alpha"));
        let before = m.epoch;
        let mut reply = response();
        reply.account_plan.as_mut().unwrap().providers[0].current_out = true;
        let now = rfc3339_to_ms(&reply.received_at).unwrap();
        m.publish(status("beta"));
        m.reply(before, Some(&reply), now);
        assert!(m.plan.is_none());
        let after = m.epoch;
        m.publish(status("beta"));
        m.reply(after, Some(&reply), now);
        assert!(m.plan.is_some());
        m.reply(before, None, now);
        assert!(m.plan.is_some());
        m.publish(status("alpha"));
        m.reply(before, Some(&reply), now);
        assert!(m.plan.is_none());
    }
}
