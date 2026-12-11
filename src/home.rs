use std::env;
use std::io::{self, IsTerminal, Write};

use anstyle::Style;
use anyhow::{Context, Result};
use console::{Key, measure_text_width};

use crate::cli::CleanArgs;
use crate::cli::{STOPPED_BY_CTRL_C, SUCCEEDED};
use crate::config;
use crate::display;
use crate::keys::{ERASE_FROM_THE_TOP, Event, Keys, Size};
use crate::notice::{self, Notice, Status};
use crate::run::{self, Cleaned};
use crate::screen::Screen;
use crate::setup;
use crate::style;
use crate::term::{self, Decision};
use crate::terminal::{self, HOME};

const TAGLINE: &str = "Picking up after agents since 2026";

struct Entry {
    name: &'static str,
    description: &'static str,
    starts: Starts,
}

enum Starts {
    Clean,
    Setup,
}

const ENTRIES: [Entry; 2] = [
    Entry {
        name: "Clean",
        description: "Remove merged worktrees and leftovers",
        starts: Starts::Clean,
    },
    Entry {
        name: "Setup",
        description: "Choose where to look and when to clean",
        starts: Starts::Setup,
    },
];

/// Opens setup on a first run, stops on a config balai can't use, and otherwise opens the home
/// screen at the top of the normal screen and runs the entries chosen, coming back after each,
/// until the person quits, a run ends with Ctrl-C, or `q` leaves a finished Clean.
pub fn run(env: &term::Env, screen: &mut Screen) -> Result<u8> {
    terminal::require_terminal(
        io::stdin().is_terminal() && io::stderr().is_terminal(),
        env,
        &HOME,
    )?;
    crate::detached::end_calls_on_interrupt().context("can't watch for SIGTERM and SIGHUP")?;
    let home = env::home_dir().context("can't find your home folder")?;
    let config_path = config::path(env::var_os("XDG_CONFIG_HOME").as_deref(), &home);
    if !config_path.exists() {
        return setup::run(env, screen);
    }
    config::read(&config_path, &home)?;
    let decision = screen.decisions().1;
    loop {
        let notice = notice::read(&home);
        let status = notice::status(&home);
        let chosen = choose(screen, decision, notice.as_ref(), &status)?;
        let err = screen.err()?;
        let entry = match chosen {
            Chosen::Entry(entry) => entry,
            Chosen::Quit => {
                writeln!(err)?;
                return Ok(SUCCEEDED);
            }
            Chosen::Stopped => {
                writeln!(err)?;
                return Ok(STOPPED_BY_CTRL_C);
            }
        };
        write!(err, "{ERASE_FROM_THE_TOP}")?;
        match entry.starts {
            Starts::Clean => match run::clean(&CLEAN, env, screen)? {
                Cleaned::Quit(_) => {}
                Cleaned::Summarized { code, details } => match wait(screen, decision, details)? {
                    Key::Enter => scroll_into_scrollback(screen)?,
                    Key::CtrlC => return Ok(STOPPED_BY_CTRL_C),
                    _ => return Ok(code),
                },
                Cleaned::Ended(code) => return Ok(code),
            },
            Starts::Setup => {
                if setup::run(env, screen)? == STOPPED_BY_CTRL_C {
                    return Ok(STOPPED_BY_CTRL_C);
                }
            }
        }
    }
}

/// Scrolls every visible row into the scrollback, so drawing home from the top keeps the run's
/// output.
fn scroll_into_scrollback(screen: &mut Screen) -> Result<()> {
    let rows = usize::from(Size::read().rows);
    write!(screen.err()?, "{}", "\n".repeat(rows))?;
    Ok(())
}

const CLEAN: CleanArgs = CleanArgs {
    dry_run: false,
    verbose: false,
    repos: Vec::new(),
    unattended: false,
};
const WAIT_HINT: &str = "Enter Home  |  V Details  |  Q Quit";
/// Clears the hint's line and moves to the blank line above it.
const ERASE_HINT: &str = "\r\x1b[2K\x1b[A";

/// Shows the hint under a Clean's summary and waits for Enter, `q` or Ctrl-C; the first `v`
/// prints `details` above the hint.
fn wait(screen: &mut Screen, decision: Decision, details: String) -> Result<Key> {
    let mut keys = Keys::open()?;
    let style = decision.style(style::HINT);
    let hint = format!("\n{style}{WAIT_HINT}{style:#}");
    let mut details = Some(details);
    write!(screen.err()?, "{hint}")?;
    screen.err()?.flush()?;
    loop {
        match keys.next()? {
            Event::Key(Key::Char('v')) => {
                if let Some(details) = details.take() {
                    write!(screen.err()?, "{ERASE_HINT}")?;
                    screen.print(&details)?;
                    write!(screen.err()?, "{hint}")?;
                    screen.err()?.flush()?;
                }
            }
            Event::Key(key @ (Key::Enter | Key::Char('q') | Key::CtrlC)) => {
                writeln!(screen.err()?)?;
                return Ok(key);
            }
            _ => {}
        }
    }
}

enum Chosen {
    Entry(&'static Entry),
    Quit,
    Stopped,
}

fn choose(
    screen: &mut Screen,
    decision: Decision,
    notice: Option<&Notice>,
    status: &Status,
) -> Result<Chosen> {
    let mut keys = Keys::open()?;
    let mut selected = 0;
    loop {
        let size = Size::read();
        let lines = frame(size.layout_width(), selected, decision, notice, status);
        let too_small = size.too_small(lines.len());
        let err = screen.err()?;
        let drawn = too_small.clone().unwrap_or_else(|| lines.join("\n"));
        write!(err, "{ERASE_FROM_THE_TOP}{drawn}")?;
        err.flush()?;
        let Event::Key(key) = keys.next()? else {
            continue;
        };
        if too_small.is_some() {
            match key {
                Key::Char('q') => return Ok(Chosen::Quit),
                Key::CtrlC => return Ok(Chosen::Stopped),
                _ => continue,
            }
        }
        match key {
            Key::ArrowUp => selected = (selected + ENTRIES.len() - 1) % ENTRIES.len(),
            Key::ArrowDown => selected = (selected + 1) % ENTRIES.len(),
            Key::Enter => return Ok(Chosen::Entry(&ENTRIES[selected])),
            Key::Char('q') | Key::Escape => return Ok(Chosen::Quit),
            Key::CtrlC => return Ok(Chosen::Stopped),
            Key::Char(digit) => {
                let entry = digit
                    .to_digit(10)
                    .and_then(|number| usize::try_from(number).ok()?.checked_sub(1))
                    .and_then(|index| ENTRIES.get(index));
                if let Some(entry) = entry {
                    return Ok(Chosen::Entry(entry));
                }
            }
            _ => {}
        }
    }
}

const LAST_CLEAN: &str = "Last clean";
const AUTOMATIC: &str = "Automatic";
/// The columns before an entry's description: the mark, the number and the name.
const DESCRIPTION_COLUMN: usize = 15;

/// The home screen's rows at `width` columns, with the status line, the notice and the entry at
/// `selected` marked.
fn frame(
    width: usize,
    selected: usize,
    decision: Decision,
    notice: Option<&Notice>,
    status: &Status,
) -> Vec<String> {
    let paint = |role: Style, text: &str| {
        let style = decision.style(role);
        format!("{style}{text}{style:#}")
    };
    let name = format!(
        "{} {}",
        paint(style::OPEN.bold(), "balai"),
        paint(style::HINT, env!("CARGO_PKG_VERSION"))
    );
    let mut lines = Vec::new();
    let beside = measure_text_width(&name) + 2 + TAGLINE.len();
    if beside <= width {
        let padding = width - measure_text_width(&name) - TAGLINE.len();
        lines.push(format!(
            "{name}{:padding$}{}",
            "",
            paint(style::DONE, TAGLINE)
        ));
    } else {
        lines.push(name);
        lines.extend(
            display::wrap(TAGLINE, width)
                .iter()
                .map(|line| paint(style::DONE, line)),
        );
    }
    lines.push(paint(
        style::HINT,
        &decision.glyph(style::RULE).repeat(width),
    ));
    let last_clean = format!(
        "{}  {:<28}",
        paint(style::HINT, LAST_CLEAN),
        status.last_clean
    );
    let automatic = format!("{}  {}", paint(style::HINT, AUTOMATIC), status.automatic);
    let one_line = format!("{last_clean}  {automatic}");
    if measure_text_width(&one_line) <= width {
        lines.push(one_line);
    } else {
        let label_width = LAST_CLEAN.len();
        lines.push(format!(
            "{}  {}",
            paint(style::HINT, LAST_CLEAN),
            status.last_clean
        ));
        lines.push(format!(
            "{}  {}",
            paint(style::HINT, &format!("{AUTOMATIC:<label_width$}")),
            status.automatic
        ));
    }
    lines.push(String::new());
    if let Some(notice) = notice {
        let role = if notice.warning {
            style::WARN
        } else {
            Style::new()
        };
        lines.extend(
            display::wrap(&notice.text, width)
                .iter()
                .map(|line| paint(role, line)),
        );
        lines.push(String::new());
    }
    for (index, entry) in ENTRIES.iter().enumerate() {
        let mark = if index == selected {
            decision.glyph(style::SELECTED_MARK)
        } else {
            " "
        };
        let head = format!("{mark} {}  {:<9} ", index + 1, entry.name);
        let room = width.saturating_sub(DESCRIPTION_COLUMN);
        let rows = display::wrap(entry.description, room)
            .into_iter()
            .enumerate()
            .map(|(row, text)| {
                let lead = if row == 0 {
                    head.clone()
                } else {
                    " ".repeat(DESCRIPTION_COLUMN)
                };
                format!("{lead}{text}")
            });
        if index == selected {
            lines.extend(rows.map(|row| paint(style::SELECTED, &row)));
        } else {
            lines.extend(rows);
        }
    }
    lines.push(String::new());
    lines.push(paint(
        style::HINT,
        &format!(
            "{}  |  Enter  |  1-{}  |  Q Quit",
            decision.glyph(style::MOVE_KEYS),
            ENTRIES.len()
        ),
    ));
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status() -> Status {
        Status {
            last_clean: "today, freed 84.9 MB".to_owned(),
            automatic: "weekdays at 12:00".to_owned(),
        }
    }

    #[test]
    fn every_row_fits_the_width_from_40_to_80_columns() {
        let notice = Notice {
            text: "The last automatic clean stopped: balai couldn't read its config file, so \
                   nothing was removed. Open Setup to fix it."
                .to_owned(),
            warning: true,
        };
        let unicode = Decision {
            colour: true,
            unicode: true,
        };
        for width in 40..=80 {
            for decision in [Decision::PLAIN, unicode] {
                for notice in [None, Some(&notice)] {
                    let frame = frame(width, 0, decision, notice, &status());

                    let widest = frame.iter().map(|row| measure_text_width(row)).max();
                    assert!(widest <= Some(width), "at {width} columns: {frame:#?}");
                }
            }
        }
    }

    #[test]
    fn the_selected_entry_alone_has_the_marker() {
        let frame = frame(80, 1, Decision::PLAIN, None, &status());

        let entries: Vec<&String> = frame
            .iter()
            .filter(|row| row.contains("  Setup ") || row.contains("  Clean "))
            .collect();
        assert_eq!(
            entries,
            [
                "  1  Clean     Remove merged worktrees and leftovers",
                "> 2  Setup     Choose where to look and when to clean",
            ]
        );
    }
}
