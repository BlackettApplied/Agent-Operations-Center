use std::process::ExitCode;

use clap::{Parser, Subcommand};

use aoc_observer::{adapters, core};

#[derive(Debug, Parser)]
#[command(
    name = "aoc",
    version,
    about = "Agent Operations Center observer CLI"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the observer daemon loop
    Run(core::RunArgs),
    /// Manage local Claude Code and Codex sign-ins
    #[command(subcommand)]
    Accounts(core::accounts::Accounts),
    /// Manage the Linux account collector
    #[command(subcommand)]
    Collect(core::quota::collector::Collect),
    /// Show enrollment status, verification code, and key fingerprint
    Status(core::StatusArgs),
    /// Install the running binary to ~/.aoc/bin and add it to the user PATH
    Install(core::InstallArgs),
    /// Manage the background logon service (macOS LaunchAgent / Windows Scheduled Task)
    Service(core::ServiceArgs),
    /// Check hook installation, registration state, and outbox health
    Doctor(adapters::cli::DoctorArgs),
    /// Manage local agent lifecycle hooks
    Hooks(adapters::cli::HooksArgs),
    /// Emit a normalized hook event into the local SQLite inbox
    Emit(adapters::cli::EmitArgs),
    /// Raise or clear an explicit local attention signal
    Signal(adapters::cli::SignalArgs),
    /// Show each machine's load, free disk space and working agents
    Machines(core::fleet::MachinesArgs),
    /// Show which agents are working on what
    Threads(core::fleet::ThreadsArgs),
    /// Message another agent's thread
    Message(core::fleet::MessageArgs),
    /// Say what this thread is working on, or show the project names in use
    Task(core::fleet::TaskArgs),
    /// Find the thread, open or closed, where something was worked on
    Find(core::fleet::FindArgs),
    /// Turn messages from other agents on or off for this machine
    Messages(core::messages::MessagesArgs),
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    // Keep `aoc emit` fast and silent unless RUST_LOG is explicitly configured.
    if let Command::Run(ref args) = cli.command {
        if let Some(ref log_path) = args.log_file {
            if let Err(err) = core::init_file_logging(log_path) {
                eprintln!("aoc run warning: {err}");
            }
        } else {
            init_stderr_logging();
        }
    } else if !matches!(cli.command, Command::Emit(_)) || std::env::var_os("RUST_LOG").is_some() {
        init_stderr_logging();
    }

    // Keep account selectors and message text out of debug logs.
    if !matches!(cli.command, Command::Accounts(_) | Command::Message(_) | Command::Task(_) | Command::Find(_)) {
        let proto = aoc_protocol::CURRENT_PROTOCOL_VERSION;
        tracing::debug!(
            major = proto.major,
            minor = proto.minor,
            command = ?cli.command,
            "aoc invoked"
        );
    }

    match cli.command {
        Command::Accounts(cmd) => report("accounts", cmd.execute()),
        Command::Run(args) => report("run", core::run(args)),
        Command::Collect(cmd) => report("collect", cmd.execute()),
        Command::Status(args) => report("status", core::status(args)),
        Command::Install(args) => report("install", core::install(args)),
        Command::Service(args) => report("service", core::service(args)),
        Command::Doctor(args) => report("doctor", adapters::cli::doctor(args)),
        Command::Hooks(args) => report("hooks", adapters::cli::hooks(args)),
        // emit always exits 0 (fail-open for the agent), whatever happened.
        Command::Emit(args) => {
            let _ = adapters::cli::emit(args);
            ExitCode::SUCCESS
        }
        Command::Signal(args) => report("signal", adapters::cli::signal(args)),
        Command::Machines(args) => report("machines", core::fleet::machines(args)),
        Command::Threads(args) => report("threads", core::fleet::threads(args)),
        Command::Message(args) => report("message", core::fleet::message(args)),
        Command::Task(args) => report("task", core::fleet::task(args)),
        Command::Find(args) => report("find", core::fleet::find(args)),
        Command::Messages(args) => report("messages", core::messages::run_messages(args)),
    }
}

fn init_stderr_logging() {
    core::log::init_stderr();
}

fn report(cmd: &str, res: Result<(), String>) -> ExitCode {
    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("aoc {cmd} error: {err}");
            ExitCode::FAILURE
        }
    }
}
