mod cli;
mod config;
mod gh;
mod git;
mod landed;
mod plan;
mod size;
mod worktrees;

use std::process::ExitCode;
use std::time::{Duration, SystemTime};

use anyhow::bail;
use clap::Parser;

use cli::{CleanArgs, Cli, Command};

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

fn main() -> anyhow::Result<ExitCode> {
    match Cli::parse().command {
        Command::Clean(args) => clean(&args),
    }
}

fn clean(args: &CleanArgs) -> anyhow::Result<ExitCode> {
    let config = config::load()?;
    if !args.dry_run {
        bail!("balai can't remove anything yet. Run `balai clean --dry-run` instead.");
    }
    let idle_period = DAY * config.worktrees.idle_days;
    let plan = worktrees::plan(&config.roots, idle_period, SystemTime::now());
    print!("{plan}");
    Ok(if plan.failures.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}
