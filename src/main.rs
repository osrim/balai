mod cli;
mod config;
mod detached;
mod discovery;
mod display;
mod error;
mod fetch;
mod gh;
mod git;
mod glob;
mod home;
mod home_scan;
mod identity;
mod keys;
mod lock;
mod merged;
mod notice;
mod plan;
mod plan_view;
mod pool;
mod progress;
mod prompt;
mod question;
mod removal;
mod review;
mod run;
mod run_log;
mod run_record;
mod safety;
mod schedule;
mod scope;
mod screen;
mod settings;
mod settings_view;
mod size;
mod style;
mod target;
mod term;
mod terminal;
mod weekly_check;
mod worktree_removal;
mod worktrees;

#[cfg(test)]
mod test_support;

use std::io::{self, Write};
use std::process::ExitCode;

use cli::{Command, FAILED, SUCCEEDED};
use error::Report;
use run::Cleaned;
use screen::Screen;

fn main() -> ExitCode {
    let env = term::Env::from_process();
    let mut screen = Screen::new(&env);
    let (stdout, stderr) = screen.decisions();
    let ran = match cli::parse(stdout, stderr).command {
        None => home::run(&env, &mut screen),
        Some(Command::Clean(args)) => run::clean(&args, &env, &mut screen).map(Cleaned::code),
        Some(Command::Settings) => settings::run(&env, &mut screen),
        Some(Command::Completion { shell }) => print_completion(shell),
    };
    let exit_code = ran.unwrap_or_else(|error| {
        let _ = screen.show_fatal(&Report(&error));
        FAILED
    });
    ExitCode::from(screen.finish_log(exit_code))
}

fn print_completion(shell: cli::Shell) -> anyhow::Result<u8> {
    io::stdout().write_all(&cli::completion(shell))?;
    Ok(SUCCEEDED)
}
