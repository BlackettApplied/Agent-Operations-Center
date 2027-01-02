#![cfg(unix)]

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};
use std::time::Duration;

use aoc_observer::{adapters::emit::now_epoch_ms, outbox::time::new_uuid_v4};

#[test]
fn session_start_takes_its_time_before_stdin_and_never_runs_grok() {
    let home = std::env::temp_dir().join(new_uuid_v4());
    fs::create_dir_all(home.join("bin")).unwrap();
    let bin = home.join("bin/grok");
    fs::write(&bin, "#!/bin/sh\ntouch probed\necho 'grok 2.0.31'\n").unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
    let mut hook = Command::new(env!("CARGO_BIN_EXE_aoc"))
        .args(["emit", "--provider", "grok", "--event", "SessionStart"])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &home)
        .env("AOC_DATA_DIR", &home)
        .env("GROK_HOME", &home)
        .env("GROK_SESSION_ID", "s")
        .env("GROK_HOOK_EVENT", "SessionStart")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    // More than a pipe buffer, so the hook has started reading before the timestamp.
    let mut stdin = hook.stdin.take().unwrap();
    stdin.write_all(&vec![b' '; 1024 * 1024]).unwrap();
    std::thread::sleep(Duration::from_millis(10));
    let sent = now_epoch_ms();
    stdin.write_all(br#"{"session_id":"s"}"#).unwrap();
    drop(stdin);
    assert!(hook.wait().unwrap().success());
    assert!(!home.join("probed").exists());
    let db = rusqlite::Connection::open(home.join("aoc.db")).unwrap();
    let received: i64 = db
        .query_row(
            "SELECT CAST(received_at AS INTEGER) FROM hook_inbox",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(received < sent, "received {received}, sent {sent}");
    drop(db);
    fs::remove_dir_all(home).unwrap();
}
