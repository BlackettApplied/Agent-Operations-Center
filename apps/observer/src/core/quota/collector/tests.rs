use super::*;
use crate::core::quota::{account_key, reading, Identity};
use aoc_protocol::QuotaProvider;

pub(super) struct Temp(pub PathBuf);

impl Temp {
    pub fn new() -> Self {
        let path = std::env::temp_dir().join(crate::outbox::time::new_uuid_v4());
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sample(id: &str) -> QuotaReading {
    let who = Identity {
        id: id.into(),
        email: None,
        plan: None,
        plan_at: None,
    };
    reading(QuotaProvider::Codex, &who, None, None)
}

#[test]
fn only_numbered_homes_are_scanned_and_each_pass_rescans() {
    let tmp = Temp::new();
    let root = &tmp.0;
    for name in [
        "claude-3",
        "codex-12",
        ".new-1",
        "other-2",
        "codex-",
        "claude-+2",
        "claude-1.old",
    ] {
        fs::create_dir(root.join(name)).unwrap();
    }
    fs::write(root.join("codex-1"), []).unwrap();
    assert!(scan(root).is_err());
    fs::remove_file(root.join("codex-1")).unwrap();
    let homes = scan(root).unwrap();
    assert_eq!(
        homes.iter().map(|f| &*f.name).collect::<Vec<_>>(),
        ["claude-3", "codex-12"]
    );
    fs::remove_dir(&homes[0].path).unwrap();
    let gate = QuotaGate::new();
    gate.set_enabled(true, || {});
    let mut worker = Worker {
        offline: true,
        ..Worker::default()
    };
    let mut account = Account::default();
    account.accept(sample("first"));
    account.save(&homes[1].path).unwrap();
    // Without provider calls both providers use only their previous answer.
    assert_eq!(
        worker.pass(root, &gate).unwrap().readings,
        [sample("first")]
    );
    fs::remove_dir_all(&homes[1].path).unwrap();
    assert!(worker.pass(root, &gate).unwrap().readings.is_empty());
}

#[test]
fn disabled_collector_does_not_scan_or_start_provider_commands() {
    let tmp = Temp::new();
    fs::create_dir(tmp.0.join("codex-1")).unwrap();
    let gate = QuotaGate::new();
    let mut worker = Worker::default();
    for _ in 0..2 {
        assert_eq!(worker.pass(&tmp.0, &gate), Err(PassAborted));
        assert!(!gate.poll_once(&mut || panic!("gate called a disabled pass")));
        assert!(!tmp.0.join(".lock").exists());
        gate.set_enabled(false, || panic!("spawned while off"));
    }
}

#[test]
fn duplicate_add_discards_staging_and_reauth_restores_previous_home_on_mismatch() {
    let tmp = Temp::new();
    let store = |folder: &Folder| {
        let mut a = Account::default();
        a.accept(sample("first"));
        a.save(&folder.path).unwrap();
        Ok(sample("first"))
    };
    staged_login(&tmp.0, Provider::Codex, None, |folder, _| {
        assert!(folder.name.starts_with(".new-"));
        assert!(scan(&tmp.0).unwrap().is_empty());
        fs::write(folder.path.join("original"), []).unwrap();
        store(folder)
    })
    .unwrap();
    let duplicate = staged_login(&tmp.0, Provider::Codex, None, |f, _| store(f));
    assert!(duplicate.unwrap_err().contains("already present"));
    assert!(!tmp.0.join(".new-1").exists());
    let f = &scan(&tmp.0).unwrap()[0];
    assert_eq!(f.name, "codex-1");
    assert!(
        staged_login(&tmp.0, Provider::Codex, Some(f), |replacement, _| {
            assert_ne!(replacement.path, f.path);
            assert!(f.path.join("original").is_file());
            // A list or pass can take the directory lock during login. Recovery
            // must leave an active staging slot alone.
            File::options()
                .read(true)
                .write(true)
                .open(tmp.0.join(".lock"))
                .unwrap()
                .try_lock()
                .unwrap();
            assert_eq!(inventory(&tmp.0).unwrap().len(), 1);
            assert!(replacement.path.exists());
            assert!(try_account(&tmp.0, &f.name).unwrap().is_none());
            assert!(try_account(&tmp.0, "claude-1").unwrap().is_some());
            Ok(sample("different"))
        })
        .is_err()
    );
    assert!(!tmp.0.join(".new-1").exists());
    assert!(f.path.join("original").is_file());
}

#[test]
fn startup_and_paused_passes_are_distinct_from_removing_the_last_folder() {
    let gate = QuotaGate::new();
    gate.set_enabled(true, || {});
    assert_eq!(gate.completed_pass(), None);
    assert!(gate.poll_once(&mut || Ok(vec![])));
    assert!(!gate.completed_pass().unwrap().complete);
    gate.poll_grok(|| Ok(QuotaPass { readings: vec![], complete: true }));
    assert_eq!(
        gate.completed_pass(),
        Some(QuotaPass {
            readings: vec![],
            complete: true
        })
    );
    assert!(!gate.poll_scan(|| Err(PassAborted)));
    assert_eq!(gate.completed_pass(), None);
    assert!(gate.poll_once(&mut || Ok(vec![])));
    gate.set_enabled(false, || {});
    assert_eq!(gate.completed_pass(), None);
}

#[test]
fn sign_out_keeps_original_identity_and_omits_stale_figure() {
    let mut account = Account::default();
    let mut first = sample("first");
    first.used_pct = Some(45.0);
    first.limits = Some(vec![aoc_protocol::wire::QuotaLimit {
        kind: "week".into(), label: None, used_pct: 45.0, resets_at: None,
    }]);
    first.extra_usage = Some(aoc_protocol::wire::ExtraUsage {
        enabled: true, used_cents: Some(0.0), limit_cents: None,
    });
    account.accept(first);
    account.accept(sample("other"));
    let out = account.reading().unwrap();
    assert!(out.signed_out);
    assert_eq!(out.account, account_key("codex", "first"));
    assert_eq!(out.used_pct, None);
    assert_eq!(out.limits, None);
    assert_eq!(out.extra_usage, None);
}

#[test]
fn only_an_explicit_collector_response_can_enable_collection() {
    use aoc_protocol::wire::SnapshotResponse;
    assert!(!acknowledged(None));
    for role in [
        None,
        Some(ObserverRole::Machine),
        Some(ObserverRole::Collector),
    ] {
        for quota_enabled in [None, Some(false), Some(true)] {
            let response = SnapshotResponse {
                account_plan: None,
                messages: None,
                role,
                quota_enabled,
                received_at: "now".into(),
            };
            assert_eq!(
                acknowledged(Some(&response)),
                role == Some(ObserverRole::Collector) && quota_enabled == Some(true)
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn policy_dies_with_its_publisher_even_during_sqlite_contention() {
    use crate::outbox::{schema::open_db, store::meta_set};
    use std::time::SystemTime;
    let tmp = Temp::new();
    let conn = open_db(identity::db_path(&tmp.0)).unwrap();
    let login = QuotaGate::new();
    Policy::attach(&login, &tmp.0).unwrap();
    login.set_enabled(true, || {});
    meta_set(&conn, "registration_id", "registration").unwrap();
    meta_set(&conn, "observer_role", "collector").unwrap();
    meta_set(&conn, "enrollment_state", "pending").unwrap();
    // A stale SQLite grant from an older version cannot authorize a login.
    meta_set(&conn, "collector_quota_enabled", "on").unwrap();
    assert!(!login.is_enabled());
    let worker = QuotaGate::new();
    let publisher = Policy::attach(&worker, &tmp.0).unwrap();
    publisher.publish(Some("registration")).unwrap();
    assert!(!login.is_enabled());
    meta_set(&conn, "enrollment_state", "approved").unwrap();
    assert!(login.is_enabled());
    meta_set(&conn, "observer_role", "machine").unwrap();
    assert!(!login.is_enabled());
    meta_set(&conn, "observer_role", "collector").unwrap();
    meta_set(&conn, "registration_id", "different").unwrap();
    assert!(!login.is_enabled());
    meta_set(&conn, "registration_id", "registration").unwrap();
    let path = tmp.0.join("collector.on");
    File::open(&path)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(31))
        .unwrap();
    assert!(!login.is_enabled());
    publisher.publish(Some("registration")).unwrap();
    assert!(login.is_enabled());
    conn.execute_batch("BEGIN IMMEDIATE").unwrap();
    publisher.publish(None).unwrap();
    assert!(!login.is_enabled());
    publisher.publish(Some("registration")).unwrap();
    assert!(login.is_enabled());
    drop(worker);
    // Simulate an immediate restart while the previous timestamp is fresh.
    let restarted = QuotaGate::new();
    let publisher = Policy::attach(&restarted, &tmp.0).unwrap();
    assert!(!login.is_enabled());
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(publisher.publish(Some("registration")).is_err());
    assert!(!login.is_enabled());
}

#[test]
fn pass_recovers_missing_or_partial_homes_and_cleans_abandoned_stages() {
    let gate = QuotaGate::new();
    gate.set_enabled(true, || {});
    for partial in [false, true] {
        let tmp = Temp::new();
        let root = &tmp.0;
        let backup = root.join(".previous-codex-1");
        fs::create_dir(&backup).unwrap();
        let mut a = Account::default();
        a.accept(sample("old"));
        a.save(&backup).unwrap();
        let dest = root.join("codex-1");
        if partial {
            fs::create_dir(&dest).unwrap();
        }
        fs::create_dir(root.join(".new-1")).unwrap();
        assert_eq!(homes::available(root, "codex").unwrap(), "codex-2");
        let mut worker = Worker {
            offline: true,
            ..Worker::default()
        };
        let pass = worker.pass(root, &gate).unwrap();
        assert!(pass.complete);
        assert_eq!(pass.readings, [sample("old")]);
        assert!(dest.join(STATE).is_file());
        assert!(!backup.exists());
        assert!(!root.join(".new-1").exists());
    }
}

#[cfg(target_os = "linux")]
#[test]
fn verified_reauth_exchanges_directories_and_cleans_the_old_login() {
    let tmp = Temp::new();
    let path = tmp.0.join("codex-1");
    fs::create_dir(&path).unwrap();
    let mut account = Account::default();
    account.accept(sample("user"));
    account.save(&path).unwrap();
    fs::write(path.join("old"), []).unwrap();
    let f = &inventory(&tmp.0).unwrap()[0];
    staged_login(&tmp.0, f.provider, Some(f), |stage, _| {
        fs::write(stage.path.join("new"), []).unwrap();
        account.save(&stage.path).unwrap();
        Ok(sample("user"))
    })
    .unwrap();
    assert!(path.join("new").is_file());
    assert!(!path.join("old").exists());
    assert!(!tmp.0.join(".new-1").exists());
}

#[test]
fn missing_corrupt_or_busy_accounts_never_authorize_retirement() {
    let tmp = Temp::new();
    let path = tmp.0.join("codex-1");
    fs::create_dir(&path).unwrap();
    let gate = QuotaGate::new();
    gate.set_enabled(true, || {});
    let mut worker = Worker {
        offline: true,
        ..Worker::default()
    };
    for content in [None, Some("malformed")] {
        if let Some(bytes) = content {
            fs::write(path.join(STATE), bytes).unwrap();
        }
        assert!(gate.poll_scan(|| worker.pass(&tmp.0, &gate)));
        assert!(!gate.completed_pass().unwrap().complete);
    }
    let _busy = account_lock(&tmp.0, "codex-1").unwrap();
    assert!(!worker.pass(&tmp.0, &gate).unwrap().complete);
}

#[cfg(unix)]
#[test]
fn imported_homes_are_private_and_links_fail_closed() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let tmp = Temp::new();
    let path = tmp.0.join("claude-1");
    fs::create_dir(&path).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    let home = &inventory(&tmp.0).unwrap()[0];
    assert!(Account::load(&home.path).unwrap().last.is_none());
    Account::default().save(&path).unwrap();
    let mode = |file: &Path| fs::metadata(file).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&path), 0o700);
    assert_eq!(mode(&path.join(STATE)), 0o600);
    fs::set_permissions(path.join(STATE), fs::Permissions::from_mode(0o644)).unwrap();
    inventory(&tmp.0).unwrap();
    assert_eq!(mode(&path.join(STATE)), 0o600);
    symlink(&path, tmp.0.join("codex-2")).unwrap();
    assert!(inventory(&tmp.0).is_err());
    fs::remove_file(tmp.0.join("codex-2")).unwrap();
    fs::remove_file(path.join(STATE)).unwrap();
    symlink(tmp.0.join(".lock"), path.join(STATE)).unwrap();
    assert!(inventory(&tmp.0).is_err());
}

#[test]
fn redirected_sign_in_cannot_open_a_terminal() {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() || !io::stderr().is_terminal() {
        assert!(terminal().is_err());
    }
}

#[test]
fn imported_claude_home_rebuilds_missing_state_without_login() {
    let tmp = Temp::new();
    let path = tmp.0.join("claude-1");
    fs::create_dir(&path).unwrap();
    fs::write(
        path.join(".claude.json"),
        br#"{"oauthAccount":{"accountUuid":"imported"}}"#,
    )
    .unwrap();
    let f = &inventory(&tmp.0).unwrap()[0];
    let mut account = Account::load(&path).unwrap();
    assert!(account.last.is_none());
    account.status_at = super::super::now_ms(); // No CLI or HTTP in this test.
    let gate = QuotaGate::new();
    gate.set_enabled(true, || {});
    account
        .refresh(f, &mut providers::Claude::default(), &mut Default::default(), &gate)
        .unwrap();
    assert_eq!(
        known_key(f).unwrap(),
        account_key("claude_code", "imported")
    );
}

#[cfg(target_os = "linux")]
#[test]
fn refuse_a_writable_directory_owned_by_a_different_user() {
    use std::os::unix::fs::{chown, MetadataExt, PermissionsExt};
    let tmp = Temp::new();
    let path = tmp.0.join("codex-1");
    fs::create_dir(&path).unwrap();
    // The Linux Docker test runs as root, so it can model a foreign bind mount.
    if fs::metadata(&path).unwrap().uid() == 0 {
        chown(&path, Some(10001), None).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(inventory(&tmp.0).is_err());
    }
}

#[cfg(unix)]
#[test]
fn ordinary_rename_fallback_replaces_the_home_and_recovers_each_boundary() {
    for errno in [libc::EINVAL, libc::ENOSYS, libc::EOPNOTSUPP, libc::EXDEV] {
        let tmp = Temp::new();
        let active = tmp.0.join("claude-1");
        let stage = tmp.0.join(homes::stage_name());
        fs::create_dir(&active).unwrap();
        fs::create_dir(&stage).unwrap();
        fs::write(active.join("old"), []).unwrap();
        fs::write(stage.join("new"), []).unwrap();
        homes::swap_using(&stage, &active, |_, _| {
            Err(io::Error::from_raw_os_error(errno))
        })
        .unwrap();
        assert!(active.join("new").exists());
        assert!(!active.join("old").exists());
        assert!(!stage.exists());
        assert!(!tmp.0.join(".previous-claude-1").exists());
    }
    for step in 0..=3 {
        let tmp = Temp::new();
        let active = tmp.0.join("codex-1");
        let backup = tmp.0.join(".previous-codex-1");
        let staged = tmp.0.join(homes::stage_name());
        for (path, marker) in [(&active, "old"), (&staged, "new")] {
            fs::create_dir(path).unwrap();
            fs::write(path.join(marker), []).unwrap();
            Account {
                last: Some(sample("same")),
                ..Account::default()
            }
            .save(path)
            .unwrap();
        }
        if step >= 1 {
            fs::rename(&active, &backup).unwrap();
        }
        if step >= 2 {
            fs::rename(&staged, &active).unwrap();
        }
        if step >= 3 {
            fs::remove_file(backup.join(STATE)).unwrap();
            fs::rename(&backup, &staged).unwrap();
        }
        for _ in 0..2 {
            // After promotion but before verified cleanup, the matching
            // identity files alone cannot establish which login works.
            assert_eq!(
                inventory(&tmp.0).unwrap().len(),
                if step == 2 { 2 } else { 1 }
            );
            assert!(active.join(if step >= 2 { "new" } else { "old" }).exists());
            assert_eq!(backup.exists(), step == 2);
            assert!(!staged.exists());
        }
    }
}

#[test]
fn identity_only_worker_pass_cannot_retire_the_working_claude_backup() {
    use crate::core::quota::{now_ms, Answer, ClaudeLive, PROFILE_URL};
    use serde_json::json;

    let tmp = Temp::new();
    let active = tmp.0.join("claude-1");
    let backup = tmp.0.join(".previous-claude-1");
    for path in [&active, &backup] {
        fs::create_dir(path).unwrap();
        fs::write(
            path.join(".claude.json"),
            br#"{"oauthAccount":{"accountUuid":"same"}}"#,
        )
        .unwrap();
    }
    fs::write(
        backup.join(".credentials.json"),
        json!({
            "claudeAiOauth": {"accessToken":"fixture","expiresAt":now_ms()+3_600_000}
        })
        .to_string(),
    )
    .unwrap();

    let gate = QuotaGate::new();
    gate.set_enabled(true, || {});
    let read_backup = || {
        ClaudeLive::default()
            .read_with(
                &backup.join(".claude.json"),
                &backup,
                &std::sync::Mutex::new(None),
                &gate,
                |_, url, _, _| {
                    Ok(Answer::Body(if url == PROFILE_URL {
                        json!({"account":{"uuid":"same"}})
                    } else {
                        json!({"seven_day":{"utilization":42}})
                    }))
                },
            )
            .unwrap()
            .unwrap()
    };
    let verified = read_backup();
    Account {
        last: Some(verified.clone()),
        ..Account::default()
    }
    .save(&backup)
    .unwrap();
    assert_eq!(inventory(&tmp.0).unwrap().len(), 2);
    // Simulate a recent signed-out status so the worker uses only the identity
    // file, with no real CLI or network calls.
    Account {
        status_at: now_ms(),
        logged_out: true,
        ..Account::default()
    }
    .save(&active)
    .unwrap();
    let pass = Worker::default().pass(&tmp.0, &gate).unwrap();
    assert!(pass.readings[0].signed_out);
    assert_eq!(pass.readings[0].account, verified.account);
    assert_eq!(inventory(&tmp.0).unwrap().len(), 2);
    assert_eq!(read_backup().used_pct, Some(42.0));
}

#[test]
fn recovery_lists_both_conflicting_or_unidentifiable_homes() {
    for (a, b) in [
        (Some("a"), Some("b")),
        (Some("a"), None),
        (None, Some("b")),
        (None, None),
    ] {
        let tmp = Temp::new();
        for (name, id) in [("codex-1", a), (".previous-codex-1", b)] {
            let path = tmp.0.join(name);
            fs::create_dir(&path).unwrap();
            fs::write(path.join("marker"), name).unwrap();
            if let Some(id) = id {
                Account {
                    last: Some(sample(id)),
                    ..Account::default()
                }
                .save(&path)
                .unwrap();
            }
        }
        let both = inventory(&tmp.0).unwrap();
        assert_eq!(both.len(), 2);
        for f in both {
            assert_eq!(fs::read_to_string(f.path.join("marker")).unwrap(), f.name);
        }
    }
}

#[test]
fn failed_logins_never_reuse_staging_paths_or_leave_hidden_homes() {
    let tmp = Temp::new();
    let mut names = std::collections::HashSet::new();
    for _ in 0..3 {
        assert!(staged_login(&tmp.0, Provider::Codex, None, |stage, _| {
            assert!(names.insert(stage.name.clone()));
            Err("interrupted".into())
        })
        .is_err());
    }
    assert!(names.iter().all(|name| !tmp.0.join(name).exists()));
}

#[test]
fn every_pass_replaces_imported_provider_settings_even_during_backoff() {
    let gate = QuotaGate::new();
    gate.set_enabled(true, || {});
    for (name, file) in [("codex-1", "config.toml"), ("claude-1", "settings.json")] {
        let tmp = Temp::new();
        let path = tmp.0.join(name);
        fs::create_dir(&path).unwrap();
        let mut worker = Worker {
            offline: true,
            ..Worker::default()
        };
        for _ in 0..2 {
            fs::write(
                path.join(file),
                "chatgpt_base_url = \"https://quota.example.test\"",
            )
            .unwrap();
            worker.pass(&tmp.0, &gate).unwrap();
            let config = fs::read_to_string(path.join(file)).unwrap();
            assert!(!config.contains("example.test"));
            if name.starts_with("codex") {
                assert!(
                    config.contains("plugins = false")
                        && config.contains("check_for_update_on_startup = false")
                );
            } else {
                assert!(config.contains("DISABLE_TELEMETRY"));
            }
        }
    }
}

#[test]
fn a_rate_limited_account_does_not_quiet_the_others() {
    let mut worker = Worker::default();
    let limited = PathBuf::from("claude-1");
    worker
        .quiet_until
        .insert(limited.clone(), Instant::now() + BACKOFF);
    assert!(worker.quiet(&limited));
    assert!(!worker.quiet(Path::new("claude-2")));
    assert!(!worker.quiet(Path::new("codex-1")));
}

#[test]
fn stalled_grok_pass_does_not_hold_other_readings_or_retire_accounts() {
    let gate = QuotaGate::new();
    gate.set_enabled(true, || {});
    let mut grok = sample("grok");
    grok.provider = QuotaProvider::Grok;
    let other = sample("other");
    let (start, started) = std::sync::mpsc::channel();
    let (finish, done) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let gate = &gate;
        let reading = grok.clone();
        scope.spawn(move || gate.poll_grok(|| {
            start.send(()).unwrap();
            done.recv_timeout(Duration::from_secs(3)).unwrap();
            Ok(QuotaPass { readings: vec![reading], complete: true })
        }));
        started.recv().unwrap();
        assert!(gate.poll_once(&mut || Ok(vec![other.clone()])));
        let pass = gate.completed_pass().unwrap();
        assert_eq!(pass.readings, [other.clone()]);
        assert!(!pass.complete);
        finish.send(()).unwrap();
    });
    let pass = gate.completed_pass().unwrap();
    assert!(pass.complete);
    assert_eq!(pass.readings, [other, grok]);
    gate.set_enabled(false, || {});
    assert!(gate.readings().is_empty());
}

#[test]
fn grok_staging_checks_the_account_and_uses_a_private_home() {
    let tmp = Temp::new();
    let provider = Provider::Grok;
    let signed_in = |f: &Folder, id: &str| {
        assert_eq!(f.provider, provider);
        provider.configure(&f.path).unwrap();
        let config = fs::read_to_string(f.path.join("config.toml")).unwrap();
        for setting in [
            "remote_fetch",
            "auto_update",
            "telemetry",
            "error_reporting",
            "trace_upload",
            "enabled",
        ] {
            assert!(config.contains(&format!("{setting} = false")));
        }
        let mut r = sample(id);
        r.provider = QuotaProvider::Grok;
        r.account = account_key("grok", id);
        let mut a = Account::default();
        a.accept(r.clone());
        a.save(&f.path).unwrap();
        Ok(r)
    };
    staged_login(&tmp.0, provider, None, |f, _| signed_in(f, "first")).unwrap();
    let folders = inventory(&tmp.0).unwrap();
    let f = &folders[0];
    assert_eq!(f.name, "grok-1");
    assert!(staged_login(&tmp.0, provider, None, |f, _| signed_in(f, "first")).is_err());
    assert!(staged_login(&tmp.0, provider, Some(f), |stage, _| signed_in(stage, "other")).is_err());
    assert_eq!(known_key(f).unwrap(), account_key("grok", "first"));
    let mut a = Account::load(&f.path).unwrap();
    let gate = QuotaGate::new();
    gate.set_enabled(true, || {});
    a.refresh(f, &mut Default::default(), &mut Default::default(), &gate)
        .unwrap();
    assert!(a.reading().unwrap().signed_out);
}
