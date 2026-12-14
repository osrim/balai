use std::collections::BTreeSet;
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

/// When unattended runs start: the LaunchAgent's `StartCalendarInterval` dicts, read as a preset
/// when they match one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Schedule {
    Weekdays(Time),
    EveryDay(Time),
    /// Dicts that match no preset, as the LaunchAgent holds them.
    Custom(Vec<Interval>),
}

/// One `StartCalendarInterval` dict, in launchd's terms: a key it leaves out matches every value.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Interval {
    month: Option<u8>,
    day: Option<u8>,
    /// From 0 for Sunday, with 7 also Sunday.
    weekday: Option<u8>,
    hour: Option<u8>,
    minute: Option<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Time {
    hour: u8,
    minute: u8,
}

impl Schedule {
    fn intervals(&self) -> Vec<Interval> {
        let at = |weekday, time: Time| Interval {
            weekday,
            hour: Some(time.hour),
            minute: Some(time.minute),
            ..Interval::default()
        };
        match self {
            Self::Weekdays(time) => WEEKDAYS.iter().map(|&day| at(Some(day), *time)).collect(),
            Self::EveryDay(time) => vec![at(None, *time)],
            Self::Custom(intervals) => intervals.clone(),
        }
    }

    /// The preset `intervals` match in any order, or a custom schedule.
    fn from_intervals(intervals: Vec<Interval>) -> Self {
        let set = |intervals: &[Interval]| intervals.iter().copied().collect::<BTreeSet<_>>();
        if let Some(&Interval {
            hour: Some(hour),
            minute: Some(minute),
            ..
        }) = intervals.first()
        {
            let time = Time { hour, minute };
            for preset in [Self::Weekdays(time), Self::EveryDay(time)] {
                if set(&preset.intervals()) == set(&intervals) {
                    return preset;
                }
            }
        }
        Self::Custom(intervals)
    }

    /// The minutes of `day`, counted from 1970-01-01, at which runs start, in order.
    pub fn starts_on(&self, day: u64) -> Vec<u16> {
        let (_, month, day_of_month) = run_log::civil_from_days(day);
        let weekday = run_log::weekday(day);
        let mut minutes: Vec<u16> = self
            .intervals()
            .iter()
            .filter(|interval| interval.falls_on(month, day_of_month, weekday))
            .flat_map(Interval::minutes)
            .collect();
        minutes.sort_unstable();
        minutes.dedup();
        minutes
    }
}

impl Interval {
    fn falls_on(self, month: u64, day: u64, weekday: u8) -> bool {
        self.month.is_none_or(|wanted| u64::from(wanted) == month)
            && self.day.is_none_or(|wanted| u64::from(wanted) == day)
            && self.weekday.is_none_or(|wanted| wanted % 7 == weekday)
    }

    fn minutes(&self) -> Vec<u16> {
        let hours = self.hour.map_or(0..=23, |hour| hour..=hour);
        let minutes = self.minute.map_or(0..=59, |minute| minute..=minute);
        hours
            .flat_map(|hour| {
                minutes
                    .clone()
                    .map(move |minute| u16::from(hour) * 60 + u16::from(minute))
            })
            .collect()
    }
}

#[cfg(test)]
impl Interval {
    pub fn at(weekday: Option<u8>, hour: u8, minute: u8) -> Self {
        Self {
            weekday,
            hour: Some(hour),
            minute: Some(minute),
            ..Self::default()
        }
    }
}

impl Time {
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
        match self {
            Self::Weekdays(time) => write!(f, "Weekdays at {time}"),
            Self::EveryDay(time) => write!(f, "Every day at {time}"),
            Self::Custom(_) => f.write_str("Custom launchd schedule"),
        }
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
pub fn turn_on(home: &Path, schedule: &Schedule) -> Result<()> {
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
    schedule: &Schedule,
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
    let intervals = interval_dicts(&schedule.intervals());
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

fn interval_dicts(intervals: &[Interval]) -> String {
    let dict = |interval: &Interval| {
        let entries: String = [
            ("Month", interval.month),
            ("Day", interval.day),
            ("Weekday", interval.weekday),
            ("Hour", interval.hour),
            ("Minute", interval.minute),
        ]
        .into_iter()
        .filter_map(|(key, value)| {
            value.map(|value| format!("\t\t\t<key>{key}</key>\n\t\t\t<integer>{value}</integer>\n"))
        })
        .collect();
        format!("\t\t<dict>\n{entries}\t\t</dict>\n")
    };
    intervals.iter().map(dict).collect()
}

/// The schedule of a plist's `StartCalendarInterval`, an array of dicts or one dict, or `None`
/// when it has none or holds a key or value launchd doesn't take.
// shortcut: an empty dict written as `<dict/>` reads as `None`, though launchd runs it every minute.
fn read_schedule(plist: &str) -> Option<Schedule> {
    let tags: String = plist.lines().map(str::trim).collect();
    let (_, after) = tags.split_once("<key>StartCalendarInterval</key>")?;
    let (dicts, _) = match after.strip_prefix("<array><dict>") {
        Some(array) => array.split_once("</dict></array>")?,
        None => after.strip_prefix("<dict>")?.split_once("</dict>")?,
    };
    let intervals = dicts
        .split("</dict><dict>")
        .map(read_interval)
        .collect::<Option<Vec<_>>>()?;
    Some(Schedule::from_intervals(intervals))
}

/// One `StartCalendarInterval` dict, read from its tags.
fn read_interval(dict: &str) -> Option<Interval> {
    let mut interval = Interval::default();
    for entry in dict.split("<key>").skip(1) {
        let (key, value) = entry.split_once("</key><integer>")?;
        let value: u8 = value.strip_suffix("</integer>")?.parse().ok()?;
        let (field, range) = match key {
            "Month" => (&mut interval.month, 1..=12),
            "Day" => (&mut interval.day, 1..=31),
            "Weekday" => (&mut interval.weekday, 0..=7),
            "Hour" => (&mut interval.hour, 0..=23),
            "Minute" => (&mut interval.minute, 0..=59),
            _ => return None,
        };
        if !range.contains(&value) {
            return None;
        }
        *field = Some(value);
    }
    Some(interval)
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

    fn plist_of(schedule: &Schedule) -> String {
        plist(
            schedule,
            Path::new("/opt/homebrew/bin/balai"),
            Some(OsStr::new("/a&b/bin:/usr/bin")),
            None,
            Path::new("/Users/someone/Library/Logs/balai/balai.log"),
        )
    }

    /// A plist with `dicts` as its `StartCalendarInterval`, written as one line of tags.
    fn hand_written(dicts: &str) -> String {
        format!("<plist><dict><key>StartCalendarInterval</key>{dicts}</dict></plist>")
    }

    #[test]
    fn a_launch_agent_balai_writes_reads_back_as_its_schedule() {
        for schedule in [
            Schedule::Weekdays(time(12, 0)),
            Schedule::EveryDay(time(7, 5)),
            Schedule::Custom(vec![
                Interval {
                    month: Some(12),
                    day: Some(1),
                    ..Interval::default()
                },
                Interval::at(Some(7), 17, 30),
            ]),
        ] {
            let plist = plist_of(&schedule);

            assert_eq!(read_schedule(&plist), Some(schedule), "{plist}");
        }
    }

    #[test]
    fn a_path_with_markup_characters_is_escaped_in_the_plist() {
        let plist = plist(
            &Schedule::EveryDay(Time::NOON),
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
    fn a_presets_dicts_read_back_as_the_preset_in_any_order() {
        let weekday = |day: u8| {
            format!(
                "<dict><key>Minute</key><integer>30</integer><key>Hour</key><integer>9</integer>\
                 <key>Weekday</key><integer>{day}</integer></dict>"
            )
        };
        let plist = hand_written(&format!(
            "<array>{}</array>",
            [5, 3, 1, 2, 4].map(weekday).concat()
        ));

        assert_eq!(read_schedule(&plist), Some(Schedule::Weekdays(time(9, 30))));
    }

    #[test]
    fn dicts_that_match_no_preset_read_back_as_a_custom_schedule() {
        let mondays = "<dict><key>Weekday</key><integer>1</integer>\
                       <key>Hour</key><integer>9</integer><key>Minute</key><integer>0</integer></dict>";
        let at = |hour: u8| {
            format!(
                "<dict><key>Hour</key><integer>{hour}</integer><key>Minute</key><integer>0</integer></dict>"
            )
        };
        for (name, dicts, intervals) in [
            (
                "Mondays only",
                format!("<array>{mondays}</array>"),
                vec![Interval::at(Some(1), 9, 0)],
            ),
            (
                "two times a day",
                format!("<array>{}{}</array>", at(9), at(17)),
                vec![Interval::at(None, 9, 0), Interval::at(None, 17, 0)],
            ),
            (
                "one dict, not an array",
                mondays.to_owned(),
                vec![Interval::at(Some(1), 9, 0)],
            ),
            (
                "the first of every month, every minute of 08:00",
                "<array><dict><key>Day</key><integer>1</integer>\
                 <key>Hour</key><integer>8</integer></dict></array>"
                    .to_owned(),
                vec![Interval {
                    day: Some(1),
                    hour: Some(8),
                    ..Interval::default()
                }],
            ),
        ] {
            let plist = hand_written(&dicts);

            assert_eq!(
                read_schedule(&plist),
                Some(Schedule::Custom(intervals)),
                "{name}: {plist}"
            );
        }
    }

    #[test]
    fn a_start_calendar_interval_launchd_does_not_take_reads_as_none() {
        for (name, plist) in [
            (
                "an hour past 23",
                hand_written("<array><dict><key>Hour</key><integer>24</integer></dict></array>"),
            ),
            (
                "a weekday past 7",
                hand_written("<array><dict><key>Weekday</key><integer>8</integer></dict></array>"),
            ),
            (
                "day 0",
                hand_written("<array><dict><key>Day</key><integer>0</integer></dict></array>"),
            ),
            (
                "an unknown key",
                hand_written("<array><dict><key>Second</key><integer>0</integer></dict></array>"),
            ),
            ("an empty array", hand_written("<array></array>")),
            ("no interval", "<plist><dict></dict></plist>".to_owned()),
        ] {
            assert_eq!(read_schedule(&plist), None, "{name}: {plist}");
        }
    }

    /// Mon 14 Dec 2026, as days since 1970-01-01.
    const MONDAY_14_DEC: u64 = 20_801;

    #[test]
    fn runs_start_on_the_minutes_the_dicts_give_for_the_day() {
        let sunday = MONDAY_14_DEC - 1;
        let tuesday_1_dec = MONDAY_14_DEC - 13;
        let custom = Schedule::Custom(vec![
            Interval::at(Some(7), 9, 0),
            Interval::at(Some(1), 17, 30),
            Interval::at(Some(1), 17, 30),
            Interval {
                month: Some(12),
                day: Some(1),
                hour: Some(23),
                ..Interval::default()
            },
        ]);
        for (name, schedule, day, minutes) in [
            (
                "weekdays on a Monday",
                Schedule::Weekdays(time(12, 0)),
                MONDAY_14_DEC,
                vec![720],
            ),
            (
                "weekdays on a Sunday",
                Schedule::Weekdays(time(12, 0)),
                sunday,
                vec![],
            ),
            (
                "every day on a Sunday",
                Schedule::EveryDay(time(7, 5)),
                sunday,
                vec![425],
            ),
            ("weekday 7 is Sunday", custom.clone(), sunday, vec![540]),
            (
                "a repeated dict runs once",
                custom.clone(),
                MONDAY_14_DEC,
                vec![1050],
            ),
            (
                "every minute of an hour on 1 Dec",
                custom,
                tuesday_1_dec,
                (1380..1440).collect(),
            ),
        ] {
            assert_eq!(schedule.starts_on(day), minutes, "{name}");
        }
    }
}
