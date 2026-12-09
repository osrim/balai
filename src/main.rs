mod cli;
mod config;
mod detached;
mod fetch;
mod gh;
mod git;
mod identity;
mod landed;
mod lock;
mod plan;
mod prompt;
mod removal;
mod review;
mod safety;
mod size;
mod worktrees;

#[cfg(test)]
mod test_support;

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
use prompt::{Choice, Interrupted, Launch, Prompt};
use removal::Summary;

const DAY: Duration = Duration::from_secs(24 * 60 * 60);
const STOPPED_BY_CTRL_C: u8 = 130;

fn main() -> anyhow::Result<ExitCode> {
    match Cli::parse().command {
        Command::Clean(args) => clean(&args),
    }
}

fn clean(args: &CleanArgs) -> anyhow::Result<ExitCode> {
    detached::end_calls_on_interrupt().context("can't watch for Ctrl-C")?;
    let home = env::home_dir().context("can't find your home folder")?;
    let config = config::load(&home)?;
    if args.dry_run {
        let plan = build_plan(&config, &home);
        print!("{plan}");
        return Ok(exit_code(!plan.has_failed_steps()));
    }
    if !(io::stdin().is_terminal() && io::stderr().is_terminal()) {
        bail!(
            "`balai clean` asks before it removes anything, so it needs a terminal. Run `balai clean --dry-run` to see the plan."
        );
    }
    let _lock = lock::acquire(&home)?;
    let plan = build_plan(&config, &home);
    print!("{plan}");
    let summary = remove_then_review(&plan, &home, &mut Terminal, &mut prompt::System)?;
    print!("{summary}");
    if summary.interrupted {
        return Ok(ExitCode::from(STOPPED_BY_CTRL_C));
    }
    Ok(exit_code(
        !plan.has_failed_steps() && summary.failures.is_empty(),
    ))
}

fn remove_then_review(
    plan: &Plan,
    home: &Path,
    prompt: &mut dyn Prompt,
    launch: &mut dyn Launch,
) -> anyhow::Result<Summary> {
    let mut summary = Summary::default();
    let answered = removal::run(plan, home, prompt, &mut summary)
        .and_then(|()| review::ask_each(plan, home, prompt, launch, &mut summary));
    match answered {
        Err(error) if error.is::<Interrupted>() => summary.interrupted = true,
        answered => answered?,
    }
    Ok(summary)
}

fn build_plan(config: &Config, home: &Path) -> Plan {
    let idle_period = DAY * config.worktrees.idle_days;
    let deadline = detached::deadline();
    worktrees::plan(
        &config.roots,
        idle_period,
        SystemTime::now(),
        home,
        deadline,
        &mut gh::Cli { deadline },
    )
}

fn exit_code(succeeded: bool) -> ExitCode {
    if succeeded {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

struct Terminal;

impl Prompt for Terminal {
    fn show(&mut self, text: &str) {
        eprint!("{text}");
    }

    fn confirm(&mut self, question: &str) -> anyhow::Result<bool> {
        let answer = dialoguer::Confirm::new()
            .with_prompt(question)
            .default(false)
            .interact_opt();
        Ok(stopped_on_ctrl_c(answer)?.unwrap_or(false))
    }

    fn choose(&mut self, question: &str, choices: &[Choice]) -> anyhow::Result<Choice> {
        let keep = choices
            .iter()
            .position(|choice| *choice == Choice::Keep)
            .unwrap_or_default();
        let answer = dialoguer::Select::new()
            .with_prompt(question)
            .items(choices)
            .default(keep)
            .interact_opt();
        Ok(stopped_on_ctrl_c(answer)?.map_or(Choice::Keep, |index| choices[index]))
    }
}

fn stopped_on_ctrl_c<T>(answer: dialoguer::Result<T>) -> anyhow::Result<T> {
    answer.map_err(|error| match error {
        dialoguer::Error::IO(io) if io.kind() == io::ErrorKind::Interrupted => Interrupted.into(),
        error => error.into(),
    })
}
