//! `kitchn`: run kitchn's brigade of coding agents in Rex.

mod board;
mod status;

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
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Status { json, ids } => status::run(json, &ids),
        Command::Board => board::run(),
    }
}
