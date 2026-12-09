use anstyle::Style;
use clap::builder::styling::Styles;
use clap::{ColorChoice, CommandFactory, FromArgMatches, Parser, Subcommand};

use crate::style;
use crate::term::Decision;

const STYLES: Styles = Styles::plain()
    .header(style::HEADING)
    .usage(style::HEADING)
    .literal(style::HEADING)
    .placeholder(Style::new())
    .error(style::FAIL.bold())
    .valid(style::HEADING)
    .invalid(style::HEADING);

/// Cleans up what software development leaves on your Mac.
#[derive(Debug, Parser)]
#[command(version, styles = STYLES)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Remove landed worktrees and other leftovers.
    Clean(CleanArgs),
}

#[derive(Debug, clap::Args)]
pub struct CleanArgs {
    /// Print the plan and remove nothing.
    #[arg(long)]
    pub dry_run: bool,
}

/// Parses the arguments; help takes stdout's colour decision, a usage error stderr's.
pub fn parse(stdout: Decision, stderr: Decision) -> Cli {
    let command = Cli::command();
    command
        .clone()
        .color(color(stdout))
        .try_get_matches()
        .and_then(|matches| Cli::from_arg_matches(&matches))
        .unwrap_or_else(|error| {
            let decision = if error.use_stderr() { stderr } else { stdout };
            error.with_cmd(&command.color(color(decision))).exit()
        })
}

fn color(decision: Decision) -> ColorChoice {
    if decision.colour {
        ColorChoice::Always
    } else {
        ColorChoice::Never
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn dry_run_defaults_to_off() {
        let Command::Clean(args) = Cli::parse_from(["balai", "clean"]).command;

        assert!(!args.dry_run);
    }

    #[test]
    fn dry_run_flag_sets_dry_run() {
        let Command::Clean(args) = Cli::parse_from(["balai", "clean", "--dry-run"]).command;

        assert!(args.dry_run);
    }
}
