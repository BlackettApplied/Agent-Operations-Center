use super::*;
use keychain::Keychain;
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::time::{Duration, SystemTime};
use switch::State::*;

struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(crate::outbox::time::new_uuid_v4());
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Default)]
struct Keys {
    locked: Cell<bool>,
    reads: Cell<usize>,
    data: RefCell<HashMap<String, Value>>,
}

impl Keychain for Keys {
    fn read(&self, service: &str) -> Result<Option<Value>> {
        self.reads.set(self.reads.get() + 1);
        if self.locked.get() {
            return Err("Locked Keychain");
        }
        Ok(self.data.borrow().get(service).cloned())
    }
    fn write(&self, service: &str, value: Option<&Value>) -> Result<()> {
        if self.locked.get() {
            return Err("Locked Keychain");
        }
        if let Some(value) = value {
            self.data.borrow_mut().insert(service.into(), value.clone());
        } else {
            self.data.borrow_mut().remove(service);
        }
        Ok(())
    }
}

fn login(home: &Home, id: &str) {
    fs::create_dir_all(&home.dir).unwrap();
    let value = if let Some(path) = &home.config {
        files::save(
            path,
            &json!({"oauthAccount":{"accountUuid":id,"emailAddress":format!("{id}@example.test")},
            "projects":{"history":[1,true,"unchanged"]}}),
        )
        .unwrap();
        json!({"claudeAiOauth":{"accessToken":format!("private-{id}"),"refreshToken":format!("rotate-{id}"),
            "expiresAt":now_ms()+3600000,"subscriptionType":"max"}})
    } else {
        json!({"auth_mode":"chatgpt","OPENAI_API_KEY":null,
            "tokens":{"account_id":id,"access_token":format!("private-{id}"),"refresh_token":format!("rotate-{id}")}})
    };
    files::save(&home.credentials(), &value).unwrap();
}

struct Fake {
    tmp: Temp,
    keys: Keys,
    next: Cell<&'static str>,
    fail: Cell<bool>,
    checks: Cell<usize>,
    errors: RefCell<HashMap<PathBuf, &'static str>>,
}

impl cli::Cli for Fake {
    fn login(&self, provider: Provider, dir: &Path, _: bool) -> Result<()> {
        assert_eq!(dir.parent().unwrap(), self.tmp.0.join("logins"));
        login(&Home::parked(dir.into(), provider), self.next.get());
        Ok(())
    }
    fn check(&self, provider: Provider, dir: &Path, live: Option<&Home>) -> Result<Value> {
        assert_eq!(dir.parent().unwrap(), self.tmp.0.join("logins"));
        self.checks.set(self.checks.get() + 1);
        if self.fail.get() {
            return Err(SIGNED_OUT);
        }
        let path = live.map_or(dir, |h| h.dir.as_path());
        if let Some(error) = self.errors.borrow().get(path) {
            return Err(error);
        }
        if provider == Provider::Codex {
            let auth = files::json::<Value>(&path.join("auth.json"))?.ok_or(SIGNED_OUT)?;
            return Ok(Value::String(quota::account_key(
                "codex",
                auth["tokens"]["account_id"].as_str().unwrap(),
            )));
        }
        Ok(json!({"loggedIn":true,"loginExpiresAt":"2099-01-01T00:00:00Z"}))
    }
}

impl Fake {
    fn new() -> Self {
        Self::at(Temp::new())
    }
    fn at(tmp: Temp) -> Self {
        Self {
            tmp,
            keys: Keys::default(),
            next: Cell::new("beta"),
            fail: Cell::new(false),
            checks: Cell::new(0),
            errors: RefCell::default(),
        }
    }

    fn db(&self) -> AccountsDb<'_> {
        let root = self.tmp.0.join("logins");
        fs::create_dir_all(&root).unwrap();
        AccountsDb {
            root,
            claude: Home {
                dir: self.tmp.0.join(".claude"),
                config: Some(self.tmp.0.join(".claude.json")),
            },
            codex: Home::parked(self.tmp.0.join(".codex"), Provider::Codex),
            cli: self,
            storage: Storage {
                keys: None,
                rename: files::rename,
            },
            slots: vec![],
        }
    }

    fn pair(&self, provider: Provider) -> AccountsDb<'_> {
        let mut db = self.db();
        login(db.live(provider), "alpha");
        db.add(provider, false, |q| Ok(q.starts_with("Record")))
            .unwrap();
        db.add(provider, false, |_| panic!("already recorded"))
            .unwrap();
        assert_pair(&db, 0);
        db
    }
}

fn assert_pair(db: &AccountsDb<'_>, active: usize) {
    assert_eq!(db.slots.len(), 2);
    for (i, slot) in db.slots.iter().enumerate() {
        assert_eq!(slot.checked_out, i == active);
        assert!(!slot.needs_sign_in);
        let stored = db.storage.load(&db.parked(slot)).unwrap();
        assert_eq!(stored == Login::default(), i == active);
        let owned = if i == active {
            db.storage.load(db.live(slot.provider)).unwrap()
        } else {
            stored
        };
        assert_eq!(owned.identity(slot.provider).unwrap().unwrap().id, slot.id);
        let id = ["alpha", "beta"][i];
        assert!(owned.auth.to_string().contains(&format!("rotate-{id}")));
    }
    assert!(!db.root.join(switch::journal(db.slots[0].provider)).exists());
    assert!(!db.root.join(STAGE).exists());
}

fn age(path: &Path, secs: u64) {
    locks::open(path)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(secs))
        .unwrap();
}

#[test]
fn kill_at_each_journal_state_in_both_directions() {
    const CHILD: &str = "AOC_TEST_INTERRUPT";
    if let Ok(stop) = std::env::var(CHILD) {
        let root = PathBuf::from(std::env::var_os("AOC_TEST_ROOT").unwrap());
        assert!(root.join("logins/index.json").is_file());
        let fake = std::mem::ManuallyDrop::new(Fake::at(Temp(root)));
        let mut db = fake.db();
        db.open().unwrap();
        let target = db.slots.iter().position(|s| !s.checked_out).unwrap();
        db.switch_with(target, |state| {
            if serde_json::to_string(&state).unwrap() == stop {
                // Skip all destructors, including the lock guards.
                std::process::exit(73);
            }
        })
        .unwrap();
        panic!("missed interruption");
    }
    for provider in [Provider::Claude, Provider::Codex] {
        for target in [1, 0] {
            for stop in [Prepared, OutgoingSaved, Installed, Verified, Committed] {
                let fake = Fake::new();
                let mut db = fake.pair(provider);
                if target == 0 {
                    db.switch(1).unwrap();
                }
                let stopped = std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "core::accounts::tests::kill_at_each_journal_state_in_both_directions",
                    ])
                    .env("AOC_TEST_ROOT", &fake.tmp.0)
                    .env(CHILD, serde_json::to_string(&stop).unwrap())
                    .env("HOME", &fake.tmp.0)
                    .env("USERPROFILE", &fake.tmp.0)
                    .output()
                    .unwrap();
                assert_eq!(stopped.status.code(), Some(73));
                if provider == Provider::Claude {
                    for path in [
                        ".claude/.oauth_refresh.lock",
                        ".claude.lock",
                        ".claude.json.lock",
                    ] {
                        age(&fake.tmp.0.join(path), 65);
                    }
                }
                for name in [INDEX, switch::journal(provider)] {
                    let data = fs::read_to_string(db.root.join(name)).unwrap();
                    for forbidden in [
                        "accessToken",
                        "refreshToken",
                        "private-",
                        "rotate-",
                        "access_token",
                    ] {
                        assert!(!data.contains(forbidden));
                    }
                }
                let mut restarted = fake.db();
                restarted.open().unwrap();
                restarted.open().unwrap();
                let active = if matches!(stop, Verified | Committed) {
                    target
                } else {
                    1 - target
                };
                assert_pair(&restarted, active);
            }
        }
    }
}

#[test]
fn unknown_manual_change_or_refresh_never_gets_overwritten() {
    for provider in [Provider::Claude, Provider::Codex] {
        let fake = Fake::new();
        let mut db = fake.pair(provider);
        login(db.live(provider), "other");
        assert!(db.switch(1).is_err());
        assert!(!db.root.join(switch::journal(db.slots[0].provider)).exists());
        for moment in [OutgoingSaved, Installed, Verified, Committed] {
            // A renewal is kept, and the switch settles on the account it belongs to.
            let fake = Fake::new();
            let mut db = fake.pair(provider);
            let path = db.live(provider).credentials();
            let _ = db.switch_with(1, |state| {
                if state == moment {
                    let text = fs::read_to_string(&path).unwrap();
                    fs::write(&path, text.replace("private-", "renewed-")).unwrap();
                }
            });
            let mut db = fake.db();
            db.open().unwrap();
            assert_pair(&db, usize::from(moment != OutgoingSaved));
            assert!(fs::read_to_string(&path).unwrap().contains("renewed-"));

            // Any other account stops it.
            let fake = Fake::new();
            let mut db = fake.pair(provider);
            let live = db.live(provider).clone();
            let changed = db.switch_with(1, |state| {
                if state == moment {
                    login(&live, "other");
                }
            });
            assert!(changed.is_err());
            let manual = fs::read(live.credentials()).unwrap();
            assert!(fake.db().open().is_err());
            assert!(fs::read(live.credentials()).unwrap() == manual);
        }
    }
}

#[test]
fn add_checks_held_login_discards_duplicates_and_replaces_signed_out_slots() {
    for provider in [Provider::Claude, Provider::Codex] {
        let fake = Fake::new();
        let mut db = fake.pair(provider);
        let original = db.parked(&db.slots[1]);
        for id in ["alpha", "beta"] {
            fake.next.set(id);
            db.add(provider, false, |_| unreachable!()).unwrap();
            assert_pair(&db, 0);
            assert!(!db.root.join(format!("{}-3", provider.name())).exists());
        }
        fs::remove_file(original.credentials()).unwrap();
        assert!(db.list().contains("needs sign-in"));
        db.add(provider, provider == Provider::Codex, |_| unreachable!())
            .unwrap();
        assert!(!original.dir.exists());
        assert_pair(&db, 0);
        db.switch(1).unwrap();
        assert_pair(&db, 1);
    }
}

#[test]
fn verification_failure_leaves_live_and_settings_alone() {
    let fake = Fake::new();
    let mut db = fake.pair(Provider::Claude);
    fake.fail.set(true);
    let before = fs::read(db.claude.credentials()).unwrap();
    assert_eq!(db.switch(1), Err(SIGNED_OUT));
    assert!(db.slots[1].needs_sign_in);
    assert!(db.add(Provider::Claude, false, |_| unreachable!()).is_err());
    assert!(fs::read(db.claude.credentials()).unwrap() == before);
    assert!(!db.claude.dir.join("settings.json").exists());
    assert!(!db.root.join("claude-3").exists());
    let parked = db.storage.load(&db.parked(&db.slots[1])).unwrap();
    assert!(parked
        .verified(
            Provider::Claude,
            &json!({"loggedIn":true,"email":"other@example.test"})
        )
        .is_err());
}

#[test]
fn settings_and_machine_keys_survive_and_selectors_are_unambiguous() {
    let fake = Fake::new();
    let mut db = fake.pair(Provider::Claude);
    let settings = db.claude.dir.join("settings.json");
    let original = json!({"env":{"OTHER":"ok"},"hooks":{"Stop":[]}});
    files::save(&settings, &original).unwrap();
    let live = db.claude.credentials();
    let mut root = files::json::<Value>(&live).unwrap().unwrap();
    root["mcpOAuth"] = json!({"machine":{"key":"here"}});
    files::save(&live, &root).unwrap();
    assert_eq!(db.select("BETA"), Ok(1));
    assert_eq!(db.select("alpha@example.test"), Ok(0));
    assert_eq!(db.select("claude-2"), Ok(1));
    assert!(db.select("example").is_err());
    for next in [1, 0] {
        db.switch(next).unwrap();
        assert_pair(&db, next);
        let saved: Value = files::json(&settings).unwrap().unwrap();
        assert_eq!(saved["env"]["CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG"], "1");
        assert_eq!(saved["env"]["OTHER"], "ok");
        assert_eq!(saved["hooks"], original["hooks"]);
        assert_eq!(
            files::json::<Value>(&settings.with_extension("json.aoc-bak"))
                .unwrap()
                .unwrap(),
            original
        );
        let config: Value = files::json(db.claude.config.as_ref().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(config["projects"], json!({"history":[1,true,"unchanged"]}));
        assert!(files::json::<Value>(&live).unwrap().unwrap()["mcpOAuth"] == root["mcpOAuth"]);
        let away: Value = files::json(&db.parked(&db.slots[1 - next]).credentials())
            .unwrap()
            .unwrap();
        assert!(away.get("mcpOAuth").is_none());
    }
}

#[test]
fn held_and_stale_claude_locks() {
    let fake = Fake::new();
    let mut db = fake.pair(Provider::Claude);
    let paths = [
        db.claude.dir.join(".oauth_refresh.lock"),
        fake.tmp.0.join(".claude.lock"),
        fake.tmp.0.join(".claude.json.lock"),
    ];
    fs::create_dir(&paths[2]).unwrap();
    assert!(db.switch(1).is_err());
    assert!(paths[2].is_dir() && !paths[0].exists() && !paths[1].exists());
    assert!(!db.claude.dir.join("settings.json").exists());
    assert_pair(&db, 0);
    for (i, path) in paths.iter().enumerate() {
        fs::create_dir_all(path).unwrap();
        age(path, if i == 2 { 12 } else { 65 });
    }
    db.switch(1).unwrap();
    assert!(paths.iter().all(|p| !p.exists()));
    assert_pair(&db, 1);
}

#[test]
fn keychain_is_injected_locked_or_per_folder_with_file_fallback() {
    let fake = Fake::new();
    let mut db = fake.pair(Provider::Claude);
    db.storage.keys = Some(&fake.keys);
    let default = keychain::service(&db.claude).unwrap();
    assert_eq!(default, "Claude Code-credentials");
    fake.keys.locked.set(true);
    let original = fs::read(db.claude.credentials()).unwrap();
    assert_eq!(db.switch(1), Err("Locked Keychain"));
    assert!(fs::read(db.claude.credentials()).unwrap() == original);
    fake.keys.locked.set(false);
    let mut auth: Value = files::json(&db.claude.credentials()).unwrap().unwrap();
    auth["mcp"] = json!({"keep":true});
    fake.keys.write(&default, Some(&auth)).unwrap();
    fs::remove_file(db.claude.credentials()).unwrap();
    let first = keychain::service(&db.parked(&db.slots[0])).unwrap();
    assert!(first.starts_with("Claude Code-credentials-"));
    assert_ne!(first, keychain::service(&db.parked(&db.slots[1])).unwrap());
    db.switch(1).unwrap();
    assert_pair(&db, 1);
    assert!(fake
        .keys
        .read(&first)
        .unwrap()
        .unwrap()
        .get("mcp")
        .is_none());
    db.switch(0).unwrap();
    assert_pair(&db, 0);
    assert!(fake.keys.read(&default).unwrap().unwrap() == auth);
    assert!(fake.keys.read(&first).unwrap().is_none());
}

#[test]
fn security_input_quotes_and_bounds_one_line() {
    let line = keychain::command(
        "user",
        "test service",
        &json!({"v":"a'b\\c\n\""}),
        "/login keychain",
    )
    .unwrap();
    assert_eq!(line.lines().count(), 1);
    assert!(line.contains(r#"a\'b\\\\c\\n\\""#));
    assert!(keychain::command("bad\nname", "test", &json!({}), "/login").is_err());
    assert!(keychain::command("user", "test", &json!({"v":"x".repeat(4096)}), "/login").is_err());
}

#[test]
fn sharing_error_on_second_write_rolls_back_and_kill_there_recovers() {
    for kill in [false, true] {
        let fake = Fake::new();
        let mut db = fake.pair(Provider::Claude);
        let config = db.claude.config.as_ref().unwrap();
        let before = fs::read(config).unwrap();
        fn live_config(dst: &Path) -> bool {
            dst.ends_with(".claude.json") && !dst.components().any(|c| c.as_os_str() == "logins")
        }
        db.storage.rename = if kill {
            |src, dst| {
                if live_config(dst) {
                    panic!("kill");
                }
                files::rename(src, dst)
            }
        } else {
            |src, dst| {
                if live_config(dst) {
                    return Err(io::Error::from_raw_os_error(32));
                }
                files::rename(src, dst)
            }
        };
        let result = catch_unwind(AssertUnwindSafe(|| db.switch(1)));
        if kill {
            assert!(result.is_err());
        } else {
            assert!(result.unwrap().is_err());
        }
        let mut restarted = fake.db();
        restarted.open().unwrap();
        assert!(fs::read(restarted.claude.config.as_ref().unwrap()).unwrap() == before);
        assert_pair(&restarted, 0);
    }
}

#[test]
fn renewal_of_the_live_login_after_an_interruption_does_not_block_recovery() {
    for provider in [Provider::Claude, Provider::Codex] {
        for stop in [Prepared, OutgoingSaved, Installed, Verified, Committed] {
            let fake = Fake::new();
            let mut db = fake.pair(provider);
            let killed = catch_unwind(AssertUnwindSafe(|| {
                db.switch_with(1, |state| assert!(state != stop, "kill"))
            }));
            assert!(killed.is_err());
            let path = db.live(provider).credentials();
            let text = fs::read_to_string(&path).unwrap();
            fs::write(&path, text.replace("private-", "renewed-")).unwrap();
            let live = fs::read(&path).unwrap();

            let mut db = fake.db();
            db.open().unwrap();
            assert_pair(&db, usize::from(!matches!(stop, Prepared | OutgoingSaved)));
            assert!(fs::read(&path).unwrap() == live);
            let parked = db.slots.iter().position(|s| !s.checked_out).unwrap();
            db.switch(parked).unwrap();
            assert_pair(&db, parked);
        }
    }
}

#[test]
fn codex_refuses_api_keys_keyring_and_unrecognized_modes() {
    let fake = Fake::new();
    let mut db = fake.pair(Provider::Codex);
    files::save(
        &db.codex.credentials(),
        &json!({"auth_mode":"apikey","OPENAI_API_KEY":"fixture"}),
    )
    .unwrap();
    assert_eq!(db.switch(1), Err(login::CODEX_ONLY));
    login(&db.codex, "alpha");
    fs::write(
        db.codex.dir.join("config.toml"),
        "cli_auth_credentials_store = 'keyring'\n",
    )
    .unwrap();
    assert_eq!(db.switch(1), Err(login::CODEX_ONLY));
    assert!(!db.root.join(switch::journal(db.slots[0].provider)).exists());
}

#[cfg(unix)]
fn script(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

#[cfg(unix)]
#[test]
fn fake_cli_checks_parked_home_and_hides_failures() {
    let tmp = Temp::new();
    let program = tmp.0.join("fake");
    let cli = cli::Native { home: &tmp.0 };
    script(
        &program,
        r#"
        test "$CLAUDE_CONFIG_DIR" != "$HOME" || exit 2
        test -n "$CLAUDE_CONFIG_DIR" && test "$CLAUDE_CONFIG_DIR" -ef . || exit 2
        case "$*" in
          *"-p /usage") touch checked ;;
          *"auth status --json") test -f checked || exit 2; echo '{"loggedIn":true}' ;;
          *) exit 2 ;;
        esac"#,
    );
    let response = cli
        .verify(&program, Provider::Claude, &tmp.0, None)
        .unwrap();
    assert_eq!(response["loggedIn"], true);
    script(
        &program,
        r#"case "$*" in
        *"-p /usage") echo "401 authentication_error" >&2; exit 1 ;;
        *) echo '{"loggedIn":true}' ;;
    esac"#,
    );
    assert_eq!(
        cli.verify(&program, Provider::Claude, &tmp.0, None),
        Err(SIGNED_OUT)
    );
    script(
        &program,
        r#"case "$*" in
        *"-p /usage") exit 1 ;;
        *) echo '{"loggedIn":false}'; exit 1 ;;
    esac"#,
    );
    assert_eq!(
        cli.verify(&program, Provider::Claude, &tmp.0, None),
        Err(SIGNED_OUT)
    );
    script(&program, "echo 'do not print this' >&2; exit 1");
    assert_eq!(
        cli.verify(&program, Provider::Claude, &tmp.0, None),
        Err(TRY_LATER)
    );
}

#[test]
fn bundled_versions_are_compared_numerically() {
    let tmp = Temp::new();
    let os = if cfg!(windows) {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    };
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x64"
    };
    let platform = format!("{os}-{arch}");
    for (provider, prefix, folder) in [
        (
            Provider::Claude,
            "anthropic.claude-code",
            "resources/native-binary".into(),
        ),
        (Provider::Codex, "openai.chatgpt", format!("bin/{platform}")),
    ] {
        for version in ["2.9.99", "2.10.1", "2.10.12", "2.10.2"] {
            let path = tmp.0.join(format!(
                ".vscode/extensions/{prefix}-{version}-{platform}/{folder}/{}{}",
                provider.name(),
                std::env::consts::EXE_SUFFIX
            ));
            #[cfg(unix)]
            script(&path, "exit 1");
            #[cfg(windows)]
            {
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(&path, []).unwrap();
            }
        }
        let found = cli::bundled(&tmp.0, provider).unwrap();
        assert!(found.to_string_lossy().contains("2.10.12-"));
    }
}

#[test]
fn first_checkout_from_an_empty_home_and_reauth_after_logout() {
    for p in [Provider::Claude, Provider::Codex] {
        let fake = Fake::new();
        let mut db = fake.db();
        for _ in 0..2 {
            db.add(p, false, |_| unreachable!()).unwrap();
            assert_eq!(db.slots.len(), 1);
            assert!(!db.slots[0].checked_out);
            db.switch(0).unwrap();
            assert!(db.list().contains("in use"));
            let live = db.live(p);
            fs::remove_file(live.credentials()).unwrap();
            if let Some(path) = &live.config {
                fs::remove_file(path).unwrap();
            }
            assert!(db.list().contains("needs sign-in"));
        }
    }
}

#[test]
fn sharing_retry_rechecks_codex_immediately_before_replace() {
    let fake = Fake::new();
    let mut db = fake.pair(Provider::Codex);
    db.storage.rename = |src, dst| {
        if dst.ends_with(".codex/auth.json") {
            let mut data = files::json::<Value>(dst).unwrap().unwrap();
            assert!(data["tokens"]["refresh_token"] != "renewed rotate-alpha");
            data["tokens"]["refresh_token"] = "renewed rotate-alpha".into();
            files::save(dst, &data).unwrap();
            return Err(io::Error::from_raw_os_error(32));
        }
        files::rename(src, dst)
    };
    assert!(db.switch(1).is_err());
    let current = db.storage.load(&db.codex).unwrap();
    assert!(current.auth["tokens"]["refresh_token"] == "renewed rotate-alpha");
    assert!(!files::temporary(&db.codex.credentials()).exists());
    assert_pair(&db, 0);
}

#[test]
fn busy_operation_and_abandoned_stage() {
    let fake = Fake::new();
    let mut db = fake.pair(Provider::Claude);
    let lock = homes::try_account(&fake.tmp.0, "aoc-accounts")
        .unwrap()
        .unwrap();
    assert!(homes::try_account(&fake.tmp.0, "aoc-accounts")
        .unwrap()
        .is_none());
    drop(lock);
    let (number, home) = db.available(Provider::Claude).unwrap();
    files::save(
        &db.root.join(STAGE),
        &Stage {
            provider: Provider::Claude,
            number,
            replaces: Some(2),
        },
    )
    .unwrap();
    login(&home, "partial");
    db.open().unwrap();
    assert!(!home.dir.exists());
    assert_pair(&db, 0);
}

#[test]
fn refreshes_owned_directories_and_leaves_a_replacement_lock_alone() {
    let fake = Fake::new();
    let db = fake.pair(Provider::Claude);
    let locks = locks::Locks::take(&db.claude).unwrap();
    let path = fake.tmp.0.join(".claude.json.lock");
    let old = fs::metadata(&path).unwrap().modified().unwrap();
    std::thread::sleep(Duration::from_millis(2400));
    assert!(fs::metadata(&path).unwrap().modified().unwrap() > old);
    fs::rename(&path, fake.tmp.0.join("retired")).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(locks.check().is_err());
    drop(locks);
    assert!(path.exists());
}

#[test]
fn refuses_to_switch_if_parked_identity_changed_or_settings_are_invalid() {
    let fake = Fake::new();
    let mut db = fake.pair(Provider::Claude);
    let parked = db.parked(&db.slots[1]);
    let before = db.storage.load(&db.claude).unwrap();
    login(&parked, "wrong");
    assert_eq!(db.switch(1), Err(CHANGED));
    assert!(db.storage.load(&db.claude).unwrap() == before);
    login(&parked, "beta");
    let settings = db.claude.dir.join("settings.json");
    fs::write(&settings, br#"{"env":false}"#).unwrap();
    assert!(db.switch(1).is_err());
    assert!(db.storage.load(&db.claude).unwrap() == before);
    assert_eq!(fs::read(&settings).unwrap(), br#"{"env":false}"#);
    assert_pair(&db, 0);
}

#[test]
fn sign_in_commands_only_target_the_private_home() {
    let fake = Fake::new();
    let db = fake.db();
    let cli = cli::Native { home: &fake.tmp.0 };
    for (p, device, var, args) in [
        (
            Provider::Claude,
            false,
            "CLAUDE_CONFIG_DIR",
            &["auth", "login"][..],
        ),
        (Provider::Codex, false, "CODEX_HOME", &["login"][..]),
        (
            Provider::Codex,
            true,
            "CODEX_HOME",
            &["login", "--device-auth"][..],
        ),
    ] {
        let (_, stage) = db.available(p).unwrap();
        let command = cli
            .login_command(&fake.tmp.0.join("fake"), p, &stage.dir, device)
            .unwrap();
        let actual = command
            .get_args()
            .map(|a| a.to_str().unwrap())
            .collect::<Vec<_>>();
        assert!(actual.ends_with(args));
        assert_eq!(command.get_current_dir(), Some(stage.dir.as_path()));
        assert!(command
            .get_envs()
            .any(|(k, v)| k == var && v == Some(stage.dir.as_os_str())));
        assert!(!command
            .get_envs()
            .any(|(k, _)| k == "HOME" || k == "USERPROFILE"));
        assert_ne!(stage.dir, db.live(p).dir);
    }
}

#[test]
fn keeps_desktop_environment_but_strips_provider_overrides() {
    for name in [
        "ANTHROPIC_BASE_URL",
        "CLAUDECODE",
        "CLAUDE_CONFIG_DIR",
        "OPENAI_API_KEY",
        "CODEX_HOME",
        "CODEX_OTHER",
        "AZURE_OPENAI_ENDPOINT",
        "CHATGPT_BASE_URL",
        "NODE_OPTIONS",
    ] {
        assert!(cli::overrides_login(name));
    }
    assert_eq!(cli::overrides_login("cOdEx_HoMe"), cfg!(windows));
    for name in [
        "HOME",
        "USERPROFILE",
        "PATH",
        "BROWSER",
        "XDG_RUNTIME_DIR",
        "LOCALAPPDATA",
    ] {
        assert!(!cli::overrides_login(name));
    }
}

#[test]
fn future_lock_time_is_fresh_and_stale_owned_locks_are_released() {
    let fake = Fake::new();
    let db = fake.pair(Provider::Claude);
    let guard = locks::Locks::take(&db.claude).unwrap();
    let path = fake.tmp.0.join(".claude.json.lock");
    locks::open(&path)
        .unwrap()
        .set_modified(SystemTime::now() + Duration::from_secs(2))
        .unwrap();
    guard.check().unwrap();
    age(&path, 12);
    assert!(guard.check().is_err());
    drop(guard);
    assert!(!path.exists());
}

#[cfg(windows)]
#[test]
fn ntfs_replacement_with_identical_creation_time_is_not_ours() {
    use std::os::windows::fs::FileTimesExt;
    let tmp = Temp::new();
    let original = locks::open(&tmp.0).unwrap();
    let other = tmp.0.join("replacement");
    fs::create_dir(&other).unwrap();
    let stamp = original.metadata().unwrap().created().unwrap();
    locks::open(&other)
        .unwrap()
        .set_times(fs::FileTimes::new().set_created(stamp))
        .unwrap();
    assert_eq!(fs::metadata(&other).unwrap().created().unwrap(), stamp);
    assert!(!locks::same(&original, &other));
}

#[test]
fn codex_needs_matching_online_identity_and_a_successful_limits_reply() {
    let fake = Fake::new();
    let mut db = fake.pair(Provider::Codex);
    let parked = db.parked(&db.slots[1]);
    let login = db.storage.load(&parked).unwrap();
    let rpc = |id: &str, response: Value| {
        let replies = [
            json!({"id":1,"result":{}}),
            json!({"id":2,"result":{"account":{"email":"beta@example.test"},
                "workspaceRouting":{"chatgptAccountId":id}}}),
            response,
        ]
        .map(|v| v.to_string())
        .join("\n");
        let mut requests = Vec::new();
        let reply = cli::codex(&mut requests, replies.as_bytes());
        let requests = String::from_utf8(requests).unwrap();
        assert!(
            requests.contains("\"account/read\"")
                && requests.contains("\"account/rateLimits/read\"")
        );
        reply
    };
    let ok = json!({"id":3,"result":{"rateLimits":{"primary":{"usedPercent":37,"windowDurationMins":300}}}});
    assert!(login
        .verified(Provider::Codex, &rpc("beta", ok.clone()).unwrap())
        .is_ok());
    assert!(matches!(
        login.verified(Provider::Codex, &rpc("alpha", ok).unwrap()),
        Err(CHANGED)
    ));
    for (code, err) in [(429, TRY_LATER), (503, TRY_LATER), (401, SIGNED_OUT)] {
        let failure = rpc("beta", json!({"id":3,"error":{"code":code}})).unwrap_err();
        assert_eq!(failure, err);
        fake.errors.borrow_mut().insert(parked.dir.clone(), failure);
        assert_eq!(db.switch(1), Err(err));
        assert_eq!(db.slots[1].needs_sign_in, code == 401);
        assert!(db.slots[0].checked_out);
        assert!(db.storage.load(&parked).unwrap() == login);
    }
}

#[test]
fn expired_refused_or_marked_duplicates_are_replaced_including_live() {
    for p in [Provider::Claude, Provider::Codex] {
        for i in [0, 1] {
            for reason in ["expired", "refused", "marked"] {
                let fake = Fake::new();
                let mut db = fake.pair(p);
                let original = db.parked(&db.slots[i]);
                let held = if i == 0 { db.live(p) } else { &original };
                let path = held.credentials();
                let mut value = files::json::<Value>(&path).unwrap().unwrap();
                value["retired"] = json!(true);
                if p == Provider::Claude {
                    value["claudeAiOauth"]["old"] = json!(true);
                }
                files::save(&path, &value).unwrap();
                match reason {
                    "expired" => db.slots[i].expires = Some("2001-01-01T00:00:00Z".into()),
                    "refused" => {
                        fake.errors
                            .borrow_mut()
                            .insert(held.dir.clone(), SIGNED_OUT);
                    }
                    _ => db.slots[i].needs_sign_in = true,
                }
                db.save().unwrap();
                fake.next.set(["alpha", "beta"][i]);
                db.add(p, false, |_| unreachable!()).unwrap();
                db.open().unwrap();
                assert_pair(&db, 0);
                let now = if i == 0 {
                    db.live(p).clone()
                } else {
                    db.parked(&db.slots[i])
                };
                let auth = db.storage.load(&now).unwrap().auth;
                assert!(auth.get("old").is_none() && auth.get("retired").is_none());
                assert_ne!(original.dir, db.parked(&db.slots[i]).dir);
            }
        }
    }
}

#[test]
fn transient_duplicate_check_preserves_held_login_and_explains_the_decision() {
    for p in [Provider::Claude, Provider::Codex] {
        let fake = Fake::new();
        let mut db = fake.pair(p);
        let held = db.parked(&db.slots[1]);
        fake.errors.borrow_mut().insert(held.dir.clone(), TRY_LATER);
        let err = db.add(p, false, |_| unreachable!()).unwrap_err();
        assert!(err.contains("Kept") && err.contains("later"));
        assert_pair(&db, 0);
        assert!(held.dir.exists());
        db.slots[1].needs_sign_in = true;
        db.add(p, false, |_| unreachable!()).unwrap();
        assert!(!held.dir.exists());
        assert_pair(&db, 0);
    }
}

#[test]
fn live_reauth_rollback_keeps_the_fresh_sign_in_for_retry() {
    let fake = Fake::new();
    let mut db = fake.pair(Provider::Codex);
    let live = db.codex.credentials();
    let mut value = files::json::<Value>(&live).unwrap().unwrap();
    value["old"] = true.into();
    files::save(&live, &value).unwrap();
    db.slots[0].needs_sign_in = true;
    db.save().unwrap();
    fake.next.set("alpha");
    db.storage.rename = |src, dst| {
        if dst.ends_with(".codex/auth.json") {
            panic!("kill during live replacement");
        } else {
            files::rename(src, dst)
        }
    };
    assert!(catch_unwind(AssertUnwindSafe(|| db.add(
        Provider::Codex,
        false,
        |_| unreachable!()
    )))
    .is_err());
    assert!(db.root.join(switch::journal(Provider::Codex)).is_file());
    let mut db = fake.db();
    db.open().unwrap();
    assert!(db.storage.load(&db.codex).unwrap().auth["old"] == true);
    assert!(db.list().contains("replacement parked"));
    assert!(!db.list().contains("changed by hand"));
    assert!(db.parked_identity(&db.slots[0]).unwrap().is_some());
    db.switch(0).unwrap();
    assert!(db
        .storage
        .load(&db.codex)
        .unwrap()
        .auth
        .get("old")
        .is_none());
    assert_pair(&db, 0);
}

#[test]
fn hand_changed_live_login_can_be_recorded_without_signing_in() {
    for p in [Provider::Claude, Provider::Codex] {
        for saved in [false, true] {
            let fake = Fake::new();
            let mut db = fake.pair(p);
            if saved {
                login(&db.parked(&db.slots[0]), "alpha");
            }
            login(db.live(p), "beta");
            let listing = db.list();
            assert!(listing.contains("changed by hand") && listing.contains("in use"));
            assert!(db.slots.iter().all(|s| listing.contains(&s.name())));
            let before = db.storage.load(db.live(p)).unwrap();
            fake.fail.set(true);
            db.add(p, false, |q| Ok(q.starts_with("Record"))).unwrap();
            db.open().unwrap();
            assert!(db.storage.load(db.live(p)).unwrap() == before);
            assert!(db.slots[1].checked_out && !db.slots[0].checked_out);
            assert_eq!(db.slots[0].needs_sign_in, !saved);
            assert!(db.storage.load(&db.parked(&db.slots[1])).unwrap() == Login::default());
            assert!(!db.list().contains("changed by hand"));
        }
    }
}

#[test]
fn adoption_cleanup_survives_a_kill_and_declining_adoption_can_restore_displaced_slot() {
    let fake = Fake::new();
    let mut db = fake.pair(Provider::Claude);
    login(&db.claude, "beta");
    fake.next.set("alpha");
    db.add(Provider::Claude, false, |_| Ok(false)).unwrap();
    assert!(db.parked_identity(&db.slots[0]).unwrap().is_some());
    db.storage.rename = |src, dst| {
        if dst.ends_with("claude-2/.claude.json") {
            panic!("kill during cleanup");
        }
        files::rename(src, dst)
    };
    assert!(catch_unwind(AssertUnwindSafe(|| db.add(
        Provider::Claude,
        false,
        |_| Ok(true)
    )))
    .is_err());
    let mut db = fake.db();
    db.open().unwrap();
    assert_pair(&db, 1);
}

#[test]
fn claude_refresh_deadline_is_in_milliseconds_and_status_takes_priority() {
    let fake = Fake::new();
    let db = fake.pair(Provider::Claude);
    let mut login = db.storage.load(&db.claude).unwrap();
    login.auth["refreshTokenExpiresAt"] = json!(4102444800000_i64);
    let who = login
        .verified(Provider::Claude, &json!({"loggedIn":true}))
        .unwrap();
    assert_eq!(who.expires.as_deref(), Some("2100-01-01T00:00:00.000Z"));
    login.auth["refreshTokenExpiresAt"] = json!(1000);
    assert!(matches!(
        login.verified(Provider::Claude, &json!({"loggedIn":true})),
        Err(SIGNED_OUT)
    ));
    assert!(login
        .verified(
            Provider::Claude,
            &json!({"loggedIn":true,"loginExpiresAt":"2100-01-01T00:00:00Z"})
        )
        .is_ok());
}

#[test]
fn keychain_hex_and_plain_utf8_have_the_same_contents() {
    let raw = "{\n\"mcpOAuth\":{\"label\":\"café\"}\n}";
    let hex = raw
        .as_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let value = keychain::decode(raw.as_bytes()).unwrap();
    assert_eq!(
        keychain::decode(format!(" {hex}\n").as_bytes()),
        Some(value)
    );
    for malformed in ["f", "zz", "ffaa", "7b7"] {
        assert!(keychain::decode(malformed.as_bytes()).is_none());
    }
}

#[test]
fn lexical_paths_use_the_same_keychain_name_and_recovery_location() {
    let fake = Fake::new();
    let tmp = &fake.tmp;
    let dir = tmp.0.join("custom");
    let other = tmp.0.join("missing/.././custom/");
    let custom = Home::parked(resolve(other).unwrap(), Provider::Claude);
    let expected = Home::parked(dir.clone(), Provider::Claude);
    assert_eq!(custom.dir.as_os_str(), dir.as_os_str());
    assert_eq!(keychain::service(&custom), keychain::service(&expected));
    assert_eq!(
        resolve(PathBuf::from("./missing/../home/..")).unwrap(),
        std::env::current_dir().unwrap()
    );
    #[cfg(unix)]
    {
        let alias = tmp.0.join("alias");
        std::os::unix::fs::symlink(&dir, &alias).unwrap();
        assert_eq!(resolve(alias.clone()).unwrap(), alias);
    }

    let mut db = fake.pair(Provider::Codex);
    assert!(catch_unwind(AssertUnwindSafe(|| db.switch_with(1, |state| {
        if state == Installed {
            panic!("interrupt");
        }
    })))
    .is_err());
    let mut db = fake.db();
    db.codex.dir = resolve(tmp.0.join("missing/../.codex/")).unwrap();
    db.root = resolve(tmp.0.join("./other/../logins/")).unwrap();
    db.open().unwrap();
    assert_pair(&db, 0);
}

#[cfg(unix)]
#[test]
fn helper_cannot_inherit_accounts_lock() {
    let tmp = Temp::new();
    let lock = homes::try_account(&tmp.0, "aoc-accounts").unwrap().unwrap();
    let program = tmp.0.join("fake");
    script(&program, "sleep 1 </dev/null >/dev/null 2>&1 &");
    let cli = cli::Native { home: &tmp.0 };
    let mut sign_in = cli
        .login_command(&program, Provider::Claude, &tmp.0, false)
        .unwrap();
    assert!(sign_in.status().unwrap().success());
    drop(lock);
    assert!(homes::try_account(&tmp.0, "aoc-accounts")
        .unwrap()
        .is_some());
}

#[test]
fn timeout_stops_the_check_and_its_helper() {
    use std::process::Command;
    const KEY: &str = "AOC_FAKE_CHECK_CHILD";
    let child = |mode| {
        let mut c = Command::new(std::env::current_exe().unwrap());
        c.args([
            "--exact",
            "core::accounts::tests::timeout_stops_the_check_and_its_helper",
        ])
        .env(KEY, mode);
        c
    };
    match std::env::var(KEY).as_deref() {
        Ok("parent") => {
            let _ = child("helper").status();
            return;
        }
        Ok("helper") => {
            fs::write("started", []).unwrap();
            std::thread::sleep(Duration::from_secs(2));
            fs::write("survived", []).unwrap();
            return;
        }
        _ => (),
    }
    let tmp = Temp::new();
    let mut cmd = child("parent");
    cmd.current_dir(&tmp.0);
    assert_eq!(
        cli::run_check(cmd, cli::Check::Usage, Duration::from_millis(1300)),
        Err(TRY_LATER)
    );
    assert!(tmp.0.join("started").exists());
    std::thread::sleep(Duration::from_millis(2150));
    assert!(!tmp.0.join("survived").exists());
}

#[cfg(unix)]
#[test]
fn fake_codex_app_server_checks_the_parked_account() {
    let tmp = Temp::new();
    let program = tmp.0.join("fake");
    script(
        &program,
        r#"
        test "$CODEX_HOME" != "$HOME" && test "$CODEX_HOME" -ef . || exit 2
        case "$*" in *app-server) ;; *) exit 2 ;; esac
        read -r init
        echo '{"id":1,"result":{}}'
        read -r ready
        read -r account
        read -r limits
        case "$limits" in *account/rateLimits/read*) ;; *) exit 2 ;; esac
        echo '{"id":3,"result":{"rateLimits":{"primary":{"usedPercent":1,"windowDurationMins":300}}}}'
        echo '{"id":2,"result":{"account":{},"workspaceRouting":{"chatgptAccountId":"beta"}}}'
        cat >/dev/null
    "#,
    );
    let cli = cli::Native { home: &tmp.0 };
    let answer = cli.verify(&program, Provider::Codex, &tmp.0, None).unwrap();
    assert_eq!(answer, quota::account_key("codex", "beta"));
}

#[test]
fn transient_new_check_only_keeps_a_needed_replacement_and_requires_online_retry() {
    let fake = Fake::new();
    let mut db = fake.pair(Provider::Codex);
    fake.next.set("alpha");
    fake.errors
        .borrow_mut()
        .insert(db.root.join("codex-3"), TRY_LATER);
    db.add(Provider::Codex, false, |_| unreachable!()).unwrap();
    assert_pair(&db, 0);
    db.slots[0].needs_sign_in = true;
    db.add(Provider::Codex, false, |_| unreachable!()).unwrap();
    db.open().unwrap();
    assert!(db.list().contains("replacement parked"));
    assert_eq!(db.switch(0), Err(TRY_LATER));
    assert!(!db.slots[0].checked_out);
    fake.errors.borrow_mut().clear();
    db.switch(0).unwrap();
    assert_pair(&db, 0);
}

use super::auto::{Tick, MIN};
use crate::outbox::time::ms_to_rfc3339_utc as iso;
use aoc_protocol::wire::{AccountPlan, ProviderPlan, RankedAccount};
use SwitchDeferred as Wait;

const START: i64 = 1_800_000_000_000;

fn plan(now: i64, ids: &[&str], out: bool) -> AccountPlan {
    AccountPlan {
        version: now,
        expires_at: iso(now + 5 * MIN),
        providers: vec![ProviderPlan {
            provider: Provider::Claude.wire(),
            current_out: out,
            ranked: ids
                .iter()
                .map(|id| RankedAccount {
                    account: quota::account_key("claude_code", id),
                    observed_at: iso(now - 1),
                    blocked_models: vec![],
                })
                .collect(),
            paced: false,
            leave_at: None,
        }],
    }
}

fn tick(db: &mut AccountsDb<'_>, now: i64, plan: Option<&AccountPlan>, delay: i64) -> auto::Report {
    db.tick(&Tick {
        provider: Provider::Claude,
        now,
        plan,
        offline: false,
        delay,
        models: &[],
        reading: None,
        stop: None,
        latest: &|| Some((now, plan?.clone(), None)),
    })
    .unwrap()
}

#[test]
fn record_then_private_login_and_cross_provider_name_collision() {
    let fake = Fake::new();
    let mut db = fake.db();
    login(&db.claude, "alpha");
    let mut questions = vec![];
    db.add(Provider::Claude, false, |q| {
        questions.push(q.to_string());
        Ok(true)
    })
    .unwrap();
    assert!(questions[0].contains("alpha") && questions[1].contains("another"));
    assert_pair(&db, 0);
    fake.next.set("codex");
    db.add(Provider::Codex, false, |_| unreachable!()).unwrap();
    db.slots[2].label = db.slots[0].label.clone();
    assert!(db.select("alpha").is_err());
    assert_eq!(db.select("claude-1"), Ok(0));
    assert_eq!(db.select("codex-1"), Ok(2));
}

#[test]
fn automatic_switching_is_opt_in_requires_two_and_pauses_on_manual_use() {
    let fake = Fake::new();
    let mut db = fake.pair(Provider::Claude);
    let p = plan(START, &["beta"], true);
    let status = tick(&mut db, START, Some(&p), 0);
    assert_eq!(status.state.automation, AccountAutomation::Off);
    let sent = serde_json::to_string(&aoc_protocol::wire::AccountStatus {
        providers: vec![status.state],
        held: status.held,
        paced: true,
    })
    .unwrap();
    assert!(!sent.contains('@') && !sent.contains("rotate-") && !sent.contains("private-"));
    db.slots[1].needs_sign_in = true;
    assert!(db.auto(Auto::On, None, START).is_err());
    let settings = db.claude.dir.join("settings.json");
    assert!(!settings.exists());
    db.slots[1].needs_sign_in = false;
    db.auto(Auto::On, None, START).unwrap();
    assert_eq!(
        files::json::<Value>(&settings).unwrap().unwrap()["env"]
            ["CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG"],
        "1"
    );
    db.switch(1).unwrap();
    db.open().unwrap();
    let status = tick(
        &mut db,
        START + MIN,
        Some(&plan(START + MIN, &["alpha"], true)),
        0,
    );
    assert_eq!(status.state.automation, AccountAutomation::PausedByHand);
    assert_eq!(
        status.state.last_switch.unwrap().reason,
        SwitchReason::Manual
    );
    assert!(db.list().contains("paused by hand"));
    assert_pair(&db, 1);
    db.auto(Auto::On, None, START).unwrap();
    db.auto(Auto::Off, None, START).unwrap();
    assert_eq!(
        tick(&mut db, START, None, 0).state.automation,
        AccountAutomation::Off
    );
}

#[test]
fn no_offer_expiry_version_order_or_another_provider_cannot_move_a_login() {
    let fake = Fake::new();
    let mut db = fake.pair(Provider::Claude);
    db.auto(Auto::On, None, START).unwrap();
    let mut p = plan(START, &["alpha"], false);
    tick(&mut db, START, Some(&p), 0);
    db.open().unwrap();
    p = plan(START - 1, &["beta"], true);
    assert_eq!(
        tick(&mut db, START, Some(&p), 0).state.deferred,
        Some(Wait::NoPlan)
    );
    p.version = START + 1;
    assert_eq!(
        tick(&mut db, START + 5 * MIN, Some(&p), 0).state.deferred,
        Some(Wait::NoPlan)
    );
    assert_eq!(
        tick(&mut db, START, None, 0).state.deferred,
        Some(Wait::NoPlan)
    );
    p.providers[0].provider = Provider::Codex.wire();
    assert_eq!(
        tick(&mut db, START, Some(&p), 0).state.deferred,
        Some(Wait::NoPlan)
    );
    assert_pair(&db, 0);
}

#[test]
fn two_machines_follow_one_plan_after_dwell_and_stable_delay() {
    let now = START + 30 * MIN;
    let p = plan(now, &["not-held", "beta", "alpha"], false);
    let delays = ["one", "two"].map(worker::delay);
    assert_ne!(delays[0], delays[1]);
    for (idx, delay) in delays.into_iter().enumerate() {
        let fake = Fake::new();
        let mut db = fake.pair(Provider::Claude);
        db.auto(Auto::On, None, START).unwrap();
        assert!(delay > 0 && delay <= 5 * MIN);
        assert_eq!(delay, worker::delay(["one", "two"][idx]));
        for at in [now - 4 * MIN, now - 1] {
            let early = plan(at, &["not-held", "beta", "alpha"], false);
            assert_eq!(
                tick(&mut db, at, Some(&early), delay).state.deferred,
                Some(Wait::Dwell)
            );
        }
        assert_eq!(
            tick(&mut db, now, Some(&p), delay).state.deferred,
            Some(Wait::Delay)
        );
        assert_eq!(
            tick(&mut db, now + delay - 1, Some(&p), delay)
                .state
                .deferred,
            Some(Wait::Delay)
        );
        let mut db = fake.db();
        db.open().unwrap();
        let status = tick(&mut db, now + delay, Some(&p), delay);
        assert_eq!(
            status.state.last_switch.unwrap().reason,
            SwitchReason::Fleet
        );
        assert_pair(&db, 1);
    }
}

#[test]
fn a_paced_move_applies_at_once_but_still_counts_toward_the_cap() {
    let fake = Fake::new();
    let mut db = fake.pair(Provider::Claude);
    db.auto(Auto::On, None, START).unwrap();
    for (minute, id, active) in [(0, "beta", 1), (1, "alpha", 0), (2, "beta", 0), (60, "beta", 1)] {
        let now = START + minute * MIN;
        let mut p = plan(now, &[id, "alpha", "beta"], false);
        p.providers[0].paced = true;
        let status = tick(&mut db, now, Some(&p), 5 * MIN);
        assert_eq!(status.state.deferred, (minute == 2).then_some(Wait::HourlyCap));
        assert_eq!(status.state.last_switch.unwrap().reason, SwitchReason::Fleet);
        assert_pair(&db, active);
    }
}

#[test]
fn an_unusable_choice_is_no_reason_to_go_somewhere_else() {
    let fake = Fake::new();
    let mut db = fake.pair(Provider::Claude);
    db.auto(Auto::On, None, START).unwrap();
    for (out, active) in [(false, 0), (true, 1)] {
        let mut p = plan(START, &["not-held", "beta"], out);
        p.providers[0].paced = true;
        let mut live = p.providers[0].ranked[1].clone();
        live.account = db.slots[0].id.clone();
        if !out {
            p.providers[0].ranked.push(live);
        }
        tick(&mut db, START, Some(&p), 0);
        assert_pair(&db, active);
    }
}

#[test]
fn an_account_unread_for_long_can_be_left_for_any_fallback_that_works() {
    let fake = Fake::new();
    let mut db = three(&fake);
    db.auto(Auto::On, None, START).unwrap();
    fake.errors.borrow_mut().insert(db.parked(&db.slots[1]).dir, TRY_LATER);
    // Beta is tried at minutes 30 and 31, then has to wait.
    for minute in 0..=32 {
        let now = START + minute * MIN;
        let mut p = plan(now, &["beta", "gamma"], false);
        p.providers[0].paced = true;
        tick(&mut db, now, Some(&p), 0);
        assert_eq!(db.slots[0].checked_out, minute < 32, "minute {minute}");
    }
    assert!(db.slots[2].checked_out);
}

#[test]
fn an_outage_keeps_a_limit_stop_and_uses_old_figures() {
    let fake = Fake::new();
    let mut db = fake.pair(Provider::Claude);
    db.auto(Auto::On, None, START).unwrap();
    let mut p = plan(START, &["alpha", "beta"], false);
    p.providers[0].paced = true;
    p.expires_at = iso(START + 60 * MIN);
    // The stop comes at minute 4. The kept plan only applies from minute 10.
    for (minute, offline, active) in [(4, false, 0), (10, false, 0), (10, true, 1)] {
        let now = START + minute * MIN;
        db.tick(&Tick {
            provider: Provider::Claude,
            now,
            plan: (offline || minute > 4).then_some(&p),
            offline,
            reading: None,
            stop: (minute == 4).then_some((now, Limit::Usage)),
            delay: 0,
            models: &[],
            latest: &|| Some((now, p.clone(), None)),
        })
        .unwrap();
        assert_pair(&db, active);
    }
}

#[test]
fn the_server_sets_where_a_machine_leaves_by_itself_except_for_one_model() {
    let model = json!([{"kind":"week:opus", "used_pct":98}]);
    let week = json!([{"kind":"week", "used_pct":98}]);
    for (leave_at, used, limits, moves) in [
        (None, 96, json!([]), false),
        (None, 97, json!([]), true),
        (Some(99.0), 98, json!([]), false),
        (Some(99.0), 99, json!([]), true),
        (Some(97.3), 97, json!([]), false),
        (Some(97.3), 98, json!([]), true),
        (Some(99.0), 20, week.clone(), false),
        (Some(98.0), 20, week, true),
        (Some(99.0), 20, model, true),
    ] {
        let fake = Fake::new();
        let mut db = fake.pair(Provider::Claude);
        db.auto(Auto::On, None, START).unwrap();
        let mut p = plan(START, &["alpha", "beta"], false);
        p.providers[0].paced = true;
        p.providers[0].leave_at = leave_at;
        let q = serde_json::from_value(json!({
            "provider":"claude_code", "account":db.slots[0].id, "used_pct":used, "limits":limits,
            "source":"live", "observed_at":iso(START),
        }))
        .unwrap();
        db.tick(&Tick {
            provider: Provider::Claude,
            now: START,
            plan: Some(&p),
            reading: Some(&q),
            stop: None,
            offline: false,
            delay: 0,
            models: &["claude-opus-5".into()],
            latest: &|| Some((START, p.clone(), Some(q.clone()))),
        })
        .unwrap();
        assert_pair(&db, usize::from(moves));
    }
}

#[test]
fn exhausted_account_skips_dwell_and_delay_but_cap_survives_restart() {
    let fake = Fake::new();
    let db = fake.pair(Provider::Claude);
    db.auto(Auto::On, None, START).unwrap();
    for (minute, id, active) in [
        (0, "beta", 1),
        (1, "alpha", 0),
        (2, "beta", 0),
        (60, "beta", 1),
    ] {
        let now = START + minute * MIN;
        let mut db = fake.db();
        db.open().unwrap();
        let status = tick(&mut db, now, Some(&plan(now, &[id], true)), 5 * MIN);
        assert_eq!(
            status.state.deferred,
            (minute == 2).then_some(Wait::HourlyCap)
        );
        assert_eq!(
            status.state.last_switch.unwrap().reason,
            SwitchReason::Limit
        );
        assert_pair(&db, active);
    }
}

#[test]
fn hand_change_or_withdrawn_plan_during_verification_leaves_live_untouched() {
    let fake = Fake::new();
    let mut db = fake.pair(Provider::Claude);
    db.auto(Auto::On, None, START).unwrap();
    let p = plan(START, &["beta"], true);
    let calls = Cell::new(0);
    db.tick(&Tick {
        provider: Provider::Claude,
        now: START,
        plan: Some(&p),
        reading: None,
        stop: None,
        offline: false,
        delay: 0,
        models: &[],
        latest: &|| {
            calls.set(calls.get() + 1);
            (calls.get() != 4).then(|| (START, p.clone(), None))
        },
    })
    .unwrap();
    assert_pair(&db, 0);
    login(&db.claude, "other");
    let before = db.storage.load(&db.claude).unwrap();
    assert_eq!(
        tick(&mut db, START + MIN, Some(&p), 0).state.deferred,
        Some(Wait::LoginChanged)
    );
    assert!(db.storage.load(&db.claude).unwrap() == before);
}

#[test]
fn automatic_refusal_needs_confirmation_after_a_minute_and_network_errors_back_off() {
    for error in [SIGNED_OUT, TRY_LATER] {
        let fake = Fake::new();
        let db = fake.pair(Provider::Claude);
        db.auto(Auto::On, None, START).unwrap();
        fake.errors
            .borrow_mut()
            .insert(db.parked(&db.slots[1]).dir, error);
        let initial = fake.checks.get();
        let p = plan(START, &["beta"], true);
        for elapsed in [0, MIN - 1, MIN] {
            let mut db = fake.db();
            db.open().unwrap();
            let status = tick(&mut db, START + elapsed, Some(&p), 0);
            assert_eq!(status.state.deferred, Some(Wait::Verification));
            assert_eq!(fake.checks.get(), initial + 1 + usize::from(elapsed == MIN));
            assert_eq!(
                db.slots[1].needs_sign_in,
                elapsed == MIN && error == SIGNED_OUT
            );
            assert!(db.slots[0].checked_out);
        }
    }
}

#[test]
fn local_stop_ignores_old_room_until_reset_or_new_reading() {
    for reset in [true, false] {
        let fake = Fake::new();
        let mut db = fake.pair(Provider::Claude);
        db.auto(Auto::On, None, START).unwrap();
        let p = plan(START, &["alpha", "beta"], false);
        let q = serde_json::from_value(json!({
            "provider":"claude_code", "account":db.slots[0].id, "used_pct": 20,
            "source":"cache", "observed_at":iso(START-1), "resets_at":iso(START+MIN),
            "extra_usage":{"enabled":true}
        }))
        .unwrap();
        let ctx = Tick {
            provider: Provider::Claude,
            now: START,
            plan: Some(&p),
            reading: Some(&q),
            stop: Some((START, Limit::Refresh)),
            offline: false,
            delay: 5 * MIN,
            models: &[],
            latest: &|| Some((START, p.clone(), None)),
        };
        db.tick(&ctx).unwrap();
        assert_pair(&db, 0);
        db.tick(&Tick {
            stop: Some((START, Limit::Week)),
            ..ctx
        })
        .unwrap();
        assert_pair(&db, 1);
        let mut p = plan(START, &["alpha"], true);
        db.open().unwrap();
        assert_eq!(
            tick(&mut db, START + 1, Some(&p), 0).state.deferred,
            Some(Wait::NoLogin)
        );
        if !reset {
            p.providers[0].ranked[0].observed_at = iso(START + 2);
        }
        let at = if reset { START + MIN } else { START + 2 };
        tick(&mut db, at, Some(&p), 0);
        assert_pair(&db, 0);
    }
}

#[test]
fn scoped_limit_affects_only_the_model_in_use() {
    let mut p = plan(START, &["alpha", "beta"], false);
    p.providers[0].ranked[0].blocked_models.push("opus".into());
    for (model, active) in [("claude-opus-4", 1), ("claude-sonnet-4", 0)] {
        let fake = Fake::new();
        let mut db = fake.pair(Provider::Claude);
        db.auto(Auto::On, None, START).unwrap();
        db.tick(&Tick {
            provider: Provider::Claude,
            now: START,
            plan: Some(&p),
            reading: None,
            stop: None,
            offline: false,
            delay: 5 * MIN,
            models: &[model.into()],
            latest: &|| Some((START, p.clone(), None)),
        })
        .unwrap();
        assert_pair(&db, active);
    }
}

#[test]
fn automation_respects_command_lock_and_locked_store() {
    let fake = Fake::new();
    let mut db = fake.pair(Provider::Claude);
    db.auto(Auto::On, None, START).unwrap();
    let guard = machine_lock(&fake.tmp.0).unwrap();
    assert!(matches!(machine_lock(&fake.tmp.0), Err(BUSY)));
    drop(guard);
    let before = db.storage.load(&db.claude).unwrap();
    let p = plan(START, &["beta"], true);
    db.storage.keys = Some(&fake.keys);
    fake.keys.locked.set(true);
    assert!(db
        .tick(&Tick {
            provider: Provider::Claude,
            now: START,
            plan: Some(&p),
            reading: None,
            stop: None,
            models: &[],
            offline: false,
            delay: 0,
            latest: &|| Some((START, p.clone(), None)),
        })
        .is_err());
    fake.keys.locked.set(false);
    assert!(db.storage.load(&db.claude).unwrap() == before);
    assert_pair(&db, 0);
}

#[test]
fn recovered_automatic_move_is_counted_once_and_old_response_cannot_move_it_again() {
    let fake = Fake::new();
    let mut db = fake.pair(Provider::Claude);
    db.auto(Auto::On, None, START).unwrap();
    let attempt = switch::Attempt {
        reason: SwitchReason::Limit,
        allowed: &|| Ok(START),
    };
    assert!(
        catch_unwind(AssertUnwindSafe(|| db.attempt(1, attempt, |stage| {
            if stage == Committed {
                panic!("restart");
            }
        })))
        .is_err()
    );
    let mut db = fake.db();
    db.open().unwrap();
    let old = plan(START, &["beta", "other"], true);
    let status = tick(&mut db, START + 1, Some(&old), 0);
    assert_eq!(status.state.deferred, None);
    assert_eq!(status.state.last_switch.unwrap().to, db.slots[1].id);
    assert_pair(&db, 1);
    tick(
        &mut db,
        START + MIN,
        Some(&plan(START + MIN, &["alpha"], true)),
        0,
    );
    assert_pair(&db, 0);
}

#[test]
fn fresh_full_week_with_paid_extra_is_out_and_a_past_reset_is_not() {
    for (offset, active) in [(MIN, 1), (-MIN, 0)] {
        let fake = Fake::new();
        let mut db = fake.pair(Provider::Claude);
        db.auto(Auto::On, None, START).unwrap();
        let p = plan(START, &["alpha", "beta"], false);
        let q = serde_json::from_value(json!({
            "provider":"claude_code", "account":db.slots[0].id, "used_pct": 100,
            "source":"live", "observed_at":iso(START), "resets_at":iso(START+offset),
            "extra_usage":{"enabled":true, "used_cents":1, "limit_cents":500},
        }))
        .unwrap();
        db.tick(&Tick {
            provider: Provider::Claude,
            now: START,
            plan: Some(&p),
            reading: Some(&q),
            stop: None,
            offline: false,
            delay: 5 * MIN,
            models: &[],
            latest: &|| Some((START, p.clone(), Some(q.clone()))),
        })
        .unwrap();
        assert_pair(&db, active);
    }
}

#[test]
fn cached_room_and_extra_credit_cannot_clear_a_stop_but_a_new_local_figure_can() {
    let fake = Fake::new();
    let mut db = fake.pair(Provider::Claude);
    db.auto(Auto::On, None, START).unwrap();
    let p = plan(START, &["alpha"], false);
    for (at, used, expected) in [
        (START, Some(20), Some(Wait::NoLogin)),
        (START + 1, None, Some(Wait::NoLogin)),
        (START + 2, Some(5), None),
    ] {
        let q = serde_json::from_value(json!({
            "provider":"claude_code", "account":db.slots[0].id, "used_pct": used,
            "source":"live", "observed_at":iso(at), "extra_usage":{"enabled":true},
        }))
        .unwrap();
        let status = db
            .tick(&Tick {
                provider: Provider::Claude,
                now: at,
                plan: Some(&p),
                reading: Some(&q),
                stop: (at == START).then_some((START, Limit::Usage)),
                offline: false,
                delay: 0,
                models: &[],
                latest: &|| Some((at, p.clone(), Some(q.clone()))),
            })
            .unwrap();
        assert_eq!(status.state.deferred, expected);
    }
    assert_pair(&db, 0);
}

#[test]
fn recheck_in_flight_only_cancels_when_the_move_is_no_longer_valid() {
    let now = START + 30 * MIN;
    for change in [
        "refresh",
        "other",
        "removed",
        "models",
        "room",
        "stay",
        "expired",
        "withdrawn",
    ] {
        let fake = Fake::new();
        let mut db = fake.pair(Provider::Claude);
        db.auto(Auto::On, None, START).unwrap();
        let p = if change == "stay" {
            plan(now, &["beta", "alpha"], false)
        } else {
            plan(now, &["beta", "gamma"], true)
        };
        let mut next = p.clone();
        next.version += 1;
        next.providers[0].ranked[0].observed_at = iso(now);
        match change {
            "other" => {
                next.providers[0].ranked.reverse();
                let mut codex = next.providers[0].clone();
                codex.provider = Provider::Codex.wire();
                next.providers.insert(0, codex);
            }
            "removed" => {
                next.providers[0].ranked.remove(0);
            }
            "models" => next.providers[0].ranked[0]
                .blocked_models
                .push("opus".into()),
            "room" => next = plan(now + 1, &["beta", "alpha"], false),
            "stay" => next.providers[0].ranked.reverse(),
            "expired" => next.expires_at = iso(now),
            _ => (),
        }
        let calls = Cell::new(0);
        let status = db
            .tick(&Tick {
                provider: Provider::Claude,
                now,
                plan: Some(&p),
                reading: None,
                models: &[],
                offline: false,
                delay: 0,
                stop: None,
                latest: &|| {
                    calls.set(calls.get() + 1);
                    if calls.get() < 4 {
                        Some((now, p.clone(), None))
                    } else {
                        (change != "withdrawn").then(|| (now + 1, next.clone(), None))
                    }
                },
            })
            .unwrap();
        assert!(calls.get() >= 4);
        if !matches!(change, "refresh" | "other") {
            assert_pair(&db, 0);
            assert_eq!(status.state.deferred, Some(Wait::NoPlan));
            db.open().unwrap();
            tick(&mut db, now + 2, Some(&plan(now + 2, &["beta"], true)), 0);
        }
        assert_pair(&db, 1);
    }
}

fn three(fake: &Fake) -> AccountsDb<'_> {
    let mut db = fake.pair(Provider::Claude);
    fake.next.set("gamma");
    db.add(Provider::Claude, false, |_| unreachable!()).unwrap();
    db
}

#[test]
fn retrying_one_slot_never_blocks_a_healthy_fallback() {
    for (error, attempts) in [(TRY_LATER, 1), (SIGNED_OUT, 1), (SIGNED_OUT, 2)] {
        let fake = Fake::new();
        let mut db = three(&fake);
        db.auto(Auto::On, None, START).unwrap();
        fake.errors
            .borrow_mut()
            .insert(db.parked(&db.slots[1]).dir, error);
        let p = plan(START, &["beta", "gamma"], true);
        for n in 0..attempts {
            tick(&mut db, START + n * MIN, Some(&p), 0);
        }
        db.open().unwrap();
        assert_eq!(db.slots[1].needs_sign_in, attempts == 2);
        tick(&mut db, START + (attempts - 1) * MIN + 10_000, Some(&p), 0);
        assert!(db.slots[2].checked_out);
    }
}

#[test]
fn refusals_expire_and_cannot_confirm_another_slot() {
    let fake = Fake::new();
    let mut db = three(&fake);
    db.auto(Auto::On, None, START).unwrap();
    fake.fail.set(true);
    for (minute, id) in [(0, "beta"), (1, "gamma"), (31, "beta")] {
        let now = START + minute * MIN;
        tick(&mut db, now, Some(&plan(now, &[id], true)), 0);
        db.open().unwrap();
        assert!(db.slots.iter().all(|s| !s.needs_sign_in));
    }
}

#[test]
fn server_clock_skew_preserves_plan_lifetime_reading_order_and_post_stop_room() {
    use aoc_protocol::wire::SnapshotResponse;
    for skew in [-2 * MIN, 2 * MIN] {
        let server = START + skew;
        let mut reply: SnapshotResponse = serde_json::from_str(include_str!(
            "../../../../../fixtures/protocol/snapshot-response.json"
        ))
        .unwrap();
        reply.received_at = iso(server);
        reply.account_plan = Some(plan(server, &["alpha", "beta"], false));
        let p = worker::local_plan(&reply, START, Provider::Claude).unwrap();
        assert_eq!(p.version, server);
        assert_eq!(p.expires_at, iso(START + 5 * MIN));
        assert_eq!(p.providers[0].ranked[0].observed_at, iso(START - 1));
        let fake = Fake::new();
        let mut db = fake.pair(Provider::Claude);
        db.auto(Auto::On, None, START - MIN).unwrap();
        let q = serde_json::from_value::<aoc_protocol::wire::QuotaReading>(json!({
            "provider":"claude_code", "account":db.slots[0].id, "used_pct":100,
            "source":"live", "observed_at":iso(START), "resets_at":iso(START + MIN),
        }))
        .unwrap();
        let ctx = Tick {
            provider: Provider::Claude,
            now: START,
            plan: Some(&p),
            reading: None,
            stop: Some((START - 2, Limit::Usage)),
            models: &[],
            offline: false,
            delay: 0,
            latest: &|| Some((START, p.clone(), None)),
        };
        db.tick(&ctx).unwrap();
        assert_pair(&db, 0);
        db.tick(&Tick {
            reading: Some(&q),
            stop: None,
            latest: &|| Some((START, p.clone(), Some(q.clone()))),
            ..ctx
        })
        .unwrap();
        assert_pair(&db, 1);
    }
}

#[test]
fn a_broken_parked_login_does_not_disable_the_other_slots() {
    for case in ["corrupt", "mismatch", "signed-out"] {
        let fake = Fake::new();
        let mut db = three(&fake);
        let bad = db.parked(&db.slots[1]);
        if case == "mismatch" {
            login(&bad, "wrong");
        } else {
            fs::write(bad.credentials(), "{").unwrap();
        }
        db.slots[1].needs_sign_in = case == "signed-out";
        db.auto(Auto::On, None, START).unwrap();
        let status = tick(
            &mut db,
            START,
            Some(&plan(START, &["beta", "gamma"], true)),
            0,
        );
        assert!(!status.held[1].usable);
        assert!(db.slots[2].checked_out);
    }
}

#[test]
fn unreadable_control_fails_closed_and_never_strands_a_verified_switch() {
    for interrupt in [false, true] {
        let fake = Fake::new();
        let mut db = fake.pair(Provider::Claude);
        db.auto(Auto::On, None, START).unwrap();
        let path = db.root.join("auto.json");
        fs::write(&path, "{").unwrap();
        assert_eq!(
            db.auto_status(Some(Provider::Claude)).trim(),
            "Automatic Claude switching: off (cannot read auto.json)"
        );
        assert!(db.list().contains("off (cannot read auto.json)"));
        db.auto(Auto::Status, None, START).unwrap();
        let status = tick(&mut db, START, Some(&plan(START, &["beta"], true)), 0);
        assert_eq!(status.state.automation, AccountAutomation::Off);
        assert_pair(&db, 0);
        db.switch(0).unwrap();
        if interrupt {
            assert!(catch_unwind(AssertUnwindSafe(|| db.switch_with(1, |state| {
                if state == Verified {
                    panic!("interrupt");
                }
            })))
            .is_err());
            fs::remove_file(&path).unwrap();
            fs::create_dir(&path).unwrap();
        } else {
            db.switch(1).unwrap();
        }
        let mut db = fake.db();
        db.open().unwrap();
        assert_pair(&db, 1);
        fake.next.set("gamma");
        db.add(Provider::Claude, false, |_| unreachable!()).unwrap();
        assert_eq!(db.slots.len(), 3);
        if !interrupt {
            db.auto(Auto::Off, None, START).unwrap();
            assert_eq!(
                db.auto_status(Some(Provider::Claude)).trim(),
                "Automatic Claude switching: off"
            );
        }
    }
}

#[test]
fn unread_and_delay_require_continuous_valid_offers() {
    for gap in ["missing", "expired", "older", "sleep", "continuous"] {
        let fake = Fake::new();
        let mut db = fake.pair(Provider::Claude);
        db.auto(Auto::On, None, START).unwrap();
        for minute in 0..=30 {
            if gap == "sleep" && (1..30).contains(&minute) {
                continue;
            }
            let now = START + minute * MIN;
            let mut p = plan(now, &["beta"], false);
            let mut offer = Some(&p);
            if minute == 15 {
                match gap {
                    "missing" => offer = None,
                    "expired" => {
                        p.expires_at = iso(now);
                        offer = Some(&p);
                    }
                    "older" => {
                        p.version = START;
                        offer = Some(&p);
                    }
                    _ => (),
                }
            }
            tick(&mut db, now, offer, 0);
        }
        assert_pair(&db, usize::from(gap == "continuous"));
    }
    let fake = Fake::new();
    let mut db = fake.pair(Provider::Claude);
    db.auto(Auto::On, None, START).unwrap();
    for minute in [30, 36] {
        let now = START + minute * MIN;
        let p = plan(now, &["beta", "alpha"], false);
        assert_eq!(
            tick(&mut db, now, Some(&p), MIN).state.deferred,
            Some(Wait::Delay)
        );
    }
}

#[test]
fn off_and_paused_skip_the_worker_lock_until_a_change_or_refresh() {
    let fake = Fake::new();
    let mut db = fake.pair(Provider::Claude);
    let mut cache = auto::Cache::default();
    db.storage.keys = Some(&fake.keys);
    for paused in [false, true] {
        if paused {
            db.auto(Auto::On, None, START).unwrap();
            db.switch(1).unwrap();
        }
        let reads = fake.keys.reads.get();
        assert!(!cache.idle(&db.root, Provider::Claude, START));
        db.tick_cached(
            &Tick {
                provider: Provider::Claude,
                now: START,
                plan: None,
                stop: None,
                reading: None,
                offline: false,
                delay: 0,
                models: &[],
                latest: &|| unreachable!(),
            },
            &mut cache,
        )
        .unwrap();
        let _lock = machine_lock(&fake.tmp.0).unwrap();
        assert!(cache.idle(&db.root, Provider::Claude, START + 10_000));
        assert!(!cache.idle(&db.root, Provider::Claude, START + 3 * MIN));
        assert_eq!(fake.keys.reads.get(), reads);
        for marker in ["switch.json", STAGE] {
            let path = db.root.join(marker);
            fs::write(&path, []).unwrap();
            assert!(!cache.idle(&db.root, Provider::Claude, START + MIN));
            fs::remove_file(path).unwrap();
        }
        if paused {
            db.auto(Auto::On, None, START).unwrap();
            assert!(!cache.idle(&db.root, Provider::Claude, START + MIN));
        }
    }
}

#[test]
fn unchanged_heartbeats_cache_logins_but_switches_always_inspect_again() {
    let fake = Fake::new();
    let mut db = three(&fake);
    db.auto(Auto::On, None, START).unwrap();
    db.storage.keys = Some(&fake.keys);
    let mut cache = auto::Cache::default();
    for elapsed in [0, 10_000, 2 * MIN, 3 * MIN] {
        let now = START + elapsed;
        let p = plan(now, &["alpha"], false);
        db.tick_cached(
            &Tick {
                provider: Provider::Claude,
                now,
                plan: Some(&p),
                stop: None,
                reading: None,
                offline: false,
                delay: 0,
                models: &[],
                latest: &|| unreachable!(),
            },
            &mut cache,
        )
        .unwrap();
        assert_eq!(fake.keys.reads.get(), if elapsed < 3 * MIN { 3 } else { 6 });
    }
    // An unreported change to a parked login must be found before choosing the target.
    login(&db.parked(&db.slots[1]), "wrong");
    let now = START + 3 * MIN + 10_000;
    let p = plan(now, &["beta", "gamma"], true);
    let status = db
        .tick_cached(
            &Tick {
                provider: Provider::Claude,
                now,
                plan: Some(&p),
                stop: None,
                reading: None,
                offline: false,
                delay: 0,
                models: &[],
                latest: &|| Some((now, p.clone(), None)),
            },
            &mut cache,
        )
        .unwrap();
    assert!(!status.held[1].usable);
    assert!(db.slots[2].checked_out);
}

#[test]
fn a_new_usable_fleet_choice_matters_only_for_ordinary_moves() {
    let now = START + 30 * MIN;
    for out in [true, false] {
        let fake = Fake::new();
        let mut db = three(&fake);
        db.auto(Auto::On, None, START).unwrap();
        let mut p = plan(now, &["beta", "gamma", "alpha"], out);
        if out {
            p.providers[0].ranked.pop();
        }
        let mut next = p.clone();
        next.providers[0].ranked.swap(0, 1);
        next.version += 1;
        let checked = fake.checks.get();
        db.tick(&Tick {
            provider: Provider::Claude,
            now,
            plan: Some(&p),
            stop: None,
            reading: None,
            offline: false,
            delay: 0,
            models: &[],
            latest: &|| {
                let offer = if fake.checks.get() == checked {
                    &p
                } else {
                    &next
                };
                Some((now, offer.clone(), None))
            },
        })
        .unwrap();
        assert_eq!(db.slots[1].checked_out, out);
        if !out {
            tick(&mut db, now + 1, Some(&next), 0);
            assert!(db.slots[2].checked_out);
        }
    }
}

// Uses the real login Keychain with a throwaway entry, so run it by hand in a desktop session:
// cargo test -p aoc-observer real_keychain -- --ignored
#[cfg(target_os = "macos")]
#[test]
#[ignore]
fn real_keychain_round_trip() {
    let keys = keychain::Login::default();
    let service = format!("aoc-test-{}", std::process::id());
    assert_eq!(keys.read(&service).unwrap(), None);
    let login = |token: &str| {
        json!({
            "claudeAiOauth": { "accessToken": token, "refreshToken": "x".repeat(108), "expiresAt": 1 },
            "mcpOAuth": { "it's \"quoted\" \\ back": { "note": "caf\u{e9}", "pad": "y".repeat(1500) } }
        })
    };
    let (first, second) = (login("dummy-one"), login("dummy-two"));
    let wrote = keys.write(&service, Some(&first));
    let read = keys.read(&service);
    let updated = keys.write(&service, Some(&second));
    let reread = keys.read(&service);
    let removed = keys.write(&service, None);
    assert_eq!(wrote, Ok(()));
    assert_eq!(read, Ok(Some(first)));
    assert_eq!(updated, Ok(()));
    assert_eq!(reread, Ok(Some(second)));
    assert_eq!(removed, Ok(()));
    assert_eq!(keys.read(&service), Ok(None));
}

fn codex_plan(now: i64, ids: &[&str], out: bool) -> AccountPlan {
    let mut p = plan(now, ids, out);
    p.providers[0].provider = Provider::Codex.wire();
    for (r, id) in p.providers[0].ranked.iter_mut().zip(ids) {
        r.account = quota::account_key("codex", id);
    }
    p
}

fn both(fake: &Fake) -> AccountsDb<'_> {
    let mut db = fake.pair(Provider::Claude);
    login(&db.codex, "alpha");
    db.add(Provider::Codex, false, |_| Ok(true)).unwrap();
    db
}

fn codex_tick(db: &mut AccountsDb<'_>, now: i64, plan: &AccountPlan) -> Result<auto::Report> {
    db.tick(&Tick {
        provider: Provider::Codex,
        now,
        plan: Some(plan),
        offline: false,
        delay: 0,
        models: &[],
        reading: None,
        stop: None,
        latest: &|| Some((now, plan.clone(), None)),
    })
}

#[test]
fn codex_locks_auth_before_json_and_never_removes_or_truncates_either() {
    let tmp = Temp::new();
    let home = Home::parked(tmp.0.clone(), Provider::Codex);
    let auth = home.dir.join("auth.lock");
    let json = home.dir.join("auth.json.lock");
    drop(locks::Locks::take(&home).unwrap());
    for path in [&auth, &json] {
        assert!(path.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        fs::write(path, "keep").unwrap();
    }
    let second = homes::lock_file(&home.dir, "auth.json.lock").unwrap();
    second.lock().unwrap();
    let start = std::time::Instant::now();
    std::thread::scope(|scope| {
        let waiting = scope.spawn(|| locks::Locks::take(&home));
        let first = homes::lock_file(&home.dir, "auth.lock").unwrap();
        loop {
            if matches!(first.try_lock(), Err(fs::TryLockError::WouldBlock)) {
                break;
            }
            first.unlock().unwrap();
            assert!(start.elapsed() < Duration::from_secs(2));
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(matches!(waiting.join().unwrap(), Err(locks::BUSY)));
    });
    assert!(start.elapsed() >= Duration::from_secs(2));
    drop(second);
    let guard = locks::Locks::take(&home).unwrap();
    for name in ["auth.lock", "auth.json.lock"] {
        assert!(matches!(
            homes::lock_file(&home.dir, name).unwrap().try_lock(),
            Err(fs::TryLockError::WouldBlock)
        ));
    }
    drop(guard);
    for path in [auth, json] {
        assert_eq!(fs::read_to_string(path).unwrap(), "keep");
    }
}

#[test]
fn codex_rejects_multiple_sessions_in_either_home_before_verification() {
    for live in [true, false] {
        let fake = Fake::new();
        let mut db = fake.pair(Provider::Codex);
        let path = if live {
            db.codex.credentials()
        } else {
            db.parked(&db.slots[1]).credentials()
        };
        let mut auth: Value = files::json(&path).unwrap().unwrap();
        auth["other_sessions"] = json!([{}]);
        files::save(&path, &auth).unwrap();
        let checks = fake.checks.get();
        assert!(db
            .switch(1)
            .unwrap_err()
            .contains("multiple saved sessions"));
        assert_eq!(fake.checks.get(), checks);
        assert!(files::json::<Value>(&path).unwrap().unwrap() == auth);
        auth["other_sessions"] = json!([]);
        files::save(&path, &auth).unwrap();
        assert_pair(&db, 0);
    }
}

#[test]
fn codex_rejects_a_symlink_to_auth() {
    let fake = Fake::new();
    let mut db = fake.pair(Provider::Codex);
    let path = db.codex.credentials();
    let other = db.codex.dir.join("target.json");
    fs::rename(&path, &other).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&other, &path).unwrap();
    #[cfg(windows)]
    if let Err(e) = std::os::windows::fs::symlink_file(&other, &path) {
        if e.raw_os_error() == Some(1314) {
            return;
        } // No symlink privilege.
        panic!("{e}");
    }
    assert!(db.switch(1).unwrap_err().contains("symlink"));
    assert!(path.is_symlink());
    assert!(db.slots[0].checked_out);
}

fn expiring(db: &AccountsDb<'_>) {
    let file = db.codex.credentials();
    let mut auth: Value = files::json(&file).unwrap().unwrap();
    // Synthetic JWT payload with exp = START / 1000.
    auth["tokens"]["access_token"] = json!("x.eyJleHAiOjE4MDAwMDAwMDB9.x");
    files::save(&file, &auth).unwrap();
}

#[test]
fn codex_renewal_guard_includes_both_edges_and_does_not_back_off_the_slot() {
    for delta in [-6 * MIN - 1, -6 * MIN, 0, 2 * MIN, 2 * MIN + 1] {
        let fake = Fake::new();
        let mut db = fake.pair(Provider::Codex);
        expiring(&db);
        let now = START + delta;
        db.auto(Auto::On, Some(Provider::Codex), now).unwrap();
        let checks = fake.checks.get();
        let busy = (-6 * MIN..=2 * MIN).contains(&delta);
        let status = codex_tick(&mut db, now, &codex_plan(now, &["beta"], true)).unwrap();
        assert_eq!(status.state.deferred, busy.then_some(Wait::Busy));
        assert_eq!(fake.checks.get(), checks + usize::from(!busy));
        db.open().unwrap();
        assert!(db.slots[1].retry.is_none());
        assert_pair(&db, usize::from(!busy));
    }
}

#[test]
fn codex_rechecks_renewal_under_both_locks_after_the_online_check() {
    let fake = Fake::new();
    let mut db = fake.pair(Provider::Codex);
    expiring(&db);
    let checks = fake.checks.get();
    let home = db.codex.dir.clone();
    let result = db.attempt(
        1,
        switch::Attempt {
            reason: SwitchReason::Manual,
            allowed: &|| {
                let checked = fake.checks.get() > checks;
                for name in ["auth.lock", "auth.json.lock"] {
                    let file = homes::lock_file(&home, name).unwrap();
                    assert_eq!(file.try_lock().is_err(), checked);
                }
                Ok(START - 6 * MIN - i64::from(!checked))
            },
        },
        |_| unreachable!(),
    );
    assert_eq!(result, Err(login::RENEWING));
    assert_eq!(fake.checks.get(), checks + 1);
    assert_pair(&db, 0);
}

#[test]
fn flat_automation_migrates_once_and_manual_use_pauses_only_its_provider() {
    let fake = Fake::new();
    let mut db = both(&fake);
    let path = db.root.join("auto.json");
    let old = json!({
        "automation":"on", "since":START, "moves":[START-1], "version":START,
        "waiting":{"through": START+MIN,"unread":null,"pending":null}, "stopped":[], "last_switch":null
    });
    files::save(&path, &old).unwrap();
    let list = db.list();
    assert!(list.contains("Claude switching: on") && list.contains("Codex switching: off"));
    db.auto(Auto::On, Some(Provider::Codex), START).unwrap();
    db.switch(3).unwrap();
    let state = files::json::<Value>(&path).unwrap().unwrap();
    assert_eq!(state["claude"], old);
    assert_eq!(state["codex"]["automation"], "paused_by_hand");
    let status = db.auto_status(Some(Provider::Codex));
    assert!(status.contains(state["codex"]["last_switch"]["at"].as_str().unwrap()));
    assert!(status.contains("VS Code") && status.contains("reloaded"));
    db.auto(Auto::On, None, START).unwrap();
    db.switch(0).unwrap();
    assert!(db.list().contains("Claude switching: paused by hand"));
    assert!(db.list().contains("Codex switching: on"));
    db.auto(Auto::Off, None, START).unwrap();
    assert_eq!(db.auto_status(None).matches("switching: off").count(), 2);
}

#[test]
fn one_unreadable_login_does_not_block_the_other_provider() {
    for bad in auto::PROVIDERS {
        let fake = Fake::new();
        let mut db = both(&fake);
        db.auto(Auto::On, None, START).unwrap();
        fs::write(db.live(bad).credentials(), "{").unwrap();
        let claude = plan(START, &["beta"], true);
        let codex = codex_plan(START, &["beta"], true);
        if bad == Provider::Claude {
            assert!(db
                .tick(&Tick {
                    provider: bad,
                    now: START,
                    plan: Some(&claude),
                    offline: false,
                    delay: 0,
                    stop: None,
                    models: &[],
                    reading: None,
                    latest: &|| unreachable!(),
                })
                .is_err());
            codex_tick(&mut db, START, &codex).unwrap();
            assert!(db.slots[3].checked_out);
        } else {
            assert!(codex_tick(&mut db, START, &codex).is_err());
            tick(&mut db, START, Some(&claude), 0);
            assert!(db.slots[1].checked_out);
        }
        db.auto(Auto::Off, None, START).unwrap();
        db.auto(Auto::On, None, START).unwrap();
        assert!(db.auto_status(Some(bad)).contains("switching: off"));
        assert_eq!(db.auto_status(None).matches("switching: on").count(), 1);
    }
}

#[test]
fn provider_versions_retries_and_hourly_caps_are_independent() {
    let fake = Fake::new();
    let mut db = both(&fake);
    db.auto(Auto::On, None, START).unwrap();
    let mut claude = plan(START, &["beta"], true);
    claude.version += 100 * MIN;
    let first = codex_plan(START, &["beta"], true);
    assert_eq!(
        codex_tick(&mut db, START, &claude).unwrap().state.deferred,
        Some(Wait::NoPlan)
    );
    fake.errors
        .borrow_mut()
        .insert(db.parked(&db.slots[1]).dir, TRY_LATER);
    assert_eq!(
        tick(&mut db, START, Some(&claude), 0).state.deferred,
        Some(Wait::Verification)
    );
    codex_tick(&mut db, START, &first).unwrap();
    assert!(db.slots[3].checked_out);
    let now = START + MIN;
    codex_tick(&mut db, now, &codex_plan(now, &["alpha"], true)).unwrap();
    db.open().unwrap();
    fake.errors.borrow_mut().clear();
    assert_eq!(
        codex_tick(&mut db, now, &codex_plan(now, &["beta"], true))
            .unwrap()
            .state
            .deferred,
        Some(Wait::HourlyCap)
    );
    tick(&mut db, now, Some(&claude), 0);
    assert!(db.slots[1].checked_out && db.slots[2].checked_out);
    let state: Value = files::json(&db.root.join("auto.json")).unwrap().unwrap();
    assert_eq!(state["claude"]["moves"].as_array().unwrap().len(), 1);
    assert_eq!(state["codex"]["moves"].as_array().unwrap().len(), 2);
}

#[test]
fn codex_ignores_claude_stops_and_uses_a_fresh_local_limit() {
    let fake = Fake::new();
    let mut db = fake.pair(Provider::Codex);
    db.auto(Auto::On, None, START).unwrap();
    let p = codex_plan(START, &["alpha", "beta"], false);
    for (age, used, active) in [(0, 96, 0), (6 * MIN, 100, 0), (0, 97, 1)] {
        let q: aoc_protocol::wire::QuotaReading = serde_json::from_value(json!({
            "provider":"codex", "account":db.slots[0].id, "used_pct":used,
            "source":"transcript", "observed_at":iso(START-age)
        }))
        .unwrap();
        db.tick(&Tick {
            provider: Provider::Codex,
            now: START,
            plan: Some(&p),
            offline: false,
            delay: 5 * MIN,
            models: &[],
            reading: Some(&q),
            stop: Some((START, Limit::Week)),
            latest: &|| Some((START, p.clone(), Some(q.clone()))),
        })
        .unwrap();
        assert_pair(&db, active);
    }
}

#[test]
fn slow_codex_probe_gets_eof_without_being_killed() {
    use std::io::Read;
    const KEY: &str = "AOC_TEST_CODEX_PROBE";
    if std::env::var_os(KEY).is_some() {
        std::io::stdin().read_to_end(&mut vec![]).unwrap();
        std::thread::sleep(Duration::from_millis(350));
        fs::write("exited", []).unwrap();
        return;
    }
    let tmp = Temp::new();
    let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
    cmd.args([
        "--exact",
        "core::accounts::tests::slow_codex_probe_gets_eof_without_being_killed",
    ])
    .env(KEY, "1")
    .current_dir(&tmp.0);
    assert_eq!(
        cli::run_check(cmd, cli::Check::Codex, Duration::from_millis(200)),
        Err(TRY_LATER)
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !tmp.0.join("exited").exists() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn auto_accepts_an_optional_provider_after_the_action() {
    use clap::Parser;
    #[derive(Parser)]
    struct Args {
        #[command(subcommand)]
        accounts: Accounts,
    }
    for action in ["on", "off", "status"] {
        for p in [None, Some(Provider::Claude), Some(Provider::Codex)] {
            let args = Args::try_parse_from(
                ["accounts", "auto", action]
                    .into_iter()
                    .chain(p.map(Provider::name)),
            )
            .unwrap();
            assert!(matches!(args.accounts, Accounts::Auto { provider, .. } if provider == p));
        }
    }
}

#[test]
fn a_stalled_recovery_does_not_own_the_other_providers_journal() {
    for interrupted in auto::PROVIDERS {
        let fake = Fake::new();
        let mut db = both(&fake);
        db.auto(Auto::On, None, START).unwrap();
        let slot = if interrupted == Provider::Claude {
            1
        } else {
            3
        };
        assert!(
            catch_unwind(AssertUnwindSafe(|| db.switch_with(slot, |state| {
                if state == Verified {
                    panic!("interrupt");
                }
            })))
            .is_err()
        );
        let path = db.root.join(switch::journal(interrupted));
        if interrupted == Provider::Codex {
            // Upgrade with an old shared journal still pending.
            fs::rename(&path, db.root.join("switch.json")).unwrap();
        }
        let live = db.live(interrupted).credentials();
        let login = fs::read(&live).unwrap();
        fs::write(&live, "{").unwrap();
        let mut db = fake.db();
        assert!(db.open_for(Some(interrupted)).is_err());
        if interrupted == Provider::Claude {
            db.open_for(Some(Provider::Codex)).unwrap();
            codex_tick(&mut db, START, &codex_plan(START, &["beta"], true)).unwrap();
        } else {
            db.open_for(Some(Provider::Claude)).unwrap();
            tick(&mut db, START, Some(&plan(START, &["beta"], true)), 0);
        }
        assert!(path.is_file());
        fs::write(live, login).unwrap();
        db.open().unwrap();
        assert!(!path.exists());
        for i in [1, 3] {
            assert!(db.slots[i].checked_out);
            assert!(db.parked_identity(&db.slots[i]).unwrap().is_none());
        }
    }
}

#[test]
fn a_damaged_claude_journal_does_not_block_codex() {
    let fake = Fake::new();
    let db = both(&fake);
    db.auto(Auto::On, None, START).unwrap();
    fs::write(db.root.join("switch.json"), "{").unwrap();
    let mut db = fake.db();
    assert!(db.open_for(Some(Provider::Claude)).is_err());
    let mut db = fake.db();
    db.open_for(Some(Provider::Codex)).unwrap();
    codex_tick(&mut db, START, &codex_plan(START, &["beta"], true)).unwrap();
    assert!(db.slots[3].checked_out);
}

#[test]
fn an_unreadable_control_file_is_replaced_only_by_turning_both_off() {
    let fake = Fake::new();
    let db = both(&fake);
    db.auto(Auto::On, None, START).unwrap();
    let path = db.root.join("auto.json");
    fs::write(&path, "{").unwrap();
    for (action, only) in [
        (Auto::On, None),
        (Auto::On, Some(Provider::Claude)),
        (Auto::Off, Some(Provider::Claude)),
    ] {
        assert!(db.auto(action, only, START).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"{");
    }
    db.auto(Auto::Off, None, START).unwrap();
    db.auto(Auto::On, None, START).unwrap();
    assert_eq!(db.auto_status(None).matches("switching: on").count(), 2);
}

#[test]
fn a_quota_pass_during_a_switch_does_not_undo_a_local_limit() {
    let fake = Fake::new();
    let mut db = fake.pair(Provider::Codex);
    db.auto(Auto::On, None, START).unwrap();
    let p = codex_plan(START, &["alpha", "beta"], false);
    let q: aoc_protocol::wire::QuotaReading = serde_json::from_value(json!({
        "provider":"codex", "account":db.slots[0].id, "used_pct":97,
        "source":"transcript", "observed_at":iso(START)
    }))
    .unwrap();
    db.tick(&Tick {
        provider: Provider::Codex,
        now: START,
        plan: Some(&p),
        offline: false,
        delay: 5 * MIN,
        models: &[],
        reading: Some(&q),
        stop: None,
        latest: &|| Some((START, p.clone(), None)),
    })
    .unwrap();
    assert_pair(&db, 1);
}

#[cfg(unix)]
#[test]
fn a_codex_reply_counts_even_when_the_check_exits_slowly() {
    let mut cmd = std::process::Command::new("/bin/sh");
    cmd.args([
        "-c",
        r#"echo '{"id":1,"error":{"code":401,"message":"unauthorized"}}'; cat >/dev/null; sleep 1.5"#,
    ]);
    assert_eq!(
        cli::run_check(cmd, cli::Check::Codex, Duration::from_secs(20)),
        Err(SIGNED_OUT)
    );
}
