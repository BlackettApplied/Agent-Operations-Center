//! CLI entry points for Lane D adapter subcommands (`emit`, `hooks`, `signal`, `doctor`).
//!
//! Trivial stubs owned by Lane D — replace freely during Lane D integration.

use clap::{Args, Subcommand};

#[derive(Debug, Args)]
pub struct EmitArgs {
    /// Agent provider (e.g. claude, codex)
    #[arg(long)]
    pub provider: String,
    /// Raw hook event name (e.g. PreToolUse, Stop)
    #[arg(long)]
    pub event: String,
}

#[derive(Debug, Args)]
pub struct HooksArgs {
    #[command(subcommand)]
    pub action: HooksAction,
}

#[derive(Debug, Subcommand)]
pub enum HooksAction {
    /// Install AOC hooks alongside existing user hooks
    Install {
        #[arg(long, default_value = "claude")]
        provider: String,
    },
    /// Remove AOC hooks without disturbing unrelated hooks
    Remove {
        #[arg(long, default_value = "claude")]
        provider: String,
    },
}

#[derive(Debug, Args)]
pub struct SignalArgs {
    /// Attention kind requested (e.g. playtest, review, auth, input)
    #[arg(long)]
    pub needs: Option<String>,
    /// Clear open signals for the current session
    #[arg(long)]
    pub clear: bool,
    /// Optional message describing what needs attention
    pub message: Option<String>,
}

#[derive(Debug, Args)]
pub struct DoctorArgs {}

pub fn emit(args: EmitArgs) {
    println!(
        "aoc emit: stub (Lane D) [provider={}, event={}]",
        args.provider, args.event
    );
}

pub fn hooks(args: HooksArgs) {
    println!("aoc hooks: stub (Lane D) [{:?}]", args.action);
}

pub fn signal(args: SignalArgs) {
    println!(
        "aoc signal: stub (Lane D) [needs={:?}, clear={}, message={:?}]",
        args.needs, args.clear, args.message
    );
}

pub fn doctor(_args: DoctorArgs) {
    println!("aoc doctor: stub (Lane D)");
}
