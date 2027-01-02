//! `aoc machines`, `threads`, `message`, `task` and `find`: what an agent can ask the server about the
//! owner's other machines and agents. Requests are signed with this machine's key, like telemetry,
//! and need neither the daemon nor admin rights. The output is read by agents.

use std::fmt::Write as _;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use aoc_protocol::signing::{sign_telemetry, SigningKey};
use aoc_protocol::wire::{
    DiskSpace, FleetError, FleetFindRequest, FleetFindResponse, FleetFound, FleetMachine, FleetMachinesResponse,
    FleetMessageRequest, FleetMessageResponse, FleetQuery, FleetTaskRequest, FleetTaskResponse, FleetThread,
    FleetThreadsResponse, MessageStatus, Os, SessionRef,
};
use aoc_protocol::Provider;
use clap::Args;
use rusqlite::{Connection, OpenFlags};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::json;

use crate::adapters::signal::resolve_calling_session;
use crate::adapters::store::resolve_data_dir;
use crate::core::config::{effective_audience, load_config, normalize_server_url, split_server_url};
use crate::core::identity::{db_path, load_existing_signing_key};
use crate::outbox::schema::META_REGISTRATION_ID;
use crate::outbox::store::meta_get;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const POLL_EVERY: Duration = Duration::from_secs(2);
const POLL_FOR: Duration = Duration::from_secs(25);

#[derive(Debug, Args)]
pub struct MachinesArgs {
    /// Override local data directory (defaults to ~/.aoc or AOC_DATA_DIR)
    #[arg(long)]
    data_dir: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct ThreadsArgs {
    /// Include threads in other workspaces
    #[arg(long)]
    all: bool,
    /// Override local data directory (defaults to ~/.aoc or AOC_DATA_DIR)
    #[arg(long)]
    data_dir: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct MessageArgs {
    /// The thread's title or id, as shown by `aoc threads`
    thread: String,
    /// The message, or `-` to read it from standard input
    #[arg(allow_hyphen_values = true)]
    text: String,
    /// Override local data directory (defaults to ~/.aoc or AOC_DATA_DIR)
    #[arg(long)]
    data_dir: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct TaskArgs {
    /// `<project>: <task>`; leave it out to see this thread's label and the project names in use
    label: Vec<String>,
    /// Override local data directory (defaults to ~/.aoc or AOC_DATA_DIR)
    #[arg(long)]
    data_dir: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct FindArgs {
    /// Words to look for in titles, labels, prompts and messages
    #[arg(required = true)]
    words: Vec<String>,
    /// Override local data directory (defaults to ~/.aoc or AOC_DATA_DIR)
    #[arg(long)]
    data_dir: Option<PathBuf>,
}

pub fn task(args: TaskArgs) -> Result<(), String> {
    let label = parse_label(&args.label.join(" "))?;
    let session = caller().ok_or("run this from an agent's thread")?;
    let (project, task) = label.unzip();
    let labelled = project.is_some();
    let request = FleetTaskRequest { session, project, task };
    let reply: FleetTaskResponse = Server::load(args.data_dir)?.post("task", &request)?;
    print!("{}", show_task(&reply, labelled));
    Ok(())
}

/// None when there is nothing to set.
fn parse_label(label: &str) -> Result<Option<(String, String)>, String> {
    if label.trim().is_empty() {
        return Ok(None);
    }
    let parts = label.split_once(':').map(|(project, task)| (project.trim(), task.trim()));
    match parts {
        Some((project, task)) if !project.is_empty() && !task.is_empty() => Ok(Some((project.into(), task.into()))),
        _ => Err("give a project and a task: aoc task \"<project>: <task>\"".into()),
    }
}

pub fn find(args: FindArgs) -> Result<(), String> {
    let request = FleetFindRequest { session: caller(), text: args.words.join(" ") };
    let reply: FleetFindResponse = Server::load(args.data_dir)?.post("find", &request)?;
    print!("{}", show_found(&reply));
    Ok(())
}

pub fn machines(args: MachinesArgs) -> Result<(), String> {
    let query = FleetQuery { session: caller(), all: true };
    let reply: FleetMachinesResponse = Server::load(args.data_dir)?.post("machines", &query)?;
    print!("{}", show_machines(&reply.machines));
    Ok(())
}

pub fn threads(args: ThreadsArgs) -> Result<(), String> {
    let query = FleetQuery { session: caller(), all: args.all };
    let reply: FleetThreadsResponse = Server::load(args.data_dir)?.post("threads", &query)?;
    print!("{}", show_threads(&reply));
    Ok(())
}

pub fn message(args: MessageArgs) -> Result<(), String> {
    let mut text = args.text;
    if text == "-" {
        let mut raw = Vec::new();
        std::io::stdin().read_to_end(&mut raw).map_err(|e| format!("read standard input: {e}"))?;
        text = String::from_utf8_lossy(&raw).trim_start_matches('\u{feff}').to_string();
    }
    if text.trim().is_empty() {
        return Err("the message is empty".into());
    }
    let server = Server::load(args.data_dir)?;
    let request = FleetMessageRequest { from: caller(), to: args.thread, text };
    let mut reply: FleetMessageResponse = server.post("messages", &request)?;
    let until = Instant::now() + POLL_FOR;
    while reply.status == MessageStatus::Queued && Instant::now() + POLL_EVERY <= until {
        std::thread::sleep(POLL_EVERY);
        // The message is with the server already: a failed look is not a failed message.
        if let Ok(now) = server.post("messages/status", &json!({ "id": reply.id })) {
            reply = now;
        }
    }
    let to = format!("\"{}\" on {}", plain(&reply.to), plain(&reply.machine));
    match reply.status {
        MessageStatus::Delivered => println!("Delivered to {to}."),
        MessageStatus::Queued => {
            println!("Still queued for {to}. It will be delivered when that machine picks it up; don't send it again.")
        }
        MessageStatus::Failed => {
            let why = reply.error.as_deref().map(plain).unwrap_or_else(|| "no reason given".into());
            return Err(format!("not delivered to {to}: {why}"));
        }
    }
    Ok(())
}

/// The agent session that ran this command, if one did.
fn caller() -> Option<SessionRef> {
    let session = resolve_calling_session();
    let provider = match session.provider?.as_str() {
        "claude_code" => Provider::ClaudeCode,
        "codex" => Provider::Codex,
        "grok" => Provider::Grok,
        _ => return None,
    };
    Some(SessionRef { provider, id: session.session_id? })
}

/// The server this machine is registered with.
struct Server {
    http: reqwest::blocking::Client,
    origin: String,
    base_path: String,
    audience: String,
    registration_id: String,
    key: SigningKey,
}

impl Server {
    fn load(data_dir: Option<PathBuf>) -> Result<Self, String> {
        const NOT_ENROLLED: &str = "this machine isn't registered with an AOC server; see `aoc status`";
        let data_dir = resolve_data_dir(data_dir);
        let cfg = load_config(&data_dir)?;
        let url = normalize_server_url(cfg.server_url.as_deref().ok_or(NOT_ENROLLED)?)?;
        let key = load_existing_signing_key(&data_dir)?.ok_or(NOT_ENROLLED)?;
        let registration_id = registration_id(&data_dir)?.ok_or(NOT_ENROLLED)?;
        let http = reqwest::blocking::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .user_agent(format!("aoc-observer/{}", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| format!("start the HTTP client: {e}"))?;
        let (origin, base_path) = split_server_url(&url);
        Ok(Self { http, origin, base_path, audience: effective_audience(&cfg, &url), registration_id, key })
    }

    fn post<T: DeserializeOwned>(&self, route: &str, body: &impl Serialize) -> Result<T, String> {
        let body = serde_json::to_vec(body).map_err(|e| e.to_string())?;
        let path = format!("{}/api/v1/fleet/{route}", self.base_path);
        let signed = sign_telemetry(&self.key, &self.registration_id, "POST", &path, &self.audience, &body);
        let mut request = self
            .http
            .post(format!("{}{path}", self.origin))
            .header("Content-Type", "application/json");
        for (name, value) in signed.to_header_map() {
            request = request.header(name, value);
        }
        let response = request
            .body(body)
            .send()
            .map_err(|e| format!("can't reach the AOC server: {}", root_cause(&e)))?;
        let status = response.status().as_u16();
        let text = response.text().map_err(|e| format!("can't read the server's answer: {}", root_cause(&e)))?;
        if (200..300).contains(&status) {
            return serde_json::from_str(&text).map_err(|e| format!("can't read the server's answer: {e}"));
        }
        Err(refusal(status, &text))
    }
}

/// "Connection refused" rather than reqwest's "error sending request".
fn root_cause(err: &dyn std::error::Error) -> String {
    let mut cause = err;
    while let Some(next) = cause.source() {
        cause = next;
    }
    cause.to_string()
}

/// A read never waits for the daemon's writes, so this can be short.
fn registration_id(data_dir: &Path) -> Result<Option<String>, String> {
    let path = db_path(data_dir);
    if !path.exists() {
        return Ok(None);
    }
    let conn = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .map_err(|e| format!("open {}: {e}", path.display()))?;
    let _ = conn.busy_timeout(Duration::from_secs(2));
    meta_get(&conn, META_REGISTRATION_ID)
}

fn refusal(status: u16, body: &str) -> String {
    let Ok(err) = serde_json::from_str::<FleetError>(body) else {
        return match status {
            404 => "this AOC server is too old for this command; it needs an update".into(),
            _ => format!("the AOC server answered HTTP {status}"),
        };
    };
    let mut out = plain(&err.message);
    for thread in &err.matches {
        let _ = write!(out, "\n{}", thread_line(thread));
    }
    out
}

fn show_machines(machines: &[FleetMachine]) -> String {
    let mut out = String::new();
    for m in machines {
        let os = match m.os {
            Os::Macos => "macOS",
            Os::Windows => "Windows",
            Os::Linux => "Linux",
        };
        let mut parts = vec![format!("{}{}", plain(&m.name), if m.here { " (you are here)" } else { "" }), os.into()];
        if !m.online {
            parts.push("offline".into());
        }
        if let Some(cpu) = m.cpu_pct {
            parts.push(format!("CPU {cpu:.0}%"));
        }
        if let (Some(used), Some(total)) = (m.mem_used_mb, m.mem_total_mb) {
            parts.push(format!("RAM {} of {} GB used", gb(used), gb(total)));
        }
        parts.extend(m.gpu_name.as_deref().map(plain));
        parts.extend(m.disks.iter().map(disk));
        if !m.working.is_empty() {
            let titles: Vec<String> = m.working.iter().map(|t| format!("\"{}\"", plain(t))).collect();
            parts.push(format!("working: {}", titles.join(", ")));
        }
        let _ = writeln!(out, "{}", parts.join(" | "));
    }
    if out.is_empty() { "No machines.\n".into() } else { out }
}

fn disk(d: &DiskSpace) -> String {
    let name = plain(&d.name);
    match d.total_mb {
        0 => format!("{name} {} GB free", gb(d.free_mb)),
        total => format!("{name} {} of {} GB free", gb(d.free_mb), gb(total)),
    }
}

fn show_threads(reply: &FleetThreadsResponse) -> String {
    let mut out = String::new();
    if let Some(workspace) = &reply.workspace {
        let _ = writeln!(out, "Workspace: {}", plain(workspace));
    }
    for t in &reply.threads {
        let _ = writeln!(out, "{}", thread_line(t));
        if let Some(last) = &t.last_message {
            let age = t.last_message_age_s.map(|s| format!("{} ago: ", age(s))).unwrap_or_default();
            let _ = writeln!(out, "    {age}{}", plain(last));
        }
    }
    if reply.threads.is_empty() {
        let _ = writeln!(out, "No open threads.");
    }
    match reply.hidden {
        0 => {}
        1 => out.push_str("1 thread in another workspace: add --all\n"),
        n => {
            let _ = writeln!(out, "{n} threads in other workspaces: add --all");
        }
    }
    out
}

fn show_task(reply: &FleetTaskResponse, labelled: bool) -> String {
    let mut out = match &reply.label {
        Some(label) if labelled => format!("Labelled: {}\n", plain(label)),
        Some(label) => format!("This thread: {}\n", plain(label)),
        None => "This thread has no label yet: aoc task \"<project>: <task>\"\n".into(),
    };
    if !reply.projects.is_empty() {
        let place = reply.workspace.as_deref().map(|w| format!(" in {}", plain(w))).unwrap_or_default();
        let names: Vec<String> = reply.projects.iter().map(|p| plain(p)).collect();
        let _ = writeln!(out, "Other projects{place}: {}", names.join(", "));
        if reply.new_project {
            out.push_str("That project name is new. If your work belongs to one of these, run it again with that name.\n");
        }
    }
    out
}

fn show_found(reply: &FleetFindResponse) -> String {
    let mut out = String::new();
    for f in &reply.found {
        let _ = writeln!(out, "{} | {} ago", thread_line(&f.thread), age(f.last_active_s));
        if let Some(text) = &f.excerpt {
            let when = f.excerpt_age_s.map(|s| format!("{} ago: ", age(s))).unwrap_or_default();
            let _ = writeln!(out, "    {when}{}", plain(text));
        }
        if let Some(command) = resume(f) {
            let _ = writeln!(out, "    resume on {}: {command}", plain(&f.thread.machine));
        }
    }
    match (reply.found.is_empty(), reply.more) {
        (true, _) => out.push_str("No thread matches. Try fewer or other words.\n"),
        (false, 0) => {}
        (false, more) => {
            let _ = writeln!(out, "{more} more match: add a word to narrow it down");
        }
    }
    out
}

/// How to open a closed thread again.
fn resume(f: &FleetFound) -> Option<String> {
    let id = plain(&f.session.id);
    (f.thread.state == "closed").then(|| match f.session.provider {
        Provider::ClaudeCode => format!("claude --resume {id}"),
        Provider::Codex => format!("codex resume {id}"),
        Provider::Grok => format!("grok --resume {id}"),
    })
}

fn thread_line(t: &FleetThread) -> String {
    let place = match &t.branch {
        Some(branch) => format!("{} ({})", plain(&t.project), plain(branch)),
        None => plain(&t.project),
    };
    let mut line = format!("{} \"{}\"", plain(&t.id), plain(&t.title));
    if let Some(label) = &t.label {
        let _ = write!(line, " | {}", plain(label));
    }
    let _ = write!(line, " | {} | {} | {place}", plain(&t.state), plain(&t.machine));
    if t.you {
        line += " | you";
    } else if !t.reachable && t.state != "closed" {
        line += " | can't receive messages";
    }
    line
}

fn gb(mb: u64) -> u64 {
    (mb + 512) / 1024
}

fn age(seconds: u64) -> String {
    match seconds {
        0..=59 => format!("{seconds}s"),
        60..=3599 => format!("{}m", seconds / 60),
        3600..=86_399 => format!("{}h", seconds / 3600),
        _ => format!("{}d", seconds / 86_400),
    }
}

/// Text other agents wrote, on one line and without terminal control characters.
fn plain(text: &str) -> String {
    text.split(|c: char| c.is_whitespace() || c.is_control()).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thread(title: &str) -> FleetThread {
        FleetThread {
            id: "a1b2c3d4".into(),
            title: title.into(),
            machine: "desktop".into(),
            project: "app".into(),
            branch: Some("dev".into()),
            workspace: Some("example-org".into()),
            label: None,
            state: "working".into(),
            you: false,
            reachable: true,
            last_message: Some("Tests pass.\u{1b}[2J\nOpening the PR.".into()),
            last_message_age_s: Some(12 * 60 + 5),
        }
    }

    #[test]
    fn threads_read_as_short_lines() {
        let reply = FleetThreadsResponse {
            workspace: Some("example-org".into()),
            threads: vec![
                FleetThread { you: true, last_message: None, ..thread("Fix the loader") },
                FleetThread { reachable: false, branch: None, ..thread("Port the importer") },
            ],
            hidden: 6,
        };
        assert_eq!(
            show_threads(&reply),
            "Workspace: example-org\n\
             a1b2c3d4 \"Fix the loader\" | working | desktop | app (dev) | you\n\
             a1b2c3d4 \"Port the importer\" | working | desktop | app | can't receive messages\n    \
             12m ago: Tests pass. [2J Opening the PR.\n\
             6 threads in other workspaces: add --all\n"
        );
    }

    #[test]
    fn labels_are_a_project_and_a_task() {
        let label = |text| parse_label(text).map(|l| l.map(|(p, t)| format!("{p}|{t}")));
        assert_eq!(label("Loader: fix: the cache"), Ok(Some("Loader|fix: the cache".into())));
        assert_eq!(label("  "), Ok(None));
        assert!(label("Loader").is_err() && label("Loader: ").is_err());
        let reply = FleetTaskResponse {
            label: Some("Loader: fix the cache".into()),
            workspace: Some("Example".into()),
            new_project: true,
            projects: vec!["Importer".into(), "Renderer".into()],
        };
        assert_eq!(
            show_task(&reply, true),
            "Labelled: Loader: fix the cache\n\
             Other projects in Example: Importer, Renderer\n\
             That project name is new. If your work belongs to one of these, run it again with that name.\n"
        );
    }

    #[test]
    fn found_threads_say_where_and_how_to_reopen_them() {
        let found = |state: &str| FleetFound {
            thread: FleetThread { state: state.into(), label: Some("Loader: cache".into()), ..thread("Fix the loader") },
            session: SessionRef { provider: Provider::ClaudeCode, id: "s-1".into() },
            last_active_s: 3 * 86_400,
            excerpt: Some("the cache was stale".into()),
            excerpt_age_s: Some(4 * 86_400),
        };
        let mut grok = found("closed");
        grok.session.provider = Provider::Grok;
        assert_eq!(resume(&grok).as_deref(), Some("grok --resume s-1"));
        assert_eq!(
            show_found(&FleetFindResponse { found: vec![found("closed"), found("idle")], more: 2 }),
            "a1b2c3d4 \"Fix the loader\" | Loader: cache | closed | desktop | app (dev) | 3d ago\n    \
             4d ago: the cache was stale\n    \
             resume on desktop: claude --resume s-1\n\
             a1b2c3d4 \"Fix the loader\" | Loader: cache | idle | desktop | app (dev) | 3d ago\n    \
             4d ago: the cache was stale\n\
             2 more match: add a word to narrow it down\n"
        );
    }

    #[test]
    fn refusals_say_what_to_do() {
        assert!(refusal(404, "404 Not Found").contains("too old"));
        let body = serde_json::to_string(&FleetError {
            error: "AMBIGUOUS".into(),
            message: "More than one thread matches; use its id".into(),
            matches: vec![thread("Fix the loader")],
        })
        .unwrap();
        assert_eq!(
            refusal(409, &body),
            "More than one thread matches; use its id\na1b2c3d4 \"Fix the loader\" | working | desktop | app (dev)"
        );
        assert_eq!(refusal(401, r#"{"error":"EXPIRED_TS","message":"clock is off"}"#), "clock is off");
    }
}
