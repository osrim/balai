mod cli;
mod config;
mod detached;
mod display;
mod error;
mod fetch;
mod gh;
mod git;
mod identity;
mod landed;
mod lock;
mod plan;
mod pool;
mod progress;
mod prompt;
mod removal;
mod review;
mod safety;
mod scope;
mod screen;
mod size;
mod style;
mod term;
mod worktree_removal;
mod worktrees;

#[cfg(test)]
mod test_support;

use std::env;
use std::ffi::OsString;
use std::io::{self, IsTerminal, Write};
use std::iter;
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, SystemTime};

use anyhow::{Context, bail};
use cli::{CleanArgs, Command};
use config::Config;
use error::{Hinted, Report};
use inquire::InquireError;
use inquire::ui::{Attributes, Color, ErrorMessageRenderConfig, RenderConfig, StyleSheet, Styled};
use plan::{DryRunFooter, Listing, Plan};
use progress::{Phase, Progress};
use prompt::{Choice, Interrupted, Launch, Prompt};
use removal::Summary;
use rustix::termios::{self, QueueSelector};
use scope::NoMatch;
use screen::{Render, Screen};
use term::Decision;

const DAY: Duration = Duration::from_secs(24 * 60 * 60);
const WRONG_ARGUMENTS: u8 = 2;
const STOPPED_BY_CTRL_C: u8 = 130;

fn main() -> ExitCode {
    let env = term::Env::from_process();
    let mut screen = Screen::new(&env);
    let (stdout, stderr) = screen.decisions();
    let ran = match cli::parse(stdout, stderr).command {
        Command::Clean(args) => clean(&args, &env, &mut screen),
    };
    ran.unwrap_or_else(|error| {
        let _ = screen.show_fatal(&Report(&error));
        ExitCode::FAILURE
    })
}

fn clean(args: &CleanArgs, env: &term::Env, screen: &mut Screen) -> anyhow::Result<ExitCode> {
    detached::end_calls_on_interrupt().context("can't watch for Ctrl-C")?;
    let home = env::home_dir().context("can't find your home folder")?;
    let config_path = config::path(env::var_os("XDG_CONFIG_HOME").as_deref(), &home);
    let config = config::read(&config_path, &home)?;
    let stdout_columns = io::stdout()
        .is_terminal()
        .then(|| termios::tcgetwinsize(io::stdout()).ok())
        .flatten()
        .map(|size| size.ws_col);
    let width = env.width(stdout_columns);
    let listing = |plan| Listing {
        plan,
        home: &home,
        roots: &config.roots,
        config: &config_path,
        idle_days: config.worktrees.idle_days,
        width,
    };
    let wrong_repos = |no_match: NoMatch, screen: &mut Screen| {
        let width = env.width(stderr_columns());
        screen.show_fatal(&Report(&no_match.error(&config.roots, &home, width)))?;
        anyhow::Ok(ExitCode::from(WRONG_ARGUMENTS))
    };
    if args.dry_run {
        let plan = match build_plan(&config, &args.repos, &home, env, screen) {
            Ok(plan) => plan,
            Err(no_match) => return wrong_repos(no_match, screen),
        };
        screen.print(&listing(&plan))?;
        screen.show(&DryRunFooter {
            plan: &plan,
            repos: &args.repos,
            width,
        })?;
        return Ok(exit_code(!plan.has_failed_steps()));
    }
    require_terminal(io::stdin().is_terminal() && io::stderr().is_terminal(), env)?;
    let _lock = lock::acquire(&home)?;
    let plan = match build_plan(&config, &args.repos, &home, env, screen) {
        Ok(plan) => plan,
        Err(no_match) => return wrong_repos(no_match, screen),
    };
    screen.print(&listing(&plan))?;
    let summary = remove_then_review(
        &plan,
        &home,
        &mut Terminal { screen, env },
        &mut prompt::System,
    )?;
    screen.print(&removal::Report {
        summary: &summary,
        repositories: &plan.repositories(),
        home: &home,
        width,
    })?;
    if summary.interrupted {
        return Ok(ExitCode::from(STOPPED_BY_CTRL_C));
    }
    Ok(exit_code(
        !plan.has_failed_steps() && summary.failures.is_empty(),
    ))
}

const DRY_RUN_HINT: &str = "run balai clean --dry-run to see the plan";
const NO_TERMINAL_HINT: &str =
    "run balai clean --dry-run to see the plan; no flag removes without asking";

fn require_terminal(has_terminal: bool, env: &term::Env) -> anyhow::Result<()> {
    if !has_terminal {
        bail!(Hinted::new(
            "balai clean asks before it removes anything, so it needs a terminal",
            NO_TERMINAL_HINT,
        ));
    }
    if !env.can_move_cursor() {
        let term = if env.term_is_set() {
            "TERM=dumb"
        } else {
            "TERM is unset"
        };
        bail!(Hinted::new(
            format!("balai clean needs a terminal that can move the cursor ({term})"),
            DRY_RUN_HINT,
        ));
    }
    Ok(())
}

fn remove_then_review(
    plan: &Plan,
    home: &Path,
    prompt: &mut dyn Prompt,
    launch: &mut dyn Launch,
) -> anyhow::Result<Summary> {
    let mut summary = Summary::for_plan(plan);
    let answered = removal::run(plan, home, prompt, &mut summary)
        .and_then(|()| review::ask_each(plan, home, prompt, launch, &mut summary));
    match answered {
        Err(error) if error.is::<Interrupted>() => summary.interrupted = true,
        answered => answered?,
    }
    Ok(summary)
}

/// Plans with the live line on screen, which the first write after it clears.
fn build_plan(
    config: &Config,
    repos: &[OsString],
    home: &Path,
    env: &term::Env,
    screen: &mut Screen,
) -> Result<Plan, NoMatch> {
    let roots = config
        .roots
        .iter()
        .map(|root| display::folder(root, home))
        .collect();
    screen.start_progress(env, Phase::Discovery { roots });
    let cutoff = SystemTime::now()
        .checked_sub(DAY * config.worktrees.idle_days)
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let deadline = detached::deadline();
    worktrees::plan(
        &config.roots,
        repos,
        cutoff,
        home,
        deadline,
        &mut gh::Cli { deadline },
        screen.progress(),
    )
}

fn stderr_columns() -> Option<u16> {
    termios::tcgetwinsize(io::stderr())
        .ok()
        .map(|size| size.ws_col)
}

fn exit_code(succeeded: bool) -> ExitCode {
    if succeeded {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

const LIST_KEYS: &str = "up/down to move, enter to choose, esc to keep, ctrl-c to stop";

struct Terminal<'a> {
    screen: &'a mut Screen,
    env: &'a term::Env,
}

impl Prompt for Terminal<'_> {
    fn show(&mut self, value: &dyn Render) {
        self.screen.show(value).expect("failed printing to stderr");
    }

    fn report(&mut self, value: &dyn Render) {
        self.screen
            .record(value)
            .expect("failed printing to stdout");
    }

    fn records_to_terminal(&self) -> bool {
        self.screen.stdout_is_terminal()
    }

    fn width(&self) -> usize {
        self.env.width(stderr_columns())
    }

    fn start_progress(&mut self, phase: Phase) {
        self.screen.start_progress(self.env, phase);
    }

    fn progress(&self) -> &dyn Progress {
        self.screen.progress()
    }

    fn confirm(&mut self, question: &str) -> anyhow::Result<bool> {
        let decision = self.open_frame(&[
            format!("? {question} (y/N) "),
            format!("x {}", inquire::Confirm::DEFAULT_ERROR_MESSAGE),
        ])?;
        let answer = inquire::Confirm::new(question)
            .with_default(false)
            .with_formatter(&|yes| if yes { "yes" } else { "no" }.to_owned())
            .with_render_config(render_config(decision, "no"))
            .prompt_skippable();
        Ok(self.close_frame(question, answer)?.unwrap_or(false))
    }

    fn choose(&mut self, question: &str, choices: &[Choice]) -> anyhow::Result<Choice> {
        let lines: Vec<String> = iter::once(format!("? {question} "))
            .chain(choices.iter().map(|choice| format!("> {choice}")))
            .chain(iter::once(format!("[{LIST_KEYS}]")))
            .collect();
        let decision = self.open_frame(&lines)?;
        let keep = choices
            .iter()
            .position(|choice| *choice == Choice::Keep)
            .unwrap_or_default();
        let muted = decision.style(style::MUTED);
        let keys = format!("{muted}{LIST_KEYS}{muted:#}");
        let answer = inquire::Select::new(question, choices.to_vec())
            .without_filtering()
            .with_starting_cursor(keep)
            .with_help_message(&keys)
            .with_render_config(render_config(decision, "Keep it"))
            .prompt_skippable();
        Ok(self.close_frame(question, answer)?.unwrap_or(Choice::Keep))
    }
}

impl Terminal<'_> {
    // Reserve room below the prompt so a redraw can grow without moving the saved cursor.
    fn open_frame(&mut self, lines: &[String]) -> anyhow::Result<Decision> {
        termios::tcflush(io::stdin(), QueueSelector::IFlush)
            .context("can't discard the keys typed before the question")?;
        let columns = termios::tcgetwinsize(io::stderr()).map_or(0, |size| size.ws_col);
        let below = frame_rows(lines, columns) - 1;
        let err = self.screen.err()?;
        if below > 0 {
            write!(err, "{}\x1b[{below}A", "\n".repeat(below))?;
        }
        write!(err, "{SAVE_CURSOR}")?;
        err.flush()?;
        let decision = self.screen.decisions().1;
        console::set_colors_enabled(decision.colour);
        Ok(decision)
    }

    /// After Ctrl-C, replaces what the prompt left on screen with its question and `stopped`.
    fn close_frame<T>(
        &mut self,
        question: &str,
        answer: Result<T, InquireError>,
    ) -> anyhow::Result<T> {
        match answer {
            Err(InquireError::OperationInterrupted) => {
                let strong = self.screen.decisions().1.style(style::STRONG);
                let stopped = format!("? {question} {strong}stopped{strong:#}");
                let lines = display::wrap_hanging(&stopped, self.width(), 2);
                let err = self.screen.err()?;
                write!(err, "{RESTORE_CURSOR}{ERASE_BELOW}")?;
                for line in lines {
                    writeln!(err, "{line}")?;
                }
                Err(Interrupted.into())
            }
            answer => Ok(answer?),
        }
    }
}

const SAVE_CURSOR: &str = "\x1b7";
const RESTORE_CURSOR: &str = "\x1b8";
const ERASE_BELOW: &str = "\x1b[J";

fn frame_rows(lines: &[String], columns: u16) -> usize {
    let columns = if columns == 0 {
        80
    } else {
        usize::from(columns)
    };
    lines
        .iter()
        .map(|line| line.chars().count().div_ceil(columns).max(1))
        .sum()
}

fn render_config(decision: Decision, escaped: &'static str) -> RenderConfig<'static> {
    let fail_mark = decision.glyph(style::FAIL_MARK);
    let plain = RenderConfig::empty()
        .with_canceled_prompt_indicator(Styled::new(escaped))
        .with_error_message(ErrorMessageRenderConfig::empty().with_prefix(Styled::new(fail_mark)));
    if !decision.colour {
        return plain;
    }
    let bold = StyleSheet::new().with_attr(Attributes::BOLD);
    plain
        .with_answer(bold)
        .with_canceled_prompt_indicator(Styled::new(escaped).with_style_sheet(bold))
        .with_highlighted_option_prefix(Styled::new(">").with_style_sheet(bold))
        .with_selected_option(Some(bold))
        .with_error_message(
            ErrorMessageRenderConfig::empty()
                .with_prefix(Styled::new(fail_mark).with_fg(Color::DarkRed)),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{STYLED, assert_error_screen};

    fn lines(texts: &[&str]) -> Vec<String> {
        texts.iter().map(|&text| text.to_owned()).collect()
    }

    fn env(vars: &[(&str, &str)]) -> term::Env {
        term::Env::read(|name| {
            vars.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.into())
        })
    }

    const XTERM: (&str, &str) = ("TERM", "xterm-256color");

    #[test]
    fn a_terminal_that_can_move_the_cursor_can_run_clean() {
        assert!(require_terminal(true, &env(&[XTERM])).is_ok());
    }

    #[test]
    fn no_terminal_renders_as_screen_30() {
        let error = require_terminal(false, &env(&[XTERM])).unwrap_err();

        assert_error_screen("error-30-no-terminal.txt", &error);
    }

    #[test]
    fn a_dumb_terminal_renders_as_screen_30() {
        let error = require_terminal(true, &env(&[("TERM", "dumb")])).unwrap_err();

        assert_error_screen("error-30-term-dumb.txt", &error);
    }

    #[test]
    fn an_unset_or_empty_term_is_named_as_unset() {
        for vars in [&[][..], &[("TERM", "")]] {
            let error = require_terminal(true, &env(vars)).unwrap_err();

            assert_eq!(
                error.to_string(),
                "balai clean needs a terminal that can move the cursor (TERM is unset)"
            );
        }
    }

    #[test]
    fn a_frame_counts_one_row_per_line_that_fits() {
        assert_eq!(frame_rows(&lines(&["? Remove? (y/N) "]), 80), 1);
        assert_eq!(frame_rows(&lines(&["? Pick ", "> Keep it", ""]), 80), 3);
    }

    #[test]
    fn a_frame_counts_the_rows_of_a_wrapped_line() {
        let help = format!("[{LIST_KEYS}]");

        assert_eq!(frame_rows(&lines(&[&help]), 60), 2);
        assert_eq!(frame_rows(&lines(&[&"x".repeat(120)]), 60), 2);
        assert_eq!(frame_rows(&lines(&[&"x".repeat(121)]), 60), 3);
    }

    #[test]
    fn a_frame_assumes_80_columns_when_the_width_is_unknown() {
        assert_eq!(frame_rows(&lines(&[&"x".repeat(81)]), 0), 2);
    }

    #[test]
    fn colour_off_gives_prompts_no_style() {
        let config = render_config(Decision::PLAIN, "no");

        assert_eq!(config.answer, StyleSheet::empty());
        assert_eq!(config.canceled_prompt_indicator, Styled::new("no"));
    }

    #[test]
    fn colour_on_makes_answers_bold() {
        let bold = StyleSheet::new().with_attr(Attributes::BOLD);
        let config = render_config(STYLED, "Keep it");

        assert_eq!(config.answer, bold);
        assert_eq!(
            config.canceled_prompt_indicator,
            Styled::new("Keep it").with_style_sheet(bold)
        );
        assert_eq!(config.prompt_prefix, Styled::new("?"));
        assert_eq!(config.answered_prompt_prefix, Styled::new("?"));
    }

    #[test]
    fn the_error_mark_follows_the_glyph_decision() {
        let ascii = render_config(Decision::PLAIN, "no").error_message.prefix;
        let unicode = render_config(STYLED, "no").error_message.prefix;

        assert_eq!(ascii.content, "x");
        assert_eq!(unicode.content, "✗");
    }
}
