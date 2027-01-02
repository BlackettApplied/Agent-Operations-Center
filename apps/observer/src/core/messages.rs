//! Messages between agents: the owner's switch (`aoc messages`) and delivery into the inbox
//! Claude Code opens for each of its sessions on this machine.
//!
//! The server hands messages over in the heartbeat reply. They are delivered on their own thread,
//! so a session that doesn't answer can't hold up a heartbeat, and the outcome goes out with the
//! next one.

use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use aoc_protocol::wire::{MessageResult, SessionMessage};
use aoc_protocol::Provider;
use clap::{Args, Subcommand};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::adapters::hooks::{default_claude_settings_path, read_settings_json, write_settings_with_backup};
use crate::adapters::inbox_address::{self, InboxAddress};
use crate::adapters::store::resolve_data_dir;
use crate::core::identity::{db_path, ensure_data_dir};
use crate::outbox::schema::open_db;
use crate::outbox::store::{meta_delete, meta_get, meta_set};

/// Claude Code holds messages for approval in sessions that bypass permission prompts, unless the
/// user-level settings say otherwise.
const SETTING: &str = "crossSessionInbound";
const ACCEPT: &str = "accept";

#[derive(Debug, Args)]
pub struct MessagesArgs {
    #[command(subcommand)]
    action: Action,
    /// Override local data directory (defaults to ~/.aoc or AOC_DATA_DIR)
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,
    /// Override path to the Claude settings.json
    #[arg(long, global = true)]
    settings: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
enum Action {
    /// Let other agents message the Claude threads on this machine
    On,
    /// Stop taking messages and restore the Claude setting
    Off,
    /// Say whether messages are on
    Status,
}

/// `messages.json` in the data dir. Messages are on while it exists.
#[derive(Serialize, Deserialize)]
struct Switch {
    settings: PathBuf,
    /// The setting's value before AOC changed it; none if it wasn't set.
    previous: Option<Value>,
}

fn switch_path(data_dir: &Path) -> PathBuf {
    data_dir.join("messages.json")
}

pub fn enabled(data_dir: &Path) -> bool {
    switch_path(data_dir).exists()
}

fn read_switch(data_dir: &Path) -> Result<Option<Switch>, String> {
    let path = switch_path(data_dir);
    if !path.exists() {
        return Ok(None);
    }
    let raw = fs::read(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
    serde_json::from_slice(&raw).map(Some).map_err(|e| format!("parse {}: {e}", path.display()))
}

pub fn run_messages(args: MessagesArgs) -> Result<(), String> {
    let data_dir = resolve_data_dir(args.data_dir);
    match args.action {
        Action::On => {
            let settings = turn_on(&data_dir, args.settings)?;
            println!("Messages are on: other agents can message the Claude threads on this machine.");
            println!("Set \"{SETTING}\": \"{ACCEPT}\" in {}", settings.display());
        }
        Action::Off => {
            println!("{}", if turn_off(&data_dir)? { "Messages are off." } else { "Messages were already off." });
        }
        Action::Status => println!("Messages are {}.", describe(&data_dir)),
    }
    Ok(())
}

fn turn_on(data_dir: &Path, settings: Option<PathBuf>) -> Result<PathBuf, String> {
    ensure_data_dir(data_dir)?;
    let before = read_switch(data_dir)?;
    let settings = settings
        .or_else(|| before.as_ref().map(|s| s.settings.clone()))
        .unwrap_or_else(default_claude_settings_path);
    let (mut root, existed) = read_settings_json(&settings)?;
    if !before.as_ref().is_some_and(|s| s.settings == settings) {
        let switch = Switch { settings: settings.clone(), previous: root.get(SETTING).cloned() };
        let path = switch_path(data_dir);
        let bytes = serde_json::to_vec_pretty(&switch).map_err(|e| e.to_string())?;
        fs::write(&path, bytes).map_err(|e| format!("write {}: {e}", path.display()))?;
    }
    if root.get(SETTING).and_then(Value::as_str) != Some(ACCEPT) {
        root[SETTING] = json!(ACCEPT);
        if let Err(err) = write_settings_with_backup(&settings, &root, existed) {
            if before.is_none() {
                let _ = fs::remove_file(switch_path(data_dir));
            }
            return Err(err);
        }
    }
    Ok(settings)
}

/// Returns whether messages were on.
fn turn_off(data_dir: &Path) -> Result<bool, String> {
    let Some(switch) = read_switch(data_dir)? else { return Ok(false) };
    let (mut root, existed) = read_settings_json(&switch.settings)?;
    // A value the owner changed since then is theirs to keep.
    if root.get(SETTING).and_then(Value::as_str) == Some(ACCEPT) && switch.previous != Some(json!(ACCEPT)) {
        match switch.previous {
            Some(previous) => root[SETTING] = previous,
            None => {
                root.as_object_mut().and_then(|o| o.shift_remove(SETTING));
            }
        }
        write_settings_with_backup(&switch.settings, &root, existed)?;
    }
    let path = switch_path(data_dir);
    fs::remove_file(&path).map_err(|e| format!("remove {}: {e}", path.display()))?;
    Ok(true)
}

/// For `aoc messages status` and `aoc doctor`.
pub fn describe(data_dir: &Path) -> String {
    let switch = match read_switch(data_dir) {
        Ok(Some(switch)) => switch,
        Ok(None) => return "off (`aoc messages on` lets other agents message the Claude threads here)".into(),
        Err(err) => return format!("on, but {err}"),
    };
    let accepts = read_settings_json(&switch.settings)
        .is_ok_and(|(root, _)| root.get(SETTING).and_then(Value::as_str) == Some(ACCEPT));
    if accepts {
        "on".into()
    } else {
        format!(
            "on, but {} no longer has \"{SETTING}\": \"{ACCEPT}\", so some threads will hold messages for approval (run `aoc messages on` again)",
            switch.settings.display()
        )
    }
}

// ---------------------------------------------------------------------------
// Delivery
// ---------------------------------------------------------------------------

/// `meta` keys of outcomes the server has not taken yet.
const RESULT_KEY: &str = "message_result:";
/// Outcomes in one snapshot; the rest go with the next.
const RESULTS_MAX: usize = 100;
/// Ids remembered after the server took their outcome, against a copy that was still on its way.
const DONE_MAX: usize = 500;
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// A session that hasn't taken a message by now won't.
const GIVE_UP: Duration = Duration::from_secs(8);
const WRITE_TIMEOUT: Duration = Duration::from_secs(3);
/// How long the connection stays open after the message, for the session to read it.
const LINGER: Duration = Duration::from_secs(1);

const CLOSED: &str = "that thread has closed";
const NO_ADDRESS: &str =
    "that thread hasn't been active since messages were turned on, or its Claude version can't receive them";
const TOO_SLOW: &str = "that thread didn't take the message in time";

pub struct Courier {
    data_dir: PathBuf,
    queue: mpsc::Sender<Vec<SessionMessage>>,
}

impl Courier {
    pub fn start(data_dir: &Path) -> Self {
        let (queue, incoming) = mpsc::channel();
        let dir = data_dir.to_path_buf();
        if let Err(err) = std::thread::Builder::new()
            .name("messages".into())
            .spawn(move || deliver_all(&dir, incoming))
        {
            tracing::error!(%err, "failed to start the message thread; messages will not be delivered");
        }
        Self { data_dir: data_dir.to_path_buf(), queue }
    }

    /// Outcomes for the next snapshot. None while messages are off, which tells the server not to
    /// send any.
    pub fn results(&self, conn: &Connection) -> Option<Vec<MessageResult>> {
        if !enabled(&self.data_dir) {
            return None;
        }
        Some(held_results(conn).unwrap_or_else(|err| {
            tracing::warn!(%err, "failed to read message results");
            Vec::new()
        }))
    }

    /// The server answered a snapshot that carried `sent`. Without a list, even an empty one, it
    /// didn't get to the messages, so the outcomes go again with the next snapshot.
    pub fn answered(&self, conn: &Connection, sent: &[MessageResult], messages: Option<Vec<SessionMessage>>) {
        let Some(messages) = messages else { return };
        for result in sent {
            if let Err(err) = meta_delete(conn, &format!("{RESULT_KEY}{}", result.id)) {
                tracing::warn!(%err, "failed to drop a reported message result"); // sent again; harmless
            }
        }
        if !messages.is_empty() {
            let _ = self.queue.send(messages);
        }
    }
}

fn held_results(conn: &Connection) -> Result<Vec<MessageResult>, String> {
    let mut stmt = conn
        .prepare("SELECT v FROM meta WHERE substr(k, 1, ?1) = ?2 LIMIT ?3")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(rusqlite::params![RESULT_KEY.len() as i64, RESULT_KEY, RESULTS_MAX as i64], |r| {
            r.get::<_, String>(0)
        })
        .map_err(|e| e.to_string())?;
    Ok(rows.flatten().filter_map(|v| serde_json::from_str(&v).ok()).collect())
}

/// Runs until the daemon drops the courier.
fn deliver_all(data_dir: &Path, incoming: mpsc::Receiver<Vec<SessionMessage>>) {
    let mut done: VecDeque<String> = VecDeque::new();
    let mut pruned: Option<Instant> = None;
    loop {
        if pruned.is_none_or(|at| at.elapsed() >= DAY) {
            inbox_address::prune(data_dir);
            pruned = Some(Instant::now());
        }
        match incoming.recv_timeout(DAY) {
            Ok(messages) => {
                if let Err(err) = deliver_batch(data_dir, messages, &mut done) {
                    // Nothing was recorded, so the server hands them over again.
                    tracing::warn!(%err, "messages not delivered");
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn deliver_batch(data_dir: &Path, messages: Vec<SessionMessage>, done: &mut VecDeque<String>) -> Result<(), String> {
    let conn = open_db(db_path(data_dir)).map_err(|e| format!("open the database: {e}"))?;
    for message in messages {
        if !enabled(data_dir) {
            return Ok(());
        }
        let key = format!("{RESULT_KEY}{}", message.id);
        if done.contains(&message.id) || meta_get(&conn, &key)?.is_some() {
            continue;
        }
        let outcome = deliver(data_dir, &message);
        done.push_back(message.id.clone());
        if done.len() > DONE_MAX {
            done.pop_front();
        }
        tracing::info!(message = %message.id, session = %message.session.id, error = outcome.as_ref().err(), "message handled");
        let result = MessageResult { id: message.id, delivered: outcome.is_ok(), error: outcome.err() };
        let json = serde_json::to_string(&result).map_err(|e| e.to_string())?;
        // Losing this would leave the sender waiting for a message that did arrive.
        for attempt in 1.. {
            match meta_set(&conn, &key, &json) {
                Ok(()) => break,
                Err(err) if attempt >= 5 => return Err(err),
                Err(_) => std::thread::sleep(Duration::from_secs(1)),
            }
        }
    }
    Ok(())
}

/// The error is for the agent that sent the message.
fn deliver(data_dir: &Path, message: &SessionMessage) -> Result<(), String> {
    if message.session.provider == Provider::Grok {
        return Err("Grok threads cannot receive messages yet".into());
    }
    if message.session.provider != Provider::ClaudeCode {
        return Err("only Claude threads can receive messages".into());
    }
    let address = inbox_address::load(data_dir, &message.session.id).ok_or(NO_ADDRESS)?;
    let lines = inbox_lines(&address, &message.text);
    // Opening or writing a pipe can block with no way to time it out, so that happens on a thread
    // that can be left behind.
    let (done, outcome) = mpsc::channel();
    std::thread::Builder::new()
        .name("message".into())
        .spawn(move || {
            let _ = done.send(send(&address.socket, &lines));
        })
        .map_err(|_| "its machine is too busy".to_string())?;
    match outcome.recv_timeout(GIVE_UP) {
        Ok(Ok(())) => Ok(()),
        Ok(Err(err)) => Err(explain(&err)),
        Err(_) => Err(TOO_SLOW.into()),
    }
}

fn inbox_lines(address: &InboxAddress, text: &str) -> Vec<u8> {
    let mut lines = String::new();
    if let Some(token) = &address.token {
        lines += &format!("{}\n", json!({ "type": "auth", "token": token }));
    }
    lines += &format!("{}\n", json!({ "type": "user", "message": { "role": "user", "content": text } }));
    lines.into_bytes()
}

fn explain(err: &std::io::Error) -> String {
    use std::io::ErrorKind::*;
    match err.kind() {
        NotFound | ConnectionRefused | ConnectionReset | BrokenPipe => CLOSED.into(),
        WouldBlock | TimedOut => TOO_SLOW.into(),
        _ => format!("that thread's inbox didn't accept the message ({err})"),
    }
}

#[cfg(unix)]
fn send(socket: &str, lines: &[u8]) -> std::io::Result<()> {
    use std::io::{Read, Write};
    let mut stream = std::os::unix::net::UnixStream::connect(socket.trim_start_matches("uds:"))?;
    stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
    stream.write_all(lines)?;
    let until = Instant::now() + LINGER;
    let mut answer = [0u8; 256];
    while let Some(left) = until.checked_duration_since(Instant::now()).filter(|left| !left.is_zero()) {
        stream.set_read_timeout(Some(left))?;
        match stream.read(&mut answer) {
            // Claude Code keeps a connection open after taking its message, and closes one it refuses.
            Ok(0) => return Err(std::io::Error::other("the connection was refused")),
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::ConnectionReset => return Err(err),
            Err(_) => break,
        }
    }
    Ok(())
}

#[cfg(windows)]
fn send(pipe: &str, lines: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    const ERROR_PIPE_BUSY: i32 = 231;
    /// The other end may learn who is calling but not act as them.
    const SECURITY_IDENTIFICATION: u32 = 0x0001_0000;

    let mut name = pipe.trim_start_matches("uds:").replace('/', "\\");
    // Only ever a pipe on this machine, never an ordinary file or a share.
    let local = |prefix: &str| name.get(..prefix.len()).is_some_and(|p| p.eq_ignore_ascii_case(prefix));
    if !local(r"\\.\pipe\") && !local(r"\\?\pipe\") {
        name = format!(r"\\.\pipe\{}", name.trim_start_matches('\\'));
    }
    let until = Instant::now() + WRITE_TIMEOUT;
    let mut pipe = loop {
        let opened = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .security_qos_flags(SECURITY_IDENTIFICATION)
            .open(&name);
        match opened {
            Err(err) if err.raw_os_error() == Some(ERROR_PIPE_BUSY) && Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(50));
            }
            opened => break opened?,
        }
    };
    pipe.write_all(lines)?;
    std::thread::sleep(LINGER);
    // Claude Code closes a connection it won't take a message from.
    let open = unsafe {
        windows_sys::Win32::System::Pipes::PeekNamedPipe(
            pipe.as_raw_handle(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if open == 0 {
        return Err(std::io::Error::other("the connection was refused"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            // Short: a Unix socket's path has to fit in about 100 bytes.
            let id = crate::outbox::time::new_uuid_v4();
            let dir = std::env::temp_dir().join(format!("aoc-{}", &id[..8]));
            open_db(db_path(&dir)).unwrap();
            Self(dir)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_switch_restores_the_setting_it_found() {
        let dir = Dir::new();
        let settings = dir.0.join("settings.json");
        for before in [
            "{\n  \"model\": \"opus\",\n  \"hooks\": {},\n  \"theme\": \"dark\"\n}\n",
            "{\n  \"model\": \"opus\",\n  \"crossSessionInbound\": \"hold\",\n  \"theme\": \"dark\"\n}\n",
            "{\n  \"crossSessionInbound\": \"accept\"\n}\n",
        ] {
            fs::write(&settings, before).unwrap();
            assert!(!enabled(&dir.0));
            turn_on(&dir.0, Some(settings.clone())).unwrap();
            turn_on(&dir.0, None).unwrap(); // again: must not take "accept" for the old value
            assert!(enabled(&dir.0));
            assert_eq!(describe(&dir.0), "on");
            assert_eq!(read_settings_json(&settings).unwrap().0[SETTING], ACCEPT);
            assert!(turn_off(&dir.0).unwrap());
            assert_eq!(fs::read_to_string(&settings).unwrap(), before);
        }
        assert!(!turn_off(&dir.0).unwrap());
    }

    #[test]
    fn grok_cannot_receive_even_with_a_claude_inbox() {
        let message = SessionMessage {
            id: "test".into(),
            session: aoc_protocol::wire::SessionRef {
                provider: Provider::Grok,
                id: "session".into(),
            },
            text: "test".into(),
        };
        assert!(deliver(Path::new(""), &message).unwrap_err().contains("Grok"));
    }

    #[cfg(unix)]
    mod delivery {
        use super::*;
        use aoc_protocol::wire::SessionRef;
        use std::io::{BufRead, BufReader};
        use std::os::unix::net::UnixListener;

        const SESSION: &str = "11111111-2222-4333-8444-555555555555";

        fn message(id: &str, session: &str) -> SessionMessage {
            SessionMessage {
                id: id.into(),
                session: SessionRef { provider: Provider::ClaudeCode, id: session.into() },
                text: "line one\n\"line two\"".into(),
            }
        }

        /// A session's inbox: passes on every line it gets.
        fn session(dir: &Dir) -> mpsc::Receiver<Value> {
            let socket = dir.0.join("s.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            let address = InboxAddress { socket: format!("uds:{}", socket.display()), token: Some("secret".into()) };
            inbox_address::note(&dir.0, "SessionStart", SESSION, Some(address));
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    for line in BufReader::new(stream).lines().map_while(Result::ok) {
                        let _ = tx.send(serde_json::from_str(&line).unwrap());
                    }
                }
            });
            rx
        }

        fn switch_on(dir: &Dir) {
            turn_on(&dir.0, Some(dir.0.join("settings.json"))).unwrap();
        }

        fn wait_for_results(courier: &Courier, conn: &Connection, n: usize) -> Vec<MessageResult> {
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                let results = courier.results(conn).unwrap();
                if results.len() >= n {
                    return results;
                }
                assert!(Instant::now() < deadline, "no result");
                std::thread::sleep(Duration::from_millis(20));
            }
        }

        #[test]
        fn a_message_arrives_once_and_its_result_is_held_until_taken() {
            let dir = Dir::new();
            switch_on(&dir);
            let lines = session(&dir);
            let conn = open_db(db_path(&dir.0)).unwrap();
            let courier = Courier::start(&dir.0);
            assert_eq!(courier.results(&conn), Some(vec![]));

            let batch = || Some(vec![message("m1", SESSION), message("m2", "never-seen")]);
            courier.answered(&conn, &[], batch());
            courier.answered(&conn, &[], batch());
            let results = wait_for_results(&courier, &conn, 2);
            let of = |id: &str| results.iter().find(|r| r.id == id).unwrap();
            assert_eq!((of("m1").delivered, of("m1").error.as_deref()), (true, None));
            assert_eq!((of("m2").delivered, of("m2").error.as_deref()), (false, Some(NO_ADDRESS)));

            let wait = Duration::from_secs(5);
            assert_eq!(lines.recv_timeout(wait).unwrap(), json!({ "type": "auth", "token": "secret" }));
            assert_eq!(
                lines.recv_timeout(wait).unwrap(),
                json!({ "type": "user", "message": { "role": "user", "content": "line one\n\"line two\"" } })
            );

            // The server failed before it got to the results: they are kept.
            courier.answered(&conn, &results, None);
            assert_eq!(courier.results(&conn).unwrap().len(), 2);

            // A restarted daemon still knows, and so does this one once the server took the result.
            let mut fresh = VecDeque::new();
            deliver_batch(&dir.0, batch().unwrap(), &mut fresh).unwrap();
            assert!(fresh.is_empty());
            courier.answered(&conn, &results, batch());
            courier.answered(&conn, &[], Some(vec![message("m3", SESSION)]));
            assert_eq!(wait_for_results(&courier, &conn, 1)[0].id, "m3");
            let rest: Vec<_> = lines.try_iter().filter(|l| l["type"] == "user").collect();
            assert_eq!(rest.len(), 1, "only m3 should follow: {rest:?}");
        }

        #[test]
        fn a_closed_thread_is_reported_as_closed() {
            let dir = Dir::new();
            let lines = session(&dir);
            fs::remove_file(dir.0.join("s.sock")).unwrap();
            assert_eq!(deliver(&dir.0, &message("m1", SESSION)), Err(CLOSED.into()));
            // The file of a killed session's socket stays behind with nobody listening.
            drop(UnixListener::bind(dir.0.join("s.sock")).unwrap());
            assert_eq!(deliver(&dir.0, &message("m1", SESSION)), Err(CLOSED.into()));
            assert!(lines.try_recv().is_err());
        }

        #[test]
        fn nothing_is_delivered_while_off() {
            let dir = Dir::new();
            let lines = session(&dir);
            let conn = open_db(db_path(&dir.0)).unwrap();
            assert_eq!(Courier::start(&dir.0).results(&conn), None);
            let mut done = VecDeque::new();
            deliver_batch(&dir.0, vec![message("m1", SESSION)], &mut done).unwrap();
            assert!(done.is_empty() && held_results(&conn).unwrap().is_empty());
            assert!(lines.recv_timeout(Duration::from_millis(300)).is_err());
        }
    }
}
