//! A live grant is an exclusive lock held only by the approved daemon.
//! Closing the descriptor revokes it even if SQLite is busy or the daemon dies.
use super::{identity, QuotaGate};
use aoc_protocol::{wire::SnapshotResponse, ObserverRole};
use rusqlite::{Connection, OpenFlags};
use std::fs::{File, TryLockError};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

pub(crate) fn acknowledged(response: Option<&SnapshotResponse>) -> bool {
    response
        .is_some_and(|r| r.role == Some(ObserverRole::Collector) && r.quota_enabled == Some(true))
}

pub(in crate::core::quota) struct Policy {
    db: Mutex<Connection>,
    path: PathBuf,
    grant: Mutex<Option<File>>,
}

impl Policy {
    pub(super) fn attach<'a>(gate: &'a QuotaGate, dir: &Path) -> Result<&'a Self, String> {
        if gate.collector_policy.get().is_none() {
            let conn = Connection::open_with_flags(
                identity::db_path(dir),
                OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .map_err(|_| "waiting for collector registration")?;
            conn.busy_timeout(Duration::from_millis(1500))
                .map_err(|e| e.to_string())?;
            gate.collector_policy
                .set(std::sync::Arc::new(Self {
                    db: Mutex::new(conn),
                    path: dir.join("collector.on"),
                    grant: Mutex::new(None),
                }))
                .map_err(|_| "collector policy already initialized")?;
        }
        Ok(gate.collector_policy.get().unwrap())
    }

    // Called only by the daemon. No permission is stored in SQLite. Each run
    // starts without a lock and acquires it only after a positive server reply.
    pub(super) fn publish(&self, registration: Option<&str>) -> std::io::Result<()> {
        let mut grant = self.grant.lock().unwrap();
        let previous = grant.take(); // any failure below drops the live grant
        if let Some(id) = registration {
            let file = if let Some(file) = previous {
                file.set_modified(SystemTime::now())?;
                file
            } else {
                let mut opts = File::options();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
                }
                let mut file = opts
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .open(&self.path)?;
                file.write_all(id.as_bytes())?;
                file.try_lock()?;
                file
            };
            *grant = Some(file);
        }
        Ok(())
    }

    pub(in crate::core::quota) fn enabled(&self) -> bool {
        let Ok(conn) = self.db.lock() else {
            return false;
        };
        let Ok(id) = conn.query_row(
            "SELECT v FROM meta WHERE k='registration_id' AND length(trim(v)) > 0
              AND (SELECT v FROM meta WHERE k='enrollment_state') = 'approved'
              AND (SELECT v FROM meta WHERE k='observer_role') = 'collector'",
            [],
            |row| row.get::<_, String>(0),
        ) else {
            return false;
        };
        let Ok(file) = File::open(&self.path) else {
            return false;
        };
        let mut owner = String::new();
        (&file).take(128).read_to_string(&mut owner).is_ok()
            && owner == id
            && file
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age < Duration::from_secs(30))
            && matches!(file.try_lock_shared(), Err(TryLockError::WouldBlock))
    }
}

#[test]
fn read_only_policy_checks_allow_short_sqlite_contention() {
    let tmp = super::tests::Temp::new();
    crate::outbox::schema::open_db(identity::db_path(&tmp.0)).unwrap();
    let gate = QuotaGate::new();
    let policy = Policy::attach(&gate, &tmp.0).unwrap();
    let db = policy.db.lock().unwrap();
    assert_eq!(
        db.query_row("PRAGMA busy_timeout", [], |row| row.get::<_, u32>(0))
            .unwrap(),
        1500
    );
}
