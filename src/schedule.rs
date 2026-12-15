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
const MOST_INTERVALS: usize = 100;
/// What `launchctl bootout` exits with when launchd hasn't loaded the job.
const NOT_LOADED: i32 = 3;

/// When unattended runs start: the LaunchAgent's `StartCalendarInterval` dicts, read as a preset
/// when they match one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Schedule {
    Weekdays(Time),
    EveryDay(Time),
    Cron(Cron),
    /// Dicts that match no preset or cron expression, as the LaunchAgent holds them.
    Custom(Vec<Interval>),
}

/// A 5-field cron expression. A field is `None` when it holds every value it can.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cron {
    minute: Option<BTreeSet<u8>>,
    hour: Option<BTreeSet<u8>>,
    day: Option<BTreeSet<u8>>,
    month: Option<BTreeSet<u8>>,
    /// From 0 for Sunday.
    weekday: Option<BTreeSet<u8>>,
}

/// A field of a cron expression: its name and the values it takes.
struct Field {
    name: &'static str,
    first: u8,
    last: u8,
}

const FIELDS: [Field; 5] = [
    Field {
        name: "minute",
        first: 0,
        last: 59,
    },
    Field {
        name: "hour",
        first: 0,
        last: 23,
    },
    Field {
        name: "day of month",
        first: 1,
        last: 31,
    },
    Field {
        name: "month",
        first: 1,
        last: 12,
    },
    Field {
        name: "day of week",
        first: 0,
        last: 7,
    },
];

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
            Self::Cron(cron) => cron.intervals(),
            Self::Custom(intervals) => intervals.clone(),
        }
    }

    /// The schedule a typed cron expression writes, or why balai can't write it.
    pub fn cron(typed: &str) -> Result<Self, String> {
        let cron = Cron::parse(typed)?;
        let count = cron.interval_count();
        if count > MOST_INTERVALS {
            return Err(format!(
                "{} needs {count} launchd intervals. Type one that needs {MOST_INTERVALS} or fewer",
                display::escaped(typed.trim())
            ));
        }
        Ok(Self::from_intervals(cron.intervals()))
    }

    /// The preset `intervals` match in any order, else the cron expression that writes them, or a
    /// custom schedule.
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
        let cron = Cron::reading(&intervals);
        if set(&cron.intervals()) == set(&intervals) {
            return Self::Cron(cron);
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

impl Cron {
    fn parse(typed: &str) -> Result<Self, String> {
        let typed = typed.trim();
        if typed.starts_with('@') {
            return Err(format!(
                "{} is a macro. Type 5 fields, such as 0 9 * * 1-5",
                display::escaped(typed)
            ));
        }
        let texts: Vec<&str> = typed.split_whitespace().collect();
        let [minute, hour, day, month, weekday] = texts.as_slice() else {
            return Err(format!(
                "{} isn't 5 fields. Type the minute, hour, day of month, month and day of week, \
                 such as 0 9 * * 1-5",
                display::escaped(typed)
            ));
        };
        let [
            minute_field,
            hour_field,
            day_field,
            month_field,
            weekday_field,
        ] = &FIELDS;
        let mut cron = Self {
            minute: minute_field.parse(minute)?,
            hour: hour_field.parse(hour)?,
            day: day_field.parse(day)?,
            month: month_field.parse(month)?,
            weekday: weekday_field.parse(weekday)?,
        };
        let both_days_written = !day.starts_with('*') && !weekday.starts_with('*');
        if !both_days_written && cron.day.is_some() && cron.weekday.is_some() {
            return Err(format!(
                "{} runs only on days both day fields match, which launchd can't schedule. \
                 Leave the day of month or the day of week as *",
                display::escaped(typed)
            ));
        }
        if both_days_written && cron.day.is_none() != cron.weekday.is_none() {
            // cron runs on either day field, and one of them holds every day
            cron.day = None;
            cron.weekday = None;
        }
        Ok(cron)
    }

    /// The expression whose fields hold the values `intervals` hold, which writes them only when
    /// they are the dicts of a cron expression.
    fn reading(intervals: &[Interval]) -> Self {
        let values = |key: fn(&Interval) -> Option<u8>, field: &Field| {
            let values: BTreeSet<u8> = intervals
                .iter()
                .filter_map(key)
                .map(|value| field.folded(value))
                .collect();
            (!values.is_empty() && !field.holds_every(&values)).then_some(values)
        };
        let [minute, hour, day, month, weekday] = &FIELDS;
        Self {
            minute: values(|interval| interval.minute, minute),
            hour: values(|interval| interval.hour, hour),
            day: values(|interval| interval.day, day),
            month: values(|interval| interval.month, month),
            weekday: values(|interval| interval.weekday, weekday),
        }
    }

    /// The dicts: the product of the restricted fields of each of `products`.
    fn intervals(&self) -> Vec<Interval> {
        let mut intervals = Vec::new();
        for product in self.products() {
            for month in values(product.month.as_ref()) {
                for day in values(product.day.as_ref()) {
                    for weekday in values(product.weekday.as_ref()) {
                        for hour in values(product.hour.as_ref()) {
                            for minute in values(product.minute.as_ref()) {
                                intervals.push(Interval {
                                    month,
                                    day,
                                    weekday,
                                    hour,
                                    minute,
                                });
                            }
                        }
                    }
                }
            }
        }
        intervals
    }

    fn interval_count(&self) -> usize {
        let count = |field: &Option<BTreeSet<u8>>| field.as_ref().map_or(1, BTreeSet::len);
        self.products()
            .iter()
            .map(|product| {
                [
                    &product.minute,
                    &product.hour,
                    &product.day,
                    &product.month,
                    &product.weekday,
                ]
                .map(count)
                .iter()
                .product::<usize>()
            })
            .sum()
    }

    /// This expression, or its day of month and its day of week apart when both are restricted,
    /// since cron then runs on either.
    fn products(&self) -> Vec<Self> {
        match (&self.day, &self.weekday) {
            (Some(_), Some(_)) => vec![
                Self {
                    weekday: None,
                    ..self.clone()
                },
                Self {
                    day: None,
                    ..self.clone()
                },
            ],
            _ => vec![self.clone()],
        }
    }
}

/// Each value of a field as a dict's key, or one dict without the key when it's unrestricted.
fn values(field: Option<&BTreeSet<u8>>) -> Vec<Option<u8>> {
    field.map_or_else(
        || vec![None],
        |values| values.iter().copied().map(Some).collect(),
    )
}

impl Field {
    /// The values `text` gives, or `None` when it gives every value.
    fn parse(&self, text: &str) -> Result<Option<BTreeSet<u8>>, String> {
        let shown = display::escaped(text);
        if text.contains(|c: char| c.is_ascii_alphabetic() && !matches!(c, 'L' | 'W')) {
            return Err(format!(
                "{shown} holds a name. Type numbers, such as 1-5 for Monday to Friday"
            ));
        }
        if text.contains(['L', 'W', '?', '#']) {
            return Err(format!(
                "{shown} holds L, W, ? or #. Type numbers, lists, ranges and steps"
            ));
        }
        let mut values = BTreeSet::new();
        for part in text.split(',') {
            let part = self.part(part).ok_or_else(|| {
                format!(
                    "{shown} isn't a number, a list, a range or a step, such as 5, 1,3, 1-5 or \
                     */15"
                )
            })??;
            values.extend(part.into_iter().map(|value| self.folded(value)));
        }
        Ok((!self.holds_every(&values)).then_some(values))
    }

    /// The values of one part of a list, `None` when it doesn't read as one, or an error for a
    /// number out of range.
    fn part(&self, part: &str) -> Option<Result<Vec<u8>, String>> {
        let (range, step) = match part.split_once('/') {
            Some((range, step)) => (range, Some(number(step).filter(|step| *step > 0)?)),
            None => (part, None),
        };
        let (first, last) = match range.split_once('-') {
            _ if range == "*" => (self.first, self.last),
            Some((first, last)) => (number(first)?, number(last)?),
            None if step.is_some() => return None,
            None => (number(range)?, number(range)?),
        };
        if let Some(outside) = [first, last]
            .into_iter()
            .find(|value| !(self.first..=self.last).contains(value))
        {
            return Some(Err(self.out_of_range(outside)));
        }
        if first > last {
            return None;
        }
        let step = usize::from(step.unwrap_or(1));
        Some(Ok((first..=last).step_by(step).collect()))
    }

    fn out_of_range(&self, value: u8) -> String {
        let sunday = if self.takes_sunday_twice() {
            ", with 0 and 7 both Sunday"
        } else {
            ""
        };
        format!(
            "{value} is out of range for the {}. Type {} to {}{sunday}",
            self.name, self.first, self.last
        )
    }

    /// Whether `values`, folded, hold every value the field takes.
    fn holds_every(&self, values: &BTreeSet<u8>) -> bool {
        (self.first..=self.last).all(|value| values.contains(&self.folded(value)))
    }

    /// `value`, with Sunday as 0 in the day of week.
    fn folded(&self, value: u8) -> u8 {
        if self.takes_sunday_twice() {
            value % 7
        } else {
            value
        }
    }

    fn takes_sunday_twice(&self) -> bool {
        self.last == 7
    }
}

fn number(digits: &str) -> Option<u8> {
    (!digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| digits.parse().ok())
        .flatten()
}

impl fmt::Display for Cron {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let fields = [
            &self.minute,
            &self.hour,
            &self.day,
            &self.month,
            &self.weekday,
        ]
        .map(|field| field.as_ref().map_or_else(|| "*".to_owned(), runs));
        f.write_str(&fields.join(" "))
    }
}

/// `values` as a list, with a range for 3 or more in a row.
fn runs(values: &BTreeSet<u8>) -> String {
    let mut runs: Vec<(u8, u8)> = Vec::new();
    for &value in values {
        match runs.last_mut() {
            Some((_, last)) if *last + 1 == value => *last = value,
            _ => runs.push((value, value)),
        }
    }
    runs.iter()
        .flat_map(|&(first, last)| match last - first {
            0 => vec![first.to_string()],
            1 => vec![first.to_string(), last.to_string()],
            _ => vec![format!("{first}-{last}")],
        })
        .collect::<Vec<_>>()
        .join(",")
}

impl Interval {
    /// launchd starts a dict with both a day and a weekday when either matches.
    fn falls_on(self, month: u64, day: u64, weekday: u8) -> bool {
        let on_day = self.day.map(|wanted| u64::from(wanted) == day);
        let on_weekday = self.weekday.map(|wanted| wanted % 7 == weekday);
        let on_either = match (on_day, on_weekday) {
            (Some(on_day), Some(on_weekday)) => on_day || on_weekday,
            (on_day, on_weekday) => on_day.or(on_weekday).unwrap_or(true),
        };
        self.month.is_none_or(|wanted| u64::from(wanted) == month) && on_either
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
impl Time {
    pub fn new(hour: u8, minute: u8) -> Self {
        Self { hour, minute }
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
            Self::Cron(cron) => write!(f, "Cron {cron}"),
            Self::Custom(_) => f.write_str("Custom launchd schedule"),
        }
    }
}

/// The schedule in a sentence, such as `weekdays at 12:00`, or `off`.
pub fn label(schedule: Option<&Schedule>) -> String {
    match schedule {
        None => "off".to_owned(),
        Some(Schedule::Weekdays(time)) => format!("weekdays at {time}"),
        Some(Schedule::EveryDay(time)) => format!("every day at {time}"),
        Some(Schedule::Cron(cron)) => format!("cron {cron}"),
        Some(Schedule::Custom(_)) => "custom launchd schedule".to_owned(),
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

    fn cron(typed: &str) -> Schedule {
        Schedule::cron(typed).unwrap_or_else(|refused| panic!("{typed}: {refused}"))
    }

    #[test]
    fn a_cron_expression_reads_back_in_normal_form_or_as_the_preset_its_dicts_match() {
        for (typed, shown) in [
            ("0 9,17 * * 1-5", "Cron 0 9,17 * * 1-5"),
            ("*/15 9-17 * * *", "Cron 0,15,30,45 9-17 * * *"),
            ("10-50/20 8 * 1,2,3 *", "Cron 10,30,50 8 * 1-3 *"),
            ("0 */6 * * 6-7", "Cron 0 0,6,12,18 * * 0,6"),
            ("30 8 1,15 * 5", "Cron 30 8 1,15 * 5"),
            ("0 9 * * 0-7", "Every day at 09:00"),
            ("0 12 * * 1-5", "Weekdays at 12:00"),
            ("5 7 * * *", "Every day at 07:05"),
            ("0 9 1-31 * *", "Every day at 09:00"),
            ("0 9 1-31 * 1-5", "Every day at 09:00"),
            ("0 9 1-15 * 0-7", "Every day at 09:00"),
            ("0 9 */1 * 1-5", "Weekdays at 09:00"),
            ("* * * * *", "Cron * * * * *"),
            ("  0  9 * *   1 ", "Cron 0 9 * * 1"),
        ] {
            let schedule = cron(typed);
            let plist = plist_of(&schedule);

            assert_eq!(read_schedule(&plist), Some(schedule), "{typed}: {plist}");
            assert_eq!(cron(typed).to_string(), shown, "{typed}");
        }
    }

    #[test]
    fn each_restricted_field_of_a_cron_expression_is_a_key_of_every_dict() {
        let dict = |month, day, weekday, hour, minute| Interval {
            month,
            day,
            weekday,
            hour,
            minute,
        };
        for (typed, dicts) in [
            (
                "0 9,17 * * 1-2",
                vec![
                    Interval::at(Some(1), 9, 0),
                    Interval::at(Some(2), 9, 0),
                    Interval::at(Some(1), 17, 0),
                    Interval::at(Some(2), 17, 0),
                ],
            ),
            (
                "* 8 1 6 *",
                vec![dict(Some(6), Some(1), None, Some(8), None)],
            ),
            ("* * * * *", vec![Interval::default()]),
            (
                "30 8 1,15 * 5",
                vec![
                    dict(None, Some(1), None, Some(8), Some(30)),
                    dict(None, Some(15), None, Some(8), Some(30)),
                    Interval::at(Some(5), 8, 30),
                ],
            ),
            ("0 0 * * 7", vec![Interval::at(Some(0), 0, 0)]),
        ] {
            let written: BTreeSet<_> = cron(typed).intervals().into_iter().collect();

            assert_eq!(written, dicts.into_iter().collect(), "{typed}");
        }
    }

    #[test]
    fn a_cron_expression_that_needs_more_than_100_dicts_is_refused_with_the_count() {
        assert_eq!(
            Schedule::cron("*/5 */2 * * *"),
            Err(
                "*/5 */2 * * * needs 144 launchd intervals. Type one that needs 100 or fewer"
                    .to_owned()
            )
        );
        assert!(Schedule::cron("*/6 0-9 * * *").is_ok(), "exactly 100");
        assert_eq!(
            Schedule::cron("*/10 8-11 1-3 * 1-2"),
            Err(
                "*/10 8-11 1-3 * 1-2 needs 120 launchd intervals. Type one that needs 100 or \
                 fewer"
                    .to_owned()
            ),
            "the union of 72 and 48 dicts"
        );
    }

    #[test]
    fn a_cron_expression_balai_cannot_turn_into_dicts_is_refused_with_a_hint() {
        for (typed, refused) in [
            (
                "0 9 * *",
                "0 9 * * isn't 5 fields. Type the minute, hour, day of month, month and day of \
                 week, such as 0 9 * * 1-5",
            ),
            (
                "@daily",
                "@daily is a macro. Type 5 fields, such as 0 9 * * 1-5",
            ),
            (
                "0 9 * * MON-FRI",
                "MON-FRI holds a name. Type numbers, such as 1-5 for Monday to Friday",
            ),
            (
                "0 9 * * WED",
                "WED holds a name. Type numbers, such as 1-5 for Monday to Friday",
            ),
            (
                "0 9 * JUL *",
                "JUL holds a name. Type numbers, such as 1-5 for Monday to Friday",
            ),
            (
                "0 9 * JAN *",
                "JAN holds a name. Type numbers, such as 1-5 for Monday to Friday",
            ),
            (
                "0 9 L * *",
                "L holds L, W, ? or #. Type numbers, lists, ranges and steps",
            ),
            (
                "0 9 15W * *",
                "15W holds L, W, ? or #. Type numbers, lists, ranges and steps",
            ),
            (
                "0 9 ? * 1",
                "? holds L, W, ? or #. Type numbers, lists, ranges and steps",
            ),
            (
                "0 9 * * 5#2",
                "5#2 holds L, W, ? or #. Type numbers, lists, ranges and steps",
            ),
            (
                "60 9 * * *",
                "60 is out of range for the minute. Type 0 to 59",
            ),
            (
                "0 24 * * *",
                "24 is out of range for the hour. Type 0 to 23",
            ),
            (
                "0 9 0 * *",
                "0 is out of range for the day of month. Type 1 to 31",
            ),
            (
                "0 9 * 13 *",
                "13 is out of range for the month. Type 1 to 12",
            ),
            (
                "0 9 * * 8",
                "8 is out of range for the day of week. Type 0 to 7, with 0 and 7 both Sunday",
            ),
            (
                "0 9 * * 5-1",
                "5-1 isn't a number, a list, a range or a step, such as 5, 1,3, 1-5 or */15",
            ),
            (
                "*/0 9 * * *",
                "*/0 isn't a number, a list, a range or a step, such as 5, 1,3, 1-5 or */15",
            ),
            (
                "5/10 9 * * *",
                "5/10 isn't a number, a list, a range or a step, such as 5, 1,3, 1-5 or */15",
            ),
            (
                "0,,30 9 * * *",
                "0,,30 isn't a number, a list, a range or a step, such as 5, 1,3, 1-5 or */15",
            ),
            (
                "-1 9 * * *",
                "-1 isn't a number, a list, a range or a step, such as 5, 1,3, 1-5 or */15",
            ),
            (
                "0 9 */2 * 1",
                "0 9 */2 * 1 runs only on days both day fields match, which launchd can't \
                 schedule. Leave the day of month or the day of week as *",
            ),
            (
                "0 9 1,15 * */2",
                "0 9 1,15 * */2 runs only on days both day fields match, which launchd can't \
                 schedule. Leave the day of month or the day of week as *",
            ),
        ] {
            assert_eq!(Schedule::cron(typed), Err(refused.to_owned()), "{typed}");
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
    fn dicts_that_match_no_preset_read_back_as_the_cron_expression_that_writes_them() {
        let at = |hour: u8| {
            format!(
                "<dict><key>Hour</key><integer>{hour}</integer><key>Minute</key><integer>0</integer></dict>"
            )
        };
        let mondays = "<dict><key>Weekday</key><integer>1</integer>\
                       <key>Hour</key><integer>9</integer><key>Minute</key><integer>0</integer></dict>";
        for (name, dicts, shown) in [
            (
                "Mondays only",
                format!("<array>{mondays}</array>"),
                "Cron 0 9 * * 1",
            ),
            (
                "two times a day",
                format!("<array>{}{}</array>", at(17), at(9)),
                "Cron 0 9,17 * * *",
            ),
            (
                "one dict, not an array",
                mondays.to_owned(),
                "Cron 0 9 * * 1",
            ),
            (
                "the first of every month, every minute of 08:00",
                "<array><dict><key>Day</key><integer>1</integer>\
                 <key>Hour</key><integer>8</integer></dict></array>"
                    .to_owned(),
                "Cron * 8 1 * *",
            ),
        ] {
            let plist = hand_written(&dicts);

            assert_eq!(
                read_schedule(&plist).map(|schedule| schedule.to_string()),
                Some(shown.to_owned()),
                "{name}: {plist}"
            );
        }
    }

    #[test]
    fn dicts_no_cron_expression_writes_read_back_as_a_custom_launchd_schedule() {
        let dict = |weekday: u8, hour: u8, minute: u8| {
            format!(
                "<dict><key>Weekday</key><integer>{weekday}</integer><key>Hour</key>\
                 <integer>{hour}</integer><key>Minute</key><integer>{minute}</integer></dict>"
            )
        };
        for (name, dicts, intervals) in [
            (
                "Mondays at 09:00 and Thursdays at 17:30",
                format!("<array>{}{}</array>", dict(1, 9, 0), dict(4, 17, 30)),
                vec![Interval::at(Some(1), 9, 0), Interval::at(Some(4), 17, 30)],
            ),
            (
                "Sunday written as 7",
                format!("<array>{}</array>", dict(7, 9, 0)),
                vec![Interval::at(Some(7), 9, 0)],
            ),
            (
                "a day and a weekday in one dict",
                "<array><dict><key>Day</key><integer>1</integer>\
                 <key>Weekday</key><integer>1</integer></dict></array>"
                    .to_owned(),
                vec![Interval {
                    day: Some(1),
                    weekday: Some(1),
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

    #[test]
    fn a_cron_schedule_starts_runs_on_its_day_of_month_or_its_day_of_week() {
        let friday_11_dec = MONDAY_14_DEC - 3;
        let tuesday_1_dec = MONDAY_14_DEC - 13;
        let tuesday_15_dec = MONDAY_14_DEC + 1;
        let schedule = cron("30 8,17 1,15 * 5");
        for (name, day, minutes) in [
            ("a Friday", friday_11_dec, vec![510, 1050]),
            ("the 1st", tuesday_1_dec, vec![510, 1050]),
            ("the 15th", tuesday_15_dec, vec![510, 1050]),
            ("neither", MONDAY_14_DEC, vec![]),
        ] {
            assert_eq!(schedule.starts_on(day), minutes, "{name}");
        }
    }

    #[test]
    fn a_dict_with_a_day_and_a_weekday_starts_runs_when_either_matches() {
        let tuesday_1_dec = MONDAY_14_DEC - 13;
        let schedule = Schedule::Custom(vec![Interval {
            day: Some(1),
            ..Interval::at(Some(1), 9, 0)
        }]);
        for (name, day, minutes) in [
            ("a Monday", MONDAY_14_DEC, vec![540]),
            ("the 1st", tuesday_1_dec, vec![540]),
            ("neither", MONDAY_14_DEC + 1, vec![]),
        ] {
            assert_eq!(schedule.starts_on(day), minutes, "{name}");
        }
    }
}
