mod adapters;
mod core;
mod outbox;

use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "aoc",
    version,
    about = "Agent Operations Center observer CLI (M0 scaffold)"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the observer daemon loop
    Run,
    /// Show enrollment status, verification code, and key fingerprint
    Status,
    /// Check hook installation, registration state, and outbox health
    Doctor,
    /// Manage local agent lifecycle hooks
    Hooks {
        #[command(subcommand)]
        action: HooksAction,
    },
    /// Emit a normalized hook event into the local SQLite outbox
    Emit,
    /// Raise or clear an explicit local attention signal
    Signal {
        /// Attention kind requested (e.g. playtest, review, auth, input)
        #[arg(long)]
        needs: Option<String>,
        /// Clear open signals for the current session
        #[arg(long)]
        clear: bool,
        /// Optional message describing what needs attention
        message: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum HooksAction {
    /// Install AOC hooks alongside existing user hooks
    Install,
    /// Remove AOC hooks without disturbing unrelated hooks
    Remove,
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env())
        .init();

    let cli = Cli::parse();
    let proto = aoc_protocol::CURRENT_PROTOCOL_VERSION;
    tracing::debug!(
        major = proto.major,
        minor = proto.minor,
        command = ?cli.command,
        "aoc invoked"
    );

    match cli.command {
        Command::Run => core::run_stub(),
        Command::Status => core::status_stub(),
        Command::Doctor => adapters::doctor_stub(),
        Command::Hooks { action } => match action {
            HooksAction::Install => adapters::hooks_install_stub(),
            HooksAction::Remove => adapters::hooks_remove_stub(),
        },
        Command::Emit => outbox::emit_stub(),
        Command::Signal {
            needs,
            clear,
            message,
        } => adapters::signal_stub(needs.as_deref(), clear, message.as_deref()),
    }
}
