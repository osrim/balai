use std::ffi::OsString;

use anstyle::Style;
use clap::builder::styling::Styles;
use clap::{ColorChoice, CommandFactory, FromArgMatches, Parser, Subcommand};

use crate::style;
use crate::term::Decision;

pub const SUCCEEDED: u8 = 0;
pub const FAILED: u8 = 1;
pub const WRONG_ARGUMENTS: u8 = 2;
pub const STOPPED_BY_CTRL_C: u8 = 130;

pub fn exit_code(succeeded: bool) -> u8 {
    if succeeded { SUCCEEDED } else { FAILED }
}
const STYLES: Styles = Styles::plain()
    .header(style::HEADING)
    .usage(style::HEADING)
    .literal(style::HEADING)
    .placeholder(Style::new())
    .error(style::FAIL.bold())
    .valid(style::HEADING)
    .invalid(style::HEADING);

/// Picking up after agents since 2026.
#[derive(Debug, Parser)]
#[command(
    version,
    styles = STYLES,
    after_help = "Run balai with no command to open the menu."
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Remove merged worktrees and old files, ask about the rest.
    #[command(after_long_help = clean_explanation())]
    Clean(CleanArgs),
    /// Change balai settings.
    Settings,
    /// Print the completion script for a shell.
    Completion { shell: Shell },
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum Shell {
    Bash,
    Fish,
    Zsh,
}

/// The completion script for `shell`.
pub fn completion(shell: Shell) -> Vec<u8> {
    let shell = match shell {
        Shell::Bash => clap_complete::Shell::Bash,
        Shell::Fish => clap_complete::Shell::Fish,
        Shell::Zsh => clap_complete::Shell::Zsh,
    };
    let mut script = Vec::new();
    clap_complete::generate(shell, &mut Cli::command(), "balai", &mut script);
    script
}

fn clean_explanation() -> String {
    let heading = style::HEADING;
    format!(
        "\
balai looks for git repositories in each folder that scan_folders lists in its
config file (by default ~/.config/balai/config.toml), up to the folder's depth
(1 by default), and checks their linked worktrees. A worktree is idle when
neither its files nor its git state changed for idle_days in
[targets.worktrees] (3 by default). An idle worktree is merged when its commit
is in the default branch, or is the exact commit of a merged pull request.

balai shows the plan in a full-screen view and asks every question there
before it removes anything: once for the merged worktrees without changes or
submodules, then about each other idle worktree one by one, until you keep
the rest, then once for each other cleanup, such as Worktrunk's trash
(.git/wt/trash) older than 24 hours and leftover git fetch files (tmp_* in
.git/objects) older than 14 days. It leaves locked worktrees alone. Backspace
goes back a question, and the left and right arrows scroll the plan. Cleanup
starts after the last answer: it removes what you approved, deletes each
merged worktree's branch that points at its commit, and cleans up git's
records of deleted worktrees. q or Ctrl-C leaves the view and removes nothing,
even after an earlier yes or Delete.

--repo limits one run to the repositories you name: the folder name of a
main checkout, as the plan prints it, or a path to it. Repeat the flag to
name more than one.

--unattended runs without a terminal and asks nothing, as the automatic run
does. It removes what meets the rules and keeps every worktree that needs a
decision. It doesn't fetch unless [targets.worktrees] sets
unattended_fetch = true, so it checks merges against the default branch as
last fetched. It runs only the cleanups whose [targets.<name>] table sets
unattended = true, the default for the built-in ones except containers and
tmp. When another run is going, it says so and exits with 0.

{heading}Choices for a worktree that needs a decision:{heading:#}
  Keep it                      Leave it as it is
  Keep it and the other N      Keep it and the rest without asking
  Open the pull request        Open the pull request in your browser
  Open the branch on GitHub    Open the branch on GitHub (gh browse)
  Open in Finder               Open the folder in Finder
  Delete the worktree...       Ask again, delete only the worktree at the end
  Delete it and the other N    Ask once, delete it and the rest in its repo

{heading}Examples:{heading:#}
  balai clean --dry-run               See what would be removed
  balai clean                         Remove what's merged, ask about the rest
  balai clean --repo webapp           The same, for one repository
  balai clean --unattended --dry-run  See what the automatic run would do

{heading}Exit status:{heading:#}
  0    Done, or nothing to do
  1    A step failed, or the setup is wrong (see the error)
  2    Wrong arguments, or a --repo name that matches nothing
  130  Stopped with Ctrl-C"
    )
}

#[derive(Debug, clap::Args)]
pub struct CleanArgs {
    /// Show what would be removed, remove nothing.
    #[arg(short = 'n', long)]
    pub dry_run: bool,

    /// List every item of every target.
    #[arg(short = 'v', long)]
    pub verbose: bool,

    /// Look only at this repository, by folder name or path.
    #[arg(long = "repo", value_name = "REPO")]
    pub repos: Vec<OsString>,

    /// Run without questions, as the automatic run does.
    #[arg(long)]
    pub unattended: bool,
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
    use crate::test_support::{assert_snapshot, sgr_codes, strip};

    /// What clap prints for `args`, as (plain, styled).
    fn screen(args: &[&str]) -> (String, String) {
        let error = Cli::command().try_get_matches_from(args).unwrap_err();
        (
            error.render().to_string(),
            error.render().ansi().to_string(),
        )
    }

    fn assert_screen(name: &str, args: &[&str]) {
        let (plain, styled) = screen(args);
        assert_snapshot(name, &plain);
        assert_eq!(strip(&styled), plain);
        assert!(
            sgr_codes(&styled)
                .iter()
                .all(|code| ["1", "31", "0"].contains(code)),
            "{styled:?}"
        );
    }

    #[test]
    fn help_renders_as_screen_01() {
        assert_screen("help-01.txt", &["balai", "--help"]);
    }

    #[test]
    fn clean_help_renders_as_screen_02() {
        assert_screen("help-02-clean.txt", &["balai", "clean", "--help"]);
    }

    #[test]
    fn a_mistyped_flag_renders_as_screen_31() {
        assert_screen("error-31-usage.txt", &["balai", "clean", "--dryrun"]);
    }

    #[test]
    fn clean_help_headings_are_bold() {
        let (_, styled) = screen(&["balai", "clean", "--help"]);

        for heading in [
            "Usage:",
            "Options:",
            "Choices for a worktree that needs a decision:",
            "Examples:",
            "Exit status:",
        ] {
            assert!(
                styled.contains(&format!("\x1b[1m{heading}\x1b[0m")),
                "{heading}: {styled:?}"
            );
        }
    }

    #[test]
    fn clean_help_explains_unattended_runs_and_the_unattended_key() {
        let (plain, _) = screen(&["balai", "clean", "--help"]);
        let prose = plain.split_whitespace().collect::<Vec<_>>().join(" ");

        for text in [
            "--unattended runs without a terminal and asks nothing",
            "It doesn't fetch unless [targets.worktrees] sets unattended_fetch = true",
            "unattended = true",
            "except containers",
            "balai clean --unattended --dry-run",
        ] {
            assert!(prose.contains(text), "{text}: {plain}");
        }
    }

    #[test]
    fn unattended_is_long_only() {
        let args = clean_args(&["balai", "clean", "--unattended"]);

        assert!(args.unattended);
        let command = Cli::command();
        let clean = command.find_subcommand("clean").expect("clean");
        let unattended = clean
            .get_arguments()
            .find(|arg| arg.get_long() == Some("unattended"))
            .expect("--unattended");
        assert_eq!(unattended.get_short(), None);
    }

    #[test]
    fn short_clean_help_is_a_summary_that_points_to_the_long_form() {
        let (plain, _) = screen(&["balai", "clean", "-h"]);

        assert!(
            plain.contains("Remove merged worktrees and old files, ask about the rest"),
            "{plain}"
        );
        assert!(
            plain.contains("Print help (see more with '--help')"),
            "{plain}"
        );
        assert!(!plain.contains("Exit status:"), "{plain}");
    }

    #[test]
    fn no_help_line_passes_78_columns() {
        for args in [
            &["balai", "--help"][..],
            &["balai", "clean", "--help"],
            &["balai", "clean", "-h"],
        ] {
            let (plain, _) = screen(args);

            for line in plain.lines() {
                assert!(line.chars().count() <= 78, "{args:?}: {line}");
            }
        }
    }

    #[test]
    fn definition_is_valid() {
        Cli::command().debug_assert();
    }

    fn clean_args(args: &[&str]) -> CleanArgs {
        match Cli::try_parse_from(args).expect("parses").command {
            Some(Command::Clean(args)) => args,
            command => panic!("{command:?}"),
        }
    }

    #[test]
    fn dry_run_defaults_to_off() {
        let args = clean_args(&["balai", "clean"]);

        assert!(!args.dry_run);
    }

    #[test]
    fn dry_run_flag_sets_dry_run() {
        let args = clean_args(&["balai", "clean", "--dry-run"]);

        assert!(args.dry_run);
    }

    #[test]
    fn short_dry_run_flag_sets_dry_run() {
        let args = clean_args(&["balai", "clean", "-n"]);

        assert!(args.dry_run);
    }

    #[test]
    fn repo_is_repeatable_and_long_only() {
        let args = clean_args(&["balai", "clean", "--repo", "webapp", "--repo", "infra"]);

        assert_eq!(args.repos, ["webapp", "infra"]);
        let command = Cli::command();
        let clean = command.find_subcommand("clean").expect("clean");
        let repo = clean
            .get_arguments()
            .find(|arg| arg.get_long() == Some("repo"))
            .expect("--repo");
        assert_eq!(repo.get_short(), None);
    }
}
