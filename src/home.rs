use std::env;
use std::io::{self, IsTerminal, Write};

use anstyle::Style;
use anyhow::{Context, Result};
use console::Key;

use crate::cli::CleanArgs;
use crate::config;
use crate::keys::{self, Event, Keys};
use crate::notice::{self, Notice};
use crate::screen::Screen;
use crate::setup;
use crate::style::{self, Glyph};
use crate::term::{self, Decision};
use crate::{HOME, SUCCEEDED};

const LOGO: [&str; 5] = [
    " _              _         _ ",
    "| |__    __ _  | |  __ _ (_)",
    "| '_ \\  / _` | | | / _` || |",
    "| |_) || (_| | | || (_| || |",
    "|_.__/  \\__,_| |_| \\__,_||_|",
];
const TAGLINE: &str = "Cleans up what development leaves on your Mac";
const TO_THE_TOP: &str = "\x1b[H";
const ERASE_BELOW: &str = "\x1b[J";

struct Entry {
    name: &'static str,
    description: &'static str,
    starts: Starts,
}

enum Starts {
    Clean { dry_run: bool },
    Setup,
}

const ENTRIES: [Entry; 3] = [
    Entry {
        name: "Clean",
        description: "Remove what has landed, ask about the rest",
        starts: Starts::Clean { dry_run: false },
    },
    Entry {
        name: "Dry run",
        description: "Show what Clean would remove, change nothing",
        starts: Starts::Clean { dry_run: true },
    },
    Entry {
        name: "Setup",
        description: "Choose folders, targets and the schedule",
        starts: Starts::Setup,
    },
];

/// Opens setup on a first run, stops on a config balai can't use, and otherwise opens the home
/// screen at the top of the normal screen, then runs the entry chosen, or exits with 0 when the
/// person quits.
pub fn run(env: &term::Env, screen: &mut Screen) -> Result<u8> {
    crate::require_terminal(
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
    let notice = notice::read(&home);
    let chosen = choose(screen, decision, notice.as_ref())?;
    let err = screen.err()?;
    let Some(entry) = chosen else {
        writeln!(err)?;
        return Ok(SUCCEEDED);
    };
    write!(err, "{TO_THE_TOP}{ERASE_BELOW}")?;
    match entry.starts {
        Starts::Clean { dry_run } => {
            let args = CleanArgs {
                dry_run,
                verbose: false,
                repos: Vec::new(),
                unattended: false,
            };
            crate::clean(&args, env, screen)
        }
        Starts::Setup => crate::setup::run(env, screen),
    }
}

fn choose(
    screen: &mut Screen,
    decision: Decision,
    notice: Option<&Notice>,
) -> Result<Option<&'static Entry>> {
    let mut keys = Keys::open()?;
    let mut selected = 0;
    loop {
        let too_small = keys::too_small();
        let err = screen.err()?;
        let drawn = too_small
            .clone()
            .unwrap_or_else(|| frame(selected, decision, notice));
        write!(err, "{TO_THE_TOP}{ERASE_BELOW}{drawn}")?;
        err.flush()?;
        let Event::Key(key) = keys.next()? else {
            continue;
        };
        if too_small.is_some() {
            if matches!(key, Key::Char('q') | Key::CtrlC) {
                return Ok(None);
            }
            continue;
        }
        match key {
            Key::ArrowUp => selected = selected.saturating_sub(1),
            Key::ArrowDown => selected = (selected + 1).min(ENTRIES.len() - 1),
            Key::Enter => return Ok(Some(&ENTRIES[selected])),
            Key::Char('q') | Key::Escape | Key::CtrlC => return Ok(None),
            Key::Char(digit) => {
                let entry = digit
                    .to_digit(10)
                    .and_then(|number| usize::try_from(number).ok()?.checked_sub(1))
                    .and_then(|index| ENTRIES.get(index));
                if entry.is_some() {
                    return Ok(entry);
                }
            }
            _ => {}
        }
    }
}

const SELECTED_MARK: Glyph = Glyph {
    unicode: "➤",
    ascii: ">",
};
const MOVE_KEYS: Glyph = Glyph {
    unicode: "↑↓",
    ascii: "up/down",
};

/// The home screen with the notice and the entry at `selected` marked, without a trailing newline.
fn frame(selected: usize, decision: Decision, notice: Option<&Notice>) -> String {
    let paint = |role: Style, text: &str| {
        let style = decision.style(role);
        format!("{style}{text}{style:#}")
    };
    let version = paint(style::OPEN, &format!("balai {}", env!("CARGO_PKG_VERSION")));
    let beside = [
        None,
        None,
        None,
        Some(version),
        Some(paint(style::DONE, TAGLINE)),
    ];
    let mut lines: Vec<String> = LOGO
        .iter()
        .zip(beside)
        .map(|(logo, beside)| match beside {
            Some(beside) => format!("{}  {beside}", paint(style::DONE, logo)),
            None => paint(style::DONE, logo.trim_end()),
        })
        .collect();
    lines.push(String::new());
    if let Some(notice) = notice {
        let role = if notice.warning {
            style::WARN
        } else {
            Style::new()
        };
        lines.push(paint(role, &notice.text));
        lines.push(String::new());
    }
    for (index, entry) in ENTRIES.iter().enumerate() {
        let label = format!("{}  {:<9} {}", index + 1, entry.name, entry.description);
        lines.push(if index == selected {
            paint(
                style::SELECTED,
                &format!("{} {label}", decision.glyph(SELECTED_MARK)),
            )
        } else {
            format!("  {label}")
        });
    }
    lines.push(String::new());
    lines.push(paint(
        style::HINT,
        &format!(
            "{}  |  Enter  |  1-{}  |  Q Quit",
            decision.glyph(MOVE_KEYS),
            ENTRIES.len()
        ),
    ));
    lines.join("\n")
}
