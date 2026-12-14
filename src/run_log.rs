use std::fmt;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::display;
use crate::screen::{Render, Styled};
use crate::style;
use crate::term::Decision;

/// The runs the log keeps, this one included.
const KEPT_RUNS: usize = 30;
const HEADER_MARK: &str = "=== ";

/// The log of unattended runs, `~/Library/Logs/balai/balai.log`, which takes this run's block.
/// A write that fails closes it, and the run reports the failure at the end.
pub struct RunLog {
    /// The log's path, as the run shows it.
    shown: String,
    file: Option<File>,
    failure: Option<io::Error>,
}

impl RunLog {
    /// Trims the log to the runs it keeps and starts this run's block with its header.
    pub fn start(home: &Path) -> Self {
        let path = path(home);
        let opened = open_trimmed(&path).and_then(|mut file| {
            writeln!(file, "{}", header())?;
            Ok(file)
        });
        let (file, failure) = match opened {
            Ok(file) => (Some(file), None),
            Err(error) => (None, Some(error)),
        };
        Self {
            shown: display::folder(&path, home),
            file,
            failure,
        }
    }

    /// Appends a run that did nothing as one line: its header, then `message`.
    pub fn one_line(home: &Path, message: &str) -> Result<(), Failed> {
        let path = path(home);
        open_appending(&path)
            .and_then(|mut file| writeln!(file, "{}: {message}", header()))
            .map_err(|error| Failed {
                log: display::folder(&path, home),
                error,
            })
    }

    pub fn write(&mut self, value: &(impl Render + ?Sized)) {
        let Some(file) = &mut self.file else {
            return;
        };
        if let Err(error) = write!(file, "{}", Styled::new(value, Decision::PLAIN)) {
            self.file = None;
            self.failure = Some(error);
        }
    }

    /// The failed step of a log balai couldn't write, so far.
    pub fn failed_step(&self) -> Option<String> {
        let error = self.failure.as_ref()?;
        Some(failed_step(&self.shown, error))
    }

    /// Ends the block with the exit code; the failure when a write failed.
    pub fn finish(mut self, exit_code: u8) -> Result<(), Failed> {
        self.write(&format!("exit code {exit_code}\n"));
        match self.failure {
            Some(error) => Err(Failed {
                log: self.shown,
                error,
            }),
            None => Ok(()),
        }
    }
}

pub fn path(home: &Path) -> PathBuf {
    home.join("Library/Logs/balai/balai.log")
}

fn header() -> String {
    format!(
        "{HEADER_MARK}{} unattended run, balai {}",
        utc_time(SystemTime::now()),
        env!("CARGO_PKG_VERSION")
    )
}

fn open_appending(path: &Path) -> io::Result<File> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    File::options().create(true).append(true).open(path)
}

/// Opens the log after dropping the oldest runs, so it keeps `KEPT_RUNS` with this one.
// shortcut: a line of a tool's output that starts with the header mark counts as a run.
fn open_trimmed(path: &Path) -> io::Result<File> {
    let file = open_appending(path)?;
    let log = fs::read_to_string(path)?;
    let starts: Vec<usize> = log
        .match_indices(HEADER_MARK)
        .map(|(index, _)| index)
        .filter(|&index| index == 0 || log.as_bytes()[index - 1] == b'\n')
        .collect();
    let Some(&first_kept) = starts.iter().rev().nth(KEPT_RUNS - 2) else {
        return Ok(file);
    };
    if first_kept == 0 {
        return Ok(file);
    }
    let trimmed = path.with_extension("log.tmp");
    fs::write(&trimmed, &log[first_kept..])?;
    fs::rename(&trimmed, path)?;
    open_appending(path)
}

/// `time` in UTC, as `2026-12-10T12:00:03Z`.
pub fn utc_time(time: SystemTime) -> String {
    let second_of_day = seconds_since_epoch(time) % 86_400;
    format!(
        "{}T{:02}:{:02}:{:02}Z",
        utc_date(time),
        second_of_day / 3600,
        second_of_day % 3600 / 60,
        second_of_day % 60
    )
}

/// The date of `time` in UTC, as `2026-12-10`.
pub fn utc_date(time: SystemTime) -> String {
    let (year, month, day) = civil_from_days(seconds_since_epoch(time) / 86_400);
    format!("{year:04}-{month:02}-{day:02}")
}

fn seconds_since_epoch(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// The weekday of a day since 1970-01-01, a Thursday, from 0 for Sunday.
pub fn weekday(day: u64) -> u8 {
    u8::try_from((day + 4) % 7).expect("a weekday is below 7")
}

/// The date `days` after 1970-01-01, by Howard Hinnant's `civil_from_days`.
pub fn civil_from_days(days: u64) -> (u64, u64, u64) {
    let days = days + 719_468;
    let era = days / 146_097;
    let day_of_era = days % 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + u64::from(month <= 2);
    (year, month, day)
}

/// The days from 1970-01-01 to a date, by Howard Hinnant's `days_from_civil`; `None` before 1970.
pub fn days_from_civil(year: u64, month: u64, day: u64) -> Option<u64> {
    let year = if month <= 2 {
        year.checked_sub(1)?
    } else {
        year
    };
    let era = year / 400;
    let year_of_era = year % 400;
    let shifted_month = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    (era * 146_097 + day_of_era).checked_sub(719_468)
}

fn failed_step(log: &str, error: &io::Error) -> String {
    format!("can't write the log {log}: {error}")
}

/// A log balai couldn't write, a failed step of the run.
#[derive(Debug)]
pub struct Failed {
    /// The log's path, as the run shows it.
    log: String,
    error: io::Error,
}

impl Render for Failed {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        let heading = decision.style(style::FAIL_HEADING);
        let fail = decision.style(style::FAIL);
        let mark = decision.glyph(style::FAIL_MARK);
        writeln!(f)?;
        writeln!(f, "{heading}Failed{heading:#}")?;
        writeln!(
            f,
            "  {fail}{mark}{fail:#} {}",
            failed_step(&self.log, &self.error)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn times_are_utc_dates_and_times() {
        let at = |seconds| utc_time(UNIX_EPOCH + Duration::from_secs(seconds));

        assert_eq!(at(0), "1970-01-01T00:00:00Z");
        assert_eq!(at(951_825_599), "2000-02-29T11:59:59Z");
        assert_eq!(at(1_796_941_713), "2026-12-10T22:28:33Z");
    }

    #[test]
    fn days_from_civil_reverses_civil_from_days() {
        for days in [0, 11_016, 20_797, 60_000] {
            let (year, month, day) = civil_from_days(days);
            assert_eq!(days_from_civil(year, month, day), Some(days), "{days}");
        }
        assert_eq!(days_from_civil(1969, 12, 31), None);
    }
}
