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
    data: RefCell<HashMap<String, Value>>,
}

impl Keychain for Keys {
    fn read(&self, service: &str) -> Result<Option<Value>> {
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
}

impl cli::Cli for Fake {
    fn login(&self, provider: Provider, dir: &Path, _: bool) -> Result<()> {
        assert_eq!(dir.parent().unwrap(), self.tmp.0.join("logins"));
        login(&Home::parked(dir.into(), provider), self.next.get());
        Ok(())
    }
    fn check(&self, _: Provider, dir: &Path) -> Result<Value> {
        assert_eq!(dir.parent().unwrap(), self.tmp.0.join("logins"));
        if self.fail.get() {
            return Err(SIGNED_OUT);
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
        db.add(provider, false, |_| Ok(true)).unwrap();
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
        assert!(db.signed_in(slot).unwrap());
        let stored = db.storage.load(&db.parked(slot)).unwrap();
        assert_eq!(stored == Login::default(), i == active);
        let owned = if i == active {
            db.storage.load(db.live(slot.provider)).unwrap()
        } else {
            stored
        };
        let id = ["alpha", "beta"][i];
        assert!(owned.auth.to_string().contains(&format!("rotate-{id}")));
    }
    assert!(!db.root.join("switch.json").exists());
    assert!(!db.root.join(STAGE).exists());
}

fn age(path: &Path, secs: u64) {
    #[cfg(unix)]
    let file = fs::File::open(path).unwrap();
    #[cfg(windows)]
    let file = {
        use std::os::windows::fs::OpenOptionsExt;
        fs::File::options()
            .access_mode(0x180)
            .custom_flags(0x02000000)
            .open(path)
            .unwrap()
    };
    file.set_modified(SystemTime::now() - Duration::from_secs(secs))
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
                for name in [INDEX, "switch.json"] {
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
        assert!(!db.root.join("switch.json").exists());
        for moment in [OutgoingSaved, Installed, Verified, Committed] {
            let fake = Fake::new();
            let mut db = fake.pair(provider);
            let live = db.live(provider).clone();
            let path = live.credentials();
            assert!(db
                .switch_with(1, |state| {
                    if state == moment {
                        let mut value = files::json::<Value>(&path).unwrap().unwrap();
                        if provider == Provider::Claude {
                            value["claudeAiOauth"]["refreshToken"] = "new generation".into();
                        } else {
                            value["tokens"]["refresh_token"] = "new generation".into();
                        }
                        files::save(&path, &value).unwrap();
                    }
                })
                .is_err());
            let renewed = fs::read(&path).unwrap();
            assert!(fake.db().open().is_err());
            assert!(fs::read(&path).unwrap() == renewed);
            login(&live, "other");
            let manual = fs::read(&path).unwrap();
            assert!(fake.db().open().is_err());
            assert!(fs::read(&path).unwrap() == manual);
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
        assert!(!db.signed_in(&db.slots[1]).unwrap());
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
    assert!(!db.root.join("switch.json").exists());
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
    let lock = homes::try_account(&tmp.0, "test").unwrap().unwrap();
    let cli = cli::Native {
        home: &tmp.0,
        lock: &lock,
    };
    script(
        &program,
        r#"
        test "$CLAUDE_CONFIG_DIR" = "$HOME" || exit 2
        case "$*" in
          *"-p /usage") touch checked ;;
          *"auth status --json") test -f checked || exit 2; echo '{"loggedIn":true}' ;;
          *) exit 2 ;;
        esac"#,
    );
    let response = cli.verify(&program, Provider::Claude, &tmp.0).unwrap();
    assert_eq!(response["loggedIn"], true);
    script(&program, "echo 'do not print this' >&2; exit 1");
    assert_eq!(cli.verify(&program, Provider::Claude, &tmp.0), Err(SIGN_IN));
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
            assert!(db.signed_in(&db.slots[0]).unwrap());
            let live = db.live(p);
            fs::remove_file(live.credentials()).unwrap();
            if let Some(path) = &live.config {
                fs::remove_file(path).unwrap();
            }
            assert!(!db.signed_in(&db.slots[0]).unwrap());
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
            assert!(data["tokens"]["refresh_token"] != "renewed");
            data["tokens"]["refresh_token"] = "renewed".into();
            files::save(dst, &data).unwrap();
            return Err(io::Error::from_raw_os_error(32));
        }
        files::rename(src, dst)
    };
    assert!(db.switch(1).is_err());
    let current = db.storage.load(&db.codex).unwrap();
    assert!(current.auth["tokens"]["refresh_token"] == "renewed");
    assert!(!files::temporary(&db.codex.credentials()).exists());
    assert!(db.root.join("switch.json").exists());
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
    let cli = cli::Native {
        home: &fake.tmp.0,
        #[cfg(unix)]
        lock: &homes::try_account(&fake.tmp.0, "test").unwrap().unwrap(),
    };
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
        for name in ["HOME", var] {
            assert!(command
                .get_envs()
                .any(|(k, v)| k == name && v == Some(stage.dir.as_os_str())));
        }
        assert_ne!(stage.dir, db.live(p).dir);
    }
}
