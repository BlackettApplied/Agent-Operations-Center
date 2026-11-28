//! Public CLI argument structs and command entry points owned by Lane D.
//!
//! Lane C's `main.rs` embeds these `clap::Args` structs into its top-level `Command`
//! enum and dispatches directly to `adapters::cli::{emit, hooks, signal, doctor}`.

use std::path::PathBuf;

use clap::{Args, Subcommand};

use super::doctor as doctor_impl;
use super::emit as emit_impl;
use super::hooks as hooks_impl;
use super::signal as signal_impl;

/// Arguments for `aoc emit --provider claude_code|codex --event <HookEvent>`.
#[derive(Debug, Clone, Args)]
pub struct EmitArgs {
    /// Agent provider: `claude_code` (alias: `claude`) or `codex`.
    #[arg(long)]
    pub provider: String,
    /// Raw hook event name (e.g. `PreToolUse`, `PermissionRequest`, `SessionStart`, `Stop`).
    #[arg(long)]
    pub event: String,
    /// Optional override for the observer local data directory (also reads `AOC_DATA_DIR`).
    #[arg(long)]
    pub data_dir: Option<PathBuf>,
}

/// Arguments for `aoc hooks install|remove`.
#[derive(Debug, Clone, Args)]
pub struct HooksArgs {
    #[command(subcommand)]
    pub action: HooksAction,
}

#[derive(Debug, Clone, Subcommand)]
pub enum HooksAction {
    /// Append AOC hooks alongside existing user hooks without disturbing other entries.
    Install(HooksTargetArgs),
    /// Remove only AOC-owned hooks without disturbing unrelated hooks.
    Remove(HooksTargetArgs),
}

#[derive(Debug, Clone, Args)]
pub struct HooksTargetArgs {
    /// Agent provider: `claude_code` (alias: `claude`) or `codex`.
    #[arg(long, default_value = "claude_code")]
    pub provider: String,
    /// Optional override path to the provider settings file (Claude `settings.json` or Codex `hooks.json`).
    #[arg(long)]
    pub settings: Option<PathBuf>,
    /// Optional override for the `aoc` binary path written into hook commands.
    #[arg(long)]
    pub aoc_bin: Option<PathBuf>,
    /// Optional data directory bound into installed hook commands (also reads `AOC_DATA_DIR`).
    #[arg(long)]
    pub data_dir: Option<PathBuf>,
}

/// Arguments for `aoc signal --needs playtest|review|auth|input "message"` or `aoc signal --clear`.
#[derive(Debug, Clone, Args)]
pub struct SignalArgs {
    /// Attention kind requested: `playtest`, `review`, `auth`, or `input`.
    #[arg(long)]
    pub needs: Option<String>,
    /// Clear open signals for the current session (or machine if unresolved).
    #[arg(long)]
    pub clear: bool,
    /// Optional override for the observer local data directory (also reads `AOC_DATA_DIR`).
    #[arg(long)]
    pub data_dir: Option<PathBuf>,
    /// Short message describing what needs attention (<= 240 chars after redaction).
    #[arg(trailing_var_arg = true)]
    pub message: Vec<String>,
}

/// Arguments for `aoc doctor`.
#[derive(Debug, Clone, Args)]
pub struct DoctorArgs {
    /// Optional override for the observer local data directory (also reads `AOC_DATA_DIR`).
    #[arg(long)]
    pub data_dir: Option<PathBuf>,
    /// Optional override path to Claude `settings.json` for read-only inspection.
    #[arg(long)]
    pub claude_settings: Option<PathBuf>,
    /// Optional override path to Codex `hooks.json` for read-only inspection.
    #[arg(long)]
    pub codex_hooks: Option<PathBuf>,
    /// Optional server URL override for reachability and clock skew checks.
    #[arg(long)]
    pub server: Option<String>,
}

/// Fast, fail-open hook emitter. Never prints to stdout and always returns `Ok(())`.
pub fn emit(args: EmitArgs) -> Result<(), String> {
    emit_impl::run_emit(args);
    Ok(())
}

/// Install or remove agent lifecycle hooks.
pub fn hooks(args: HooksArgs) -> Result<(), String> {
    hooks_impl::run_hooks(args)
}

/// Raise or clear an explicit local attention signal.
pub fn signal(args: SignalArgs) -> Result<(), String> {
    signal_impl::run_signal(args)
}

/// Read-only diagnostic check of hooks, data dir, server reachability, clock skew,
/// registration, service state, queues, and drops.
pub fn doctor(args: DoctorArgs) -> Result<(), String> {
    doctor_impl::run_doctor(args)
}
