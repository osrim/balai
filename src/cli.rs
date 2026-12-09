use clap::{Parser, Subcommand};

/// Cleans up what software development leaves on your Mac.
#[derive(Debug, Parser)]
#[command(version)]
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

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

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
