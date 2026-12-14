use std::collections::VecDeque;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};
use console::measure_text_width;
use serde::Deserialize;
use toml_edit::{Array, DocumentMut, Item, Value, value};

use crate::config::{self, Config, ScanFolder};
use crate::discovery::{self, Change, FailedRead, Sources, Suggested};
use crate::progress::Phase;
use crate::question::{Lettered, List};
use crate::term::Decision;
use crate::terminal::Terminal;
use crate::{display, run_log, settings, style};

const DATE_FILE: &str = "Library/Application Support/balai/weekly-check.toml";
const EVERY: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const KEYS: &str = "up/down or a letter to move, enter to choose, esc for no, ctrl-c to stop";

#[derive(Deserialize)]
struct DateFile {
    last_check: toml::value::Datetime,
}

/// Whether the last check's date is 7 or more days before `now`, or unknown.
pub fn is_due(home: &Path, now: SystemTime) -> bool {
    let last_check = fs::read_to_string(home.join(DATE_FILE))
        .ok()
        .and_then(|text| toml::from_str::<DateFile>(&text).ok())
        .and_then(|file| file.last_check.date);
    last_check.is_none_or(|date| date.to_string() <= run_log::utc_date(now - EVERY))
}

/// Writes today's date as the last check's.
// shortcut: the date is UTC, so near midnight it can be a day off the local date.
pub fn write_date(home: &Path) -> Result<()> {
    let path = home.join(DATE_FILE);
    let shown = display::folder(&path, home);
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder).with_context(|| format!("can't create {}", folder.display()))?;
    }
    let date = run_log::utc_date(SystemTime::now());
    fs::write(&path, format!("last_check = {date}\n"))
        .with_context(|| format!("can't write {shown}"))
}

#[derive(Clone, Copy)]
enum Answer {
    Yes,
    No,
    NeverAskAgain,
}

const ANSWERS: [Answer; 3] = [Answer::Yes, Answer::No, Answer::NeverAskAgain];

impl Lettered for Answer {
    fn letter(&self) -> char {
        match self {
            Self::Yes => 'y',
            Self::No => 'n',
            Self::NeverAskAgain => 'x',
        }
    }
}

impl fmt::Display for Answer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Yes => "Yes",
            Self::No => "No",
            Self::NeverAskAgain => "Never ask again",
        })
    }
}

/// Lists the suggested scan folders and asks about each, adding each Yes to the config and to
/// `config`'s scan folders. Writes the date once every question is answered, and returns the
/// tool configs it couldn't read.
pub fn run(
    terminal: &mut Terminal,
    config: &mut Config,
    config_path: &Path,
    home: &Path,
) -> Result<Vec<FailedRead>> {
    let first_phase = if config.discovery.tools {
        discovery::reading_tools()
    } else {
        Phase::HomeScan {
            folder: display::folder(home, home),
        }
    };
    terminal.screen.start_progress(terminal.env, first_phase);
    let sources = discovery::read(
        home,
        &discovery::Environment::from_process(),
        config.discovery,
        terminal.screen.progress(),
    );
    let suggested = sources.suggested(&config.scan_folders, &config.never_suggest);
    terminal.screen.err()?;
    if !suggested.is_empty() {
        let decision = terminal.screen.decisions().1;
        let width = terminal.width();
        let table = table(&suggested, sources.home_scan_stopped_early, decision, width);
        terminal.screen.show(&table)?;
        let mut saved = 0;
        let asked = ask_each(
            terminal,
            &sources,
            suggested,
            &mut saved,
            config,
            config_path,
            home,
        );
        if saved > 0 {
            let shown = display::folder(config_path, home);
            let answers = display::count(saved, "answer");
            terminal
                .screen
                .show(&format!("\nSaved {answers} to {shown}\n"))?;
        }
        asked?;
    }
    write_date(home)?;
    Ok(sources.failed_reads)
}

/// Asks about each of `suggested` that `sources` still suggests after each saved answer,
/// counting the answers saved.
fn ask_each(
    terminal: &mut Terminal,
    sources: &Sources,
    suggested: Vec<Suggested>,
    saved: &mut usize,
    config: &mut Config,
    config_path: &Path,
    home: &Path,
) -> Result<()> {
    let mut pending = VecDeque::from(suggested);
    while let Some(next) = pending.pop_front() {
        let written = display::escaped(&next.written);
        let question = match next.change {
            Change::Add(_) => format!("Add {written}?"),
            Change::Raise { to, .. } => format!("Set depth {to} for {written}?"),
        };
        let context = format!("{} · misses {}", next.sources(), next.missed_names());
        let list = List::starting_on(&ANSWERS, 1, KEYS)
            .with_letters_moving()
            .with_context(context);
        match terminal.ask(&question, list)? {
            Answer::No => continue,
            Answer::NeverAskAgain => {
                save(config_path, |document| {
                    never_suggest(document, &next.written)
                })?;
                config.never_suggest.push(expanded(&next, home));
            }
            Answer::Yes => {
                save(config_path, |document| {
                    settings::accept(document, &config.scan_folders, &next);
                })?;
                add(config, &next, home);
            }
        }
        *saved += 1;
        let still = sources.suggested(&config.scan_folders, &config.never_suggest);
        pending = still
            .into_iter()
            .filter(|suggested| pending.iter().any(|left| left.path == suggested.path))
            .collect();
    }
    Ok(())
}

/// Applies `edit` to the config file, keeping its comments and order.
// shortcut: an edit to the file between the run's read and this write that adds or removes a
// scan folder can put a Yes's new depth on the wrong entry.
fn save(config_path: &Path, edit: impl FnOnce(&mut DocumentMut)) -> Result<()> {
    let shown = config_path.display();
    let text = match fs::read_to_string(config_path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        text => text.with_context(|| format!("can't read {shown}"))?,
    };
    let mut document: DocumentMut = text.parse().context("can't edit the config")?;
    edit(&mut document);
    fs::write(config_path, document.to_string()).with_context(|| format!("can't write {shown}"))
}

/// Appends `written` to `never_suggest`.
// shortcut: a folder whose name holds `*`, `?` or `[` becomes a pattern that can match others.
fn never_suggest(document: &mut DocumentMut, written: &str) {
    match document.get_mut("never_suggest") {
        Some(Item::Value(Value::Array(entries))) => settings::append(entries, written.into()),
        _ => {
            document.insert("never_suggest", value(Array::from_iter([written])));
        }
    }
}

/// Adds the Yes to `suggested` to this run's scan folders.
fn add(config: &mut Config, suggested: &Suggested, home: &Path) {
    match suggested.change {
        Change::Add(depth) => {
            let path = expanded(suggested, home);
            config.scan_folders.push(ScanFolder { path, depth });
        }
        Change::Raise { to, .. } => {
            for scan_folder in &mut config.scan_folders {
                if fs::canonicalize(&scan_folder.path).is_ok_and(|path| path == suggested.path) {
                    scan_folder.depth = to;
                }
            }
        }
    }
}

/// The suggested folder as the config reads it back.
fn expanded(suggested: &Suggested, home: &Path) -> PathBuf {
    config::scan_folder(Path::new(&suggested.written), home)
        .unwrap_or_else(|| suggested.path.clone())
}

/// The heading and one row per suggested scan folder, then an empty line.
fn table(
    suggested: &[Suggested],
    home_scan_stopped_early: bool,
    decision: Decision,
    width: usize,
) -> String {
    let heading = style::HEADING;
    let folders = display::count(suggested.len(), "new folder");
    let stopped = if home_scan_stopped_early {
        format!(
            " · home scan stopped at {} s",
            discovery::HOME_SCAN_TIME.as_secs()
        )
    } else {
        String::new()
    };
    let cells: Vec<[String; 4]> = suggested
        .iter()
        .map(|suggested| {
            [
                display::escaped(&suggested.written),
                suggested.change.label(decision),
                suggested.sources(),
                display::count(suggested.missed.len(), "repo"),
            ]
        })
        .collect();
    let rows = rows(&cells, width);
    let heading = decision.style(heading);
    format!("{heading}Weekly check  {folders}{heading:#}{stopped}\n{rows}\n")
}

/// The rows indented by 2 in aligned columns or, when one is wider than `width`, each row's cells
/// two spaces apart and wrapped with a hanging indent.
fn rows(cells: &[[String; 4]], width: usize) -> String {
    let inner = width.saturating_sub(2);
    let aligned = display::columns(cells);
    let lines: Vec<String> = if aligned.iter().all(|row| measure_text_width(row) <= inner) {
        aligned
    } else {
        cells
            .iter()
            .flat_map(|row| {
                let units: Vec<String> = row
                    .iter()
                    .filter(|cell| !cell.is_empty())
                    .flat_map(|cell| display::split_to_width(cell, inner.saturating_sub(2)))
                    .map(|piece| format!("{piece} "))
                    .collect();
                display::wrap_units(units.iter().map(String::as_str), inner, 2)
            })
            .collect()
    };
    lines
        .iter()
        .map(|line| format!("  {}\n", line.trim_end()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_suggest_appends_on_its_own_line_after_the_last_entrys_comment() {
        let mut document: DocumentMut =
            "never_suggest = [\n  \"~/Desktop\",\n  \"~/scratch\", # throwaway clones\n]\n"
                .parse()
                .expect("a config");

        never_suggest(&mut document, "~/worktrees");

        assert_eq!(
            document.to_string(),
            "never_suggest = [\n  \"~/Desktop\",\n  \"~/scratch\", # throwaway clones\n  \"~/worktrees\",\n]\n"
        );
    }

    #[test]
    fn never_suggest_appends_on_a_new_line_after_a_comment_on_the_opening_brackets_line() {
        let mut document: DocumentMut = "never_suggest = [\"~/scratch\", # throwaway clones\n]\n"
            .parse()
            .expect("a config");

        never_suggest(&mut document, "~/worktrees");

        let entries: Vec<_> = document["never_suggest"]
            .as_array()
            .expect("an array")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(entries, ["~/scratch", "~/worktrees"]);
        let reread: DocumentMut = document.to_string().parse().expect("a config");
        assert_eq!(reread["never_suggest"].as_array().map(Array::len), Some(2));
    }

    #[test]
    fn a_cell_wider_than_the_terminal_splits_across_lines_with_a_hanging_indent() {
        let cells =
            [["~/a/very/long/folder/path", "new", "", "1 repo"]].map(|row| row.map(str::to_owned));

        assert_eq!(
            rows(&cells, 20),
            "  ~/a/very/long/fo\n\
             \x20   lder/path  new\n\
             \x20   1 repo\n"
        );
    }

    #[test]
    fn rows_wider_than_the_terminal_wrap_with_a_hanging_indent() {
        let cells = [
            [
                "~/work/developer-tools/conductor/workspaces",
                "1 -> 2 levels deep",
                "Conductor",
                "3 repos",
            ],
            ["~/code", "new", "found in home folder", "2 repos"],
        ]
        .map(|row| row.map(str::to_owned));

        assert_eq!(
            rows(&cells, 80),
            "  ~/work/developer-tools/conductor/workspaces  1 -> 2 levels deep  Conductor\n\
             \x20   3 repos\n\
             \x20 ~/code  new  found in home folder  2 repos\n"
        );
        assert_eq!(
            rows(&cells, 100),
            "  ~/work/developer-tools/conductor/workspaces  1 -> 2 levels deep  Conductor             3 repos\n\
             \x20 ~/code                                       new                 found in home folder  2 repos\n"
        );
    }
}
