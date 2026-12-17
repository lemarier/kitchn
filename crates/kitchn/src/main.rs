//! `kitchn`: run kitchn's brigade of coding agents in Rex.

mod board;
mod ops;
mod status;
mod util;

use std::process::ExitCode;

use anyhow::Result;
use clap::{Parser, Subcommand};

/// Run kitchn's brigade of coding agents in Rex.
#[derive(Debug, Parser)]
#[command(name = "kitchn", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Open tasks and their state (the same table and JSON as `kr status`).
    Status {
        /// Print JSON: each record with its state and output path.
        #[arg(long)]
        json: bool,
        /// Only these tasks.
        ids: Vec<String>,
    },
    /// A live board of every open task, sous-chef and the disk.
    Board,
    /// Wait until the tasks stop working. Exits 10 when one is blocked, 11 when
    /// one failed, 124 when --for runs out.
    Wait {
        /// Give up after this many seconds.
        #[arg(long = "for")]
        limit: Option<u64>,
        /// Only these tasks (default: every open task).
        ids: Vec<String>,
    },
    /// Type a finished inspection into its cook's tab (the watcher does this).
    Deliver {
        /// The inspection's task id.
        id: String,
    },
    /// Free space and each open cook's build output.
    Disk {
        /// Append the line to disk.log.
        #[arg(long)]
        log: bool,
        /// Under `KR_MIN_FREE_GB` (30), notify and clean idle worktrees.
        #[arg(long)]
        guard: bool,
    },
    /// Remove target/ from worktrees whose worker is not running.
    Clean {
        /// Remove it; without this, only show what would go.
        #[arg(long)]
        confirm: bool,
    },
}

fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Command::Status { json, ids } => status::run(json, &ids),
        Command::Board => board::run(),
        Command::Wait { limit, ids } => ops::wait(limit, &ids),
        Command::Deliver { id } => ops::deliver(&id),
        Command::Disk { log, guard } => ops::disk(log, guard),
        Command::Clean { confirm } => ops::clean(confirm),
    }
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            if let Some(util::Exit(code)) = e.downcast_ref::<util::Exit>() {
                return ExitCode::from(*code);
            }
            eprintln!("kitchn: {e:#}");
            ExitCode::from(2)
        }
    }
}
