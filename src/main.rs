mod cli;
mod config;

use anyhow::bail;
use clap::Parser;

use cli::{CleanArgs, Cli, Command};

fn main() -> anyhow::Result<()> {
    match Cli::parse().command {
        Command::Clean(args) => clean(&args),
    }
}

fn clean(args: &CleanArgs) -> anyhow::Result<()> {
    if !args.dry_run {
        bail!("balai can't remove anything yet. Run `balai clean --dry-run` instead.");
    }
    config::load()?;
    Ok(())
}
