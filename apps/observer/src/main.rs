use std::process::ExitCode;

use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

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

    let proto = aoc_protocol::CURRENT_PROTOCOL_VERSION;
    tracing::debug!(
        major = proto.major,
        minor = proto.minor,
        command = ?cli.command,
        "aoc invoked"
    );

    match cli.command {
        Command::Run(args) => report("run", core::run(args)),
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
    }
}

fn init_stderr_logging() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr) // never stdout: hook runners may interpret it
        .try_init();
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
