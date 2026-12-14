use std::env;
use std::ffi::OsStr;
use std::fmt::{self, Write};
use std::fs;
use std::io::ErrorKind;
use std::path::{self, Path, PathBuf};
use std::process::{Command, Output};

use anyhow::{Context, Result, bail};

use crate::display;
use crate::error::Hinted;
use crate::run_log;

const LABEL: &str = "io.github.osrim.balai";
const WEEKDAYS: [u8; 5] = [1, 2, 3, 4, 5];
/// What `launchctl bootout` exits with when launchd hasn't loaded the job.
const NOT_LOADED: i32 = 3;

/// When unattended runs start, as the LaunchAgent records it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Schedule {
    pub days: Days,
    pub time: Time,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Days {
    Weekdays,
    EveryDay,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Time {
    hour: u8,
    minute: u8,
}

impl Schedule {
    /// Whether runs start on `weekday`, counted from 0 for Sunday as launchd counts.
    pub fn runs_on(self, weekday: u8) -> bool {
        match self.days {
            Days::EveryDay => true,
            Days::Weekdays => WEEKDAYS.contains(&weekday),
        }
    }
}

impl Time {
    pub fn minute_of_day(self) -> u16 {
        u16::from(self.hour) * 60 + u16::from(self.minute)
    }

    pub const NOON: Time = Time {
        hour: 12,
        minute: 0,
    };

    /// A 24-hour time typed as `HH:MM`.
    pub fn parse(typed: &str) -> Option<Time> {
        let (hour, minute) = typed.split_once(':')?;
        let number = |digits: &str, max_len: usize| {
            (digits.len() <= max_len && digits.bytes().all(|byte| byte.is_ascii_digit()))
                .then(|| digits.parse::<u8>().ok())
                .flatten()
        };
        let time = Time {
            hour: number(hour, 2)?,
            minute: number(minute, 2).filter(|_| minute.len() == 2)?,
        };
        (time.hour < 24 && time.minute < 60).then_some(time)
    }
}

impl fmt::Display for Time {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:02}:{:02}", self.hour, self.minute)
    }
}

impl fmt::Display for Schedule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let days = match self.days {
            Days::Weekdays => "Weekdays",
            Days::EveryDay => "Every day",
        };
        write!(f, "{days} at {}", self.time)
    }
}

/// The schedule the LaunchAgent records, or `None` when it's off.
pub fn read(home: &Path) -> Result<Option<Schedule>> {
    let path = path(home);
    let shown = display::folder(&path, home);
    let plist = match fs::read_to_string(&path) {
        Ok(plist) => plist,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("can't read {shown}")),
    };
    match read_schedule(&plist) {
        Some(schedule) => Ok(Some(schedule)),
        None => bail!(Hinted::new(
            format!("can't read the automatic run's settings in {shown}"),
            format!(
                "run launchctl bootout {}/{LABEL}, remove the file, then run balai settings again",
                domain()
            ),
        )),
    }
}

/// Writes the LaunchAgent with this process's `PATH` and `XDG_CONFIG_HOME`, and loads it in
/// place of the one launchd has. When launchd refuses it, the previous LaunchAgent goes back.
pub fn turn_on(home: &Path, schedule: Schedule) -> Result<()> {
    let path = path(home);
    let shown = display::folder(&path, home);
    let balai = env::current_exe()
        .and_then(path::absolute)
        .context("can't find the path balai runs from")?;
    let plist = plist(
        schedule,
        &balai,
        env::var_os("PATH").as_deref(),
        env::var_os("XDG_CONFIG_HOME").as_deref(),
        &run_log::path(home),
    );
    let previous = fs::read(&path).ok();
    unload()?;
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder).with_context(|| format!("can't create {}", folder.display()))?;
    }
    fs::write(&path, plist).with_context(|| format!("can't write {shown}"))?;
    let output = bootstrap(&path)?;
    if !output.status.success() {
        let refused = failed("bootstrap", &output);
        // shortcut: a failed restore goes unreported, since the refusal is the error to act on.
        match previous {
            Some(previous) => {
                if fs::write(&path, previous).is_ok() {
                    let _ = bootstrap(&path);
                }
            }
            None => {
                let _ = fs::remove_file(&path);
            }
        }
        bail!(refused);
    }
    Ok(())
}

/// Unloads the LaunchAgent and removes it.
pub fn turn_off(home: &Path) -> Result<()> {
    let path = path(home);
    unload()?;
    fs::remove_file(&path).with_context(|| format!("can't remove {}", display::folder(&path, home)))
}

pub fn path(home: &Path) -> PathBuf {
    home.join("Library/LaunchAgents")
        .join(format!("{LABEL}.plist"))
}

fn domain() -> String {
    format!("gui/{}", rustix::process::getuid().as_raw())
}

fn bootstrap(path: &Path) -> Result<Output> {
    launchctl(&["bootstrap".as_ref(), domain().as_ref(), path.as_os_str()])
}

fn unload() -> Result<()> {
    let output = launchctl(&[
        OsStr::new("bootout"),
        format!("{}/{LABEL}", domain()).as_ref(),
    ])?;
    if !output.status.success() && output.status.code() != Some(NOT_LOADED) {
        bail!(failed("bootout", &output));
    }
    Ok(())
}

fn launchctl(args: &[&OsStr]) -> Result<Output> {
    Command::new("launchctl")
        .args(args)
        .output()
        .context("can't run launchctl")
}

fn failed(command: &str, output: &Output) -> String {
    let code = output
        .status
        .code()
        .map_or_else(|| "a signal".to_owned(), |code| code.to_string());
    let stderr = String::from_utf8_lossy(&output.stderr);
    format!(
        "launchctl {command} failed with exit code {code}: {}",
        display::escaped(stderr.trim())
    )
}

// shortcut: a plist string holds only UTF-8, so a path that isn't UTF-8 is written lossily.
fn plist(
    schedule: Schedule,
    balai: &Path,
    path: Option<&OsStr>,
    xdg_config_home: Option<&OsStr>,
    log: &Path,
) -> String {
    let string = |text: &OsStr| {
        let text = text.to_string_lossy();
        format!(
            "<string>{}</string>",
            text.replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
        )
    };
    let mut environment = String::new();
    for (name, value) in [("PATH", path), ("XDG_CONFIG_HOME", xdg_config_home)] {
        if let Some(value) = value {
            let _ = write!(
                environment,
                "\t\t<key>{name}</key>\n\t\t{}\n",
                string(value)
            );
        }
    }
    let weekdays: &[u8] = match schedule.days {
        Days::Weekdays => &WEEKDAYS,
        Days::EveryDay => &[],
    };
    let intervals = interval_dicts(weekdays, schedule.time);
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
         \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n\
         <dict>\n\
         \t<key>Label</key>\n\
         \t<string>{LABEL}</string>\n\
         \t<key>ProgramArguments</key>\n\
         \t<array>\n\
         \t\t{balai}\n\
         \t\t<string>clean</string>\n\
         \t\t<string>--unattended</string>\n\
         \t</array>\n\
         \t<key>EnvironmentVariables</key>\n\
         \t<dict>\n\
         {environment}\
         \t</dict>\n\
         \t<key>StandardErrorPath</key>\n\
         \t{log}\n\
         \t<key>StartCalendarInterval</key>\n\
         \t<array>\n\
         {intervals}\
         \t</array>\n\
         </dict>\n\
         </plist>\n",
        balai = string(balai.as_os_str()),
        log = string(log.as_os_str()),
    )
}

/// One `StartCalendarInterval` dict per weekday, or one with no weekday for every day.
fn interval_dicts(weekdays: &[u8], time: Time) -> String {
    let entry = |key: &str, value: u8| {
        format!("\t\t\t<key>{key}</key>\n\t\t\t<integer>{value}</integer>\n")
    };
    let dict = |weekday: Option<u8>| {
        let weekday = weekday.map(|day| entry("Weekday", day)).unwrap_or_default();
        format!(
            "\t\t<dict>\n{weekday}{}{}\t\t</dict>\n",
            entry("Hour", time.hour),
            entry("Minute", time.minute)
        )
    };
    if weekdays.is_empty() {
        dict(None)
    } else {
        weekdays.iter().map(|&day| dict(Some(day))).collect()
    }
}

/// The schedule in a plist as balai writes it, or `None` for any other `StartCalendarInterval`.
fn read_schedule(plist: &str) -> Option<Schedule> {
    let tags: String = plist.lines().map(str::trim).collect();
    let (_, after) = tags.split_once("<key>StartCalendarInterval</key><array><dict>")?;
    let (dicts, _) = after.split_once("</dict></array>")?;
    let intervals = dicts
        .split("</dict><dict>")
        .map(read_interval)
        .collect::<Option<Vec<_>>>()?;
    let (_, time) = *intervals.first()?;
    if intervals.iter().any(|(_, other)| *other != time) {
        return None;
    }
    let weekdays: Vec<Option<u8>> = intervals.iter().map(|(weekday, _)| *weekday).collect();
    let days = if weekdays == [None] {
        Days::EveryDay
    } else if weekdays == WEEKDAYS.map(Some) {
        Days::Weekdays
    } else {
        return None;
    };
    Some(Schedule { days, time })
}

/// The weekday and time of one `StartCalendarInterval` dict, read from its tags.
fn read_interval(dict: &str) -> Option<(Option<u8>, Time)> {
    let (mut weekday, mut hour, mut minute) = (None, None, None);
    for entry in dict.split("<key>").skip(1) {
        let (key, value) = entry.split_once("</key><integer>")?;
        let value = value.strip_suffix("</integer>")?.parse().ok()?;
        match key {
            "Weekday" => weekday = Some(value),
            "Hour" => hour = Some(value),
            "Minute" => minute = Some(value),
            _ => return None,
        }
    }
    let time = Time {
        hour: hour?,
        minute: minute?,
    };
    (time.hour < 24 && time.minute < 60).then_some((weekday, time))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn time(hour: u8, minute: u8) -> Time {
        Time { hour, minute }
    }

    #[test]
    fn a_time_reads_as_24_hour_hh_mm() {
        for (typed, read) in [
            ("07:30", time(7, 30)),
            ("7:30", time(7, 30)),
            ("00:00", time(0, 0)),
            ("23:59", time(23, 59)),
        ] {
            assert_eq!(Time::parse(typed), Some(read), "{typed}");
        }
        for typed in [
            "24:00", "12:60", "12:5", "1230", "", "-1:00", "+7:30", "007:30", "12:00pm", "12:",
        ] {
            assert_eq!(Time::parse(typed), None, "{typed}");
        }
    }

    #[test]
    fn a_launch_agent_balai_writes_reads_back_as_its_schedule() {
        for schedule in [
            Schedule {
                days: Days::Weekdays,
                time: time(12, 0),
            },
            Schedule {
                days: Days::EveryDay,
                time: time(7, 5),
            },
        ] {
            let plist = plist(
                schedule,
                Path::new("/opt/homebrew/bin/balai"),
                Some(OsStr::new("/a&b/bin:/usr/bin")),
                None,
                Path::new("/Users/someone/Library/Logs/balai/balai.log"),
            );

            assert_eq!(read_schedule(&plist), Some(schedule), "{plist}");
        }
    }

    #[test]
    fn a_path_with_markup_characters_is_escaped_in_the_plist() {
        let plist = plist(
            Schedule {
                days: Days::EveryDay,
                time: Time::NOON,
            },
            Path::new("/opt/homebrew/bin/balai"),
            Some(OsStr::new("/a&b/<bin>:/usr/bin")),
            None,
            Path::new("/log"),
        );

        assert!(
            plist.contains("<string>/a&amp;b/&lt;bin&gt;:/usr/bin</string>"),
            "{plist}"
        );
    }

    #[test]
    fn a_start_calendar_interval_balai_does_not_write_reads_as_none() {
        let interval = |weekday: Option<u8>, hour: u8| {
            let weekday = weekday
                .map(|day| format!("<key>Weekday</key><integer>{day}</integer>"))
                .unwrap_or_default();
            format!(
                "<dict>{weekday}<key>Hour</key><integer>{hour}</integer><key>Minute</key><integer>0</integer></dict>"
            )
        };
        let plist = |intervals: &[String]| {
            format!(
                "<plist><dict><key>StartCalendarInterval</key><array>{}</array></dict></plist>",
                intervals.concat()
            )
        };

        for (name, plist) in [
            ("Mondays only", plist(&[interval(Some(1), 9)])),
            ("two times", plist(&[interval(None, 9), interval(None, 17)])),
            ("a dict, not an array", interval(None, 9)),
            ("an hour past 23", plist(&[interval(None, 24)])),
            ("no interval", "<plist><dict></dict></plist>".to_owned()),
        ] {
            assert_eq!(read_schedule(&plist), None, "{name}: {plist}");
        }
    }
}
