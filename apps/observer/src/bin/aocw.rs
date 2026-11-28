//! Windowless Windows service launcher binary (`aocw.exe`).
//!
//! Built with `windows_subsystem = "windows"` so Windows Task Scheduler can run `aoc`
//! in the background at logon with zero console window. Logs go to `<data_dir>/logs/observer.log`.

#![cfg_attr(windows, windows_subsystem = "windows")]

use std::process::ExitCode;

use clap::{Parser, Subcommand};

use aoc_observer::core;
use aoc_observer::core::service::log_file_path;
use aoc_observer::outbox::api::default_data_dir;

#[derive(Debug, Parser)]
#[command(
    name = "aocw",
    version,
    about = "Windowless background runner for Agent Operations Center observer"
)]
struct WindowlessCli {
    #[command(subcommand)]
    command: Option<WindowlessCommand>,
}

#[derive(Debug, Subcommand)]
enum WindowlessCommand {
    /// Run the observer daemon loop in the background
    Run(core::RunArgs),
}

fn main() -> ExitCode {
    let cli = WindowlessCli::parse();
    let mut args = match cli.command {
        Some(WindowlessCommand::Run(a)) => a,
        None => core::RunArgs {
            server: None,
            data_dir: None,
            re_enroll: false,
            log_file: None,
        },
    };

    // Always route logs to `<data_dir>/logs/observer.log` when running windowless.
    let data_dir = args.data_dir.clone().unwrap_or_else(default_data_dir);
    let log_path = args
        .log_file
        .clone()
        .unwrap_or_else(|| log_file_path(&data_dir));
    args.log_file = Some(log_path.clone());

    if let Err(err) = core::init_file_logging(&log_path) {
        let _ = err;
    }

    match core::run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            tracing::error!(error = %err, "aocw run exited with error");
            ExitCode::FAILURE
        }
    }
}
