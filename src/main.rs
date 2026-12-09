mod cli;
mod config;
mod gh;
mod git;
mod landed;
mod lock;
mod plan;
mod removal;
mod safety;
mod size;
mod worktrees;

use std::env;
use std::io::{self, IsTerminal};
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, SystemTime};

use anyhow::{Context, bail};
use clap::Parser;

use cli::{CleanArgs, Cli, Command};
use config::Config;
use plan::Plan;
use removal::Confirm;

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

fn main() -> anyhow::Result<ExitCode> {
    match Cli::parse().command {
        Command::Clean(args) => clean(&args),
    }
}

fn clean(args: &CleanArgs) -> anyhow::Result<ExitCode> {
    let home = env::home_dir().context("can't find your home folder")?;
    let config = config::load(&home)?;
    if args.dry_run {
        let plan = build_plan(&config, &home);
        print!("{plan}");
        return Ok(exit_code(plan.failures.is_empty()));
    }
    if !(io::stdin().is_terminal() && io::stderr().is_terminal()) {
        bail!(
            "`balai clean` asks before it removes anything, so it needs a terminal. Run `balai clean --dry-run` to see the plan."
        );
    }
    let _lock = lock::acquire(&home)?;
    let plan = build_plan(&config, &home);
    print!("{plan}");
    let summary = removal::run(&plan, &home, &mut Terminal)?;
    print!("{summary}");
    Ok(exit_code(
        plan.failures.is_empty() && summary.failures.is_empty(),
    ))
}

fn build_plan(config: &Config, home: &Path) -> Plan {
    let idle_period = DAY * config.worktrees.idle_days;
    worktrees::plan(&config.roots, idle_period, SystemTime::now(), home)
}

fn exit_code(succeeded: bool) -> ExitCode {
    if succeeded {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

struct Terminal;

impl Confirm for Terminal {
    fn confirm(&mut self, question: &str) -> anyhow::Result<bool> {
        Ok(dialoguer::Confirm::new()
            .with_prompt(question)
            .default(false)
            .interact()?)
    }
}
