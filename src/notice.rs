use std::fs;
use std::mem::MaybeUninit;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::display;
use crate::run_log;
use crate::run_record::{Last, Run};
use crate::schedule::{self, Schedule};
use crate::size::Size;

/// What the notice line reads: the last run record, the schedule with when its LaunchAgent last
/// changed, the log's path when the log exists, and the current time.
pub struct Facts<'a> {
    pub last: Option<&'a Last>,
    pub scheduled: Option<(Schedule, SystemTime)>,
    pub log: Option<&'a str>,
    pub now: SystemTime,
}

pub struct Notice {
    pub text: String,
    /// Drawn in the plan's warning style.
    pub warning: bool,
}

/// The home screen's status line: when balai last cleaned, and when it runs on its own.
pub struct Status {
    pub last_clean: String,
    pub automatic: String,
}

/// A time on the Mac's local clock, to the minute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Moment {
    /// Days since 1970-01-01.
    day: u64,
    minute: u16,
}

impl Moment {
    /// `at` on a clock `offset` seconds east of UTC.
    pub fn new(at: SystemTime, offset: i64) -> Self {
        let seconds = at
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        let local = seconds.saturating_add_signed(offset);
        Self {
            day: local / 86_400,
            minute: u16::try_from(local % 86_400 / 60).expect("a day has fewer than 65536 minutes"),
        }
    }

    /// The calendar days from `earlier` to this moment, 0 when `earlier` is later.
    pub fn days_after(self, earlier: Self) -> u64 {
        self.day.saturating_sub(earlier.day)
    }

    /// The date, as `2026-12-02`.
    pub fn iso_date(self) -> String {
        let (year, month, day) = run_log::civil_from_days(self.day);
        format!("{year:04}-{month:02}-{day:02}")
    }
}

/// The notice now, from local files only; `None` when the LaunchAgent is missing or a file can't
/// be read.
pub fn read(home: &Path) -> Option<Notice> {
    let last = Last::read(home).ok()?;
    let schedule = schedule::read(home).ok()??;
    let changed = fs::metadata(schedule::path(home))
        .and_then(|metadata| metadata.modified())
        .ok()?;
    let log = run_log::path(home);
    let log = log.exists().then(|| display::folder(&log, home));
    let facts = Facts {
        last: last.as_ref(),
        scheduled: Some((schedule, changed)),
        log: log.as_deref(),
        now: SystemTime::now(),
    };
    notice(&facts, local)
}

/// The status line now, from the run record and the LaunchAgent.
pub fn status(home: &Path) -> Status {
    let last = Last::read(home);
    status_of(
        last.as_ref().map(Option::as_ref),
        schedule::read(home),
        SystemTime::now(),
        local,
    )
}

pub fn status_of(
    last: Result<Option<&Last>, &anyhow::Error>,
    scheduled: anyhow::Result<Option<Schedule>>,
    now: SystemTime,
    local: impl Fn(SystemTime) -> Moment,
) -> Status {
    const CANT_READ: &str = "can't read";
    let last_clean = match last {
        Err(_) => CANT_READ.to_owned(),
        Ok(None) => "never".to_owned(),
        Ok(Some(last)) => match last.at() {
            None => CANT_READ.to_owned(),
            Some(at) => {
                let outcome = match last {
                    Last::Stopped(_) => Some("stopped".to_owned()),
                    Last::Finished(record) if record.freed == Size::ZERO => {
                        Some("no space freed".to_owned())
                    }
                    Last::Finished(record) => record
                        .freed
                        .measured()
                        .map(|freed| format!("freed {freed}")),
                };
                let since = since(local(at), local(now));
                match outcome {
                    Some(outcome) => format!("{since}, {outcome}"),
                    None => since,
                }
            }
        },
    };
    let automatic = match scheduled {
        Err(_) => CANT_READ.to_owned(),
        Ok(None) => "off".to_owned(),
        Ok(Some(Schedule::Weekdays(time))) => format!("weekdays at {time}"),
        Ok(Some(Schedule::EveryDay(time))) => format!("every day at {time}"),
        Ok(Some(Schedule::Cron(cron))) => format!("cron {cron}"),
        Ok(Some(Schedule::Custom(_))) => "custom launchd schedule".to_owned(),
    };
    Status {
        last_clean,
        automatic,
    }
}

/// `at` on the Mac's clock.
// shortcut: a time the C library can't convert reads as UTC.
pub fn local(at: SystemTime) -> Moment {
    let seconds = at
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let offset = libc::time_t::try_from(seconds).ok().and_then(|seconds| {
        let mut tm = MaybeUninit::<libc::tm>::uninit();
        // SAFETY: localtime_r reads `seconds` and, when it returns non-null, has filled `tm`.
        let tm = unsafe { libc::localtime_r(&seconds, tm.as_mut_ptr()).as_ref()? };
        Some(tm.tm_gmtoff)
    });
    Moment::new(at, offset.unwrap_or(0))
}

/// The one line the home screen shows after an unattended run left something to do, if any.
pub fn notice(facts: &Facts, local: impl Fn(SystemTime) -> Moment) -> Option<Notice> {
    let now = local(facts.now);
    if facts.last.is_some_and(|last| last.run() != Run::Unattended) {
        return None;
    }
    if let Some((schedule, changed)) = &facts.scheduled {
        let from = local(match facts.last {
            Some(last) => last.at()?.max(*changed),
            None => *changed,
        });
        if missed_two(schedule, from, now) {
            return Some(Notice {
                text: format!(
                    "No automatic run since {}. Check it in Settings.",
                    since(from, now)
                ),
                warning: true,
            });
        }
    }
    let last = facts.last?;
    let at = local(last.at()?);
    let see_the_log = |text: String| Notice {
        text: match facts.log {
            Some(log) => format!("{text} Log: {log}"),
            None => text,
        },
        warning: true,
    };
    match last {
        Last::Stopped(_) => Some(see_the_log(format!(
            "The automatic run {} stopped.",
            on(at, now)
        ))),
        Last::Finished(record) if !record.failed_steps.is_empty() => Some(see_the_log(format!(
            "{} failed {}.",
            count(record.failed_steps.len(), "step"),
            on(at, now)
        ))),
        Last::Finished(record) => {
            waiting(record.reviews.len(), record.held.len()).map(|waiting| Notice {
                text: format!("{waiting}, since {}.", since(at, now)),
                warning: false,
            })
        }
    }
}

/// Whether two of the schedule's runs were due after `from`, by `now`.
fn missed_two(schedule: &Schedule, from: Moment, now: Moment) -> bool {
    (from.day..=now.day)
        .flat_map(|day| {
            schedule
                .starts_on(day)
                .into_iter()
                .map(move |minute| Moment { day, minute })
        })
        .filter(|&start| from < start && start <= now)
        .nth(1)
        .is_some()
}

/// What waits for Clean: worktrees that need a decision, other items, or both.
fn waiting(reviews: usize, others: usize) -> Option<String> {
    let decide = |reviews| {
        let verb = if reviews == 1 { "needs" } else { "need" };
        format!("{} {verb} your decision", count(reviews, "worktree"))
    };
    let items = |others| {
        let verb = if others == 1 { "waits" } else { "wait" };
        format!("{} {verb}", count(others, "item"))
    };
    Some(match (reviews, others) {
        (0, 0) => return None,
        (_, 0) => decide(reviews),
        (0, _) => format!("{} to be removed", items(others)),
        _ => format!("{} and {}", decide(reviews), items(others)),
    })
}

/// `count` of `noun`, plural for any count but one.
fn count(count: usize, noun: &str) -> String {
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {noun}{plural}")
}

const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// `today` or `yesterday`, for a day that is one of them.
fn relative(at: Moment, now: Moment) -> Option<&'static str> {
    match now.day.checked_sub(at.day) {
        Some(0) => Some("today"),
        Some(1) => Some("yesterday"),
        _ => None,
    }
}

/// The day of `at` after "since": `today`, `yesterday`, or `Tue 9 Dec`.
fn since(at: Moment, now: Moment) -> String {
    relative(at, now).map_or_else(|| date(at), str::to_owned)
}

/// The day of `at` as an adverb: `today`, `yesterday`, or `on Tue 9 Dec`.
fn on(at: Moment, now: Moment) -> String {
    relative(at, now).map_or_else(|| format!("on {}", date(at)), str::to_owned)
}

fn date(at: Moment) -> String {
    let (_, month, day) = run_log::civil_from_days(at.day);
    let weekday = WEEKDAYS[usize::from(run_log::weekday(at.day))];
    let month = MONTHS[usize::try_from(month - 1).expect("a month index")];
    format!("{weekday} {day} {month}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    use crate::run_record::{Held, LeftBehind, Record, Run, SetupError};
    use crate::schedule::{Interval, Time};
    use crate::size::Size;

    const HOUR: u64 = 3_600;
    const DAY: u64 = 24 * HOUR;
    /// Friday 11 Dec 2026, 10:00 UTC.
    const NOW: u64 = 1_796_947_200 + 10 * HOUR;

    fn ago(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(NOW - seconds)
    }

    fn utc(at: SystemTime) -> Moment {
        Moment::new(at, 0)
    }

    fn held(count: usize) -> Vec<Held> {
        (0..count)
            .map(|index| Held::answered_no("t", format!("c{index}"), Size::UNKNOWN))
            .collect()
    }

    fn finished(run: Run, at: SystemTime, left: LeftBehind) -> Last {
        Last::Finished(Record::finished(run, at, Size::UNKNOWN, vec![left]))
    }

    const LOG: &str = "~/Library/Logs/balai/balai.log";

    fn notice_of(
        last: Option<&Last>,
        scheduled: Option<(Schedule, SystemTime)>,
        log: Option<&str>,
    ) -> Option<Notice> {
        notice_at(ago(0), last, scheduled, log)
    }

    fn notice_at(
        now: SystemTime,
        last: Option<&Last>,
        scheduled: Option<(Schedule, SystemTime)>,
        log: Option<&str>,
    ) -> Option<Notice> {
        let facts = Facts {
            last,
            scheduled,
            log,
            now,
        };
        notice(&facts, utc)
    }

    fn stopped(at: SystemTime) -> Last {
        Last::Stopped(SetupError::new(
            at,
            Run::Unattended,
            &anyhow::anyhow!("can't read the config"),
        ))
    }

    fn every(days: fn(Time) -> Schedule, hour: u8, minute: u8) -> Schedule {
        days(Time::new(hour, minute))
    }

    const MISSED: &str = "Check it in Settings.";

    fn line(last: Option<&Last>) -> Option<String> {
        notice_of(last, None, None).map(|notice| notice.text)
    }

    #[test]
    fn held_candidates_of_an_unattended_run_wait_for_clean() {
        let left = LeftBehind {
            reviews: held(2),
            held: held(3),
            ..LeftBehind::default()
        };

        assert_eq!(
            line(Some(&finished(Run::Unattended, ago(HOUR), left))).as_deref(),
            Some("2 worktrees need your decision and 3 items wait, since today.")
        );
    }

    #[test]
    fn an_interactive_record_shows_no_notice() {
        let left = LeftBehind {
            failed_steps: vec!["app: can't fetch".to_owned()],
            reviews: held(1),
            ..LeftBehind::default()
        };

        assert_eq!(
            line(Some(&finished(Run::Interactive, ago(HOUR), left))),
            None
        );
    }

    #[test]
    fn candidate_counts_take_the_shorter_forms_and_singular_for_one() {
        for (reviews, others, expected) in [
            (3, 0, "3 worktrees need your decision, since today."),
            (0, 5, "5 items wait to be removed, since today."),
            (1, 0, "1 worktree needs your decision, since today."),
            (0, 1, "1 item waits to be removed, since today."),
            (
                1,
                1,
                "1 worktree needs your decision and 1 item waits, since today.",
            ),
            (0, 0, ""),
        ] {
            let left = LeftBehind {
                reviews: held(reviews),
                held: held(others),
                ..LeftBehind::default()
            };

            let line = line(Some(&finished(Run::Unattended, ago(HOUR), left)));

            assert_eq!(line.unwrap_or_default(), expected, "{reviews} and {others}");
        }
    }

    fn waiting_since(at: SystemTime, local: impl Fn(SystemTime) -> Moment) -> String {
        let last = finished(
            Run::Unattended,
            at,
            LeftBehind {
                held: held(2),
                ..LeftBehind::default()
            },
        );
        let facts = Facts {
            last: Some(&last),
            scheduled: None,
            log: None,
            now: ago(0),
        };
        notice(&facts, local).expect("a notice").text
    }

    #[test]
    fn dates_read_today_yesterday_or_the_weekday_and_date_in_local_time() {
        for (at, expected) in [
            (ago(10 * HOUR), "today"),
            (ago(10 * HOUR + 1), "yesterday"),
            (ago(DAY + 10 * HOUR + 1), "Wed 9 Dec"),
            (ago(30 * DAY), "Wed 11 Nov"),
        ] {
            assert_eq!(
                waiting_since(at, utc),
                format!("2 items wait to be removed, since {expected}.")
            );
        }
        let an_hour_east = |at| Moment::new(at, 3_600);
        assert_eq!(
            waiting_since(ago(10 * HOUR + 1_800), an_hour_east),
            "2 items wait to be removed, since today."
        );
    }

    #[test]
    fn failed_steps_come_before_held_candidates_and_point_at_the_log_when_it_exists() {
        let left = |failed_steps: usize| LeftBehind {
            failed_steps: vec!["app: can't fetch".to_owned(); failed_steps],
            reviews: held(1),
            ..LeftBehind::default()
        };
        for (failed_steps, at, log, expected) in [
            (
                12,
                ago(2 * DAY),
                Some(LOG),
                "12 steps failed on Wed 9 Dec. Log: ~/Library/Logs/balai/balai.log",
            ),
            (1, ago(HOUR), None, "1 step failed today."),
        ] {
            let last = finished(Run::Unattended, at, left(failed_steps));

            let notice = notice_of(Some(&last), None, log).expect("a notice");

            assert_eq!(notice.text, expected);
            assert!(notice.warning);
        }
    }

    #[test]
    fn a_setup_error_comes_before_failed_steps_and_points_at_the_log_when_it_exists() {
        for (log, expected) in [
            (
                Some(LOG),
                "The automatic run yesterday stopped. Log: ~/Library/Logs/balai/balai.log",
            ),
            (None, "The automatic run yesterday stopped."),
        ] {
            let notice = notice_of(Some(&stopped(ago(DAY))), None, log).expect("a notice");

            assert_eq!(notice.text, expected);
            assert!(notice.warning);
        }
    }

    #[test]
    fn missed_runs_come_first_once_two_scheduled_runs_passed_since_the_record() {
        let left = LeftBehind {
            failed_steps: vec!["app: can't fetch".to_owned()],
            ..LeftBehind::default()
        };
        let tuesday_noon = ago(3 * DAY - 2 * HOUR - 300);
        let wednesday_noon = ago(2 * DAY - 2 * HOUR - 300);
        let noon = (every(Schedule::Weekdays, 12, 0), ago(30 * DAY));

        let missed = notice_of(
            Some(&finished(Run::Unattended, tuesday_noon, left)),
            Some(noon.clone()),
            Some(LOG),
        )
        .expect("a notice");
        let one_missed = notice_of(Some(&stopped(wednesday_noon)), Some(noon), None);

        assert_eq!(
            missed.text,
            format!("No automatic run since Tue 8 Dec. {MISSED}")
        );
        assert!(missed.warning);
        assert_eq!(
            one_missed.map(|notice| notice.text).as_deref(),
            Some("The automatic run on Wed 9 Dec stopped.")
        );
    }

    #[test]
    fn missed_runs_count_from_the_launch_agent_when_it_changed_after_the_record() {
        let last = finished(Run::Unattended, ago(7 * DAY), LeftBehind::default());

        let notice = notice_of(
            Some(&last),
            Some((every(Schedule::EveryDay, 9, 0), ago(60))),
            None,
        );

        assert_eq!(notice.map(|notice| notice.text), None);
    }

    #[test]
    fn missed_runs_count_only_the_schedules_days() {
        let monday_morning = ago(4 * DAY);
        let friday_after_noon = ago(7 * DAY - 2 * HOUR - 300);
        let last = stopped(friday_after_noon);
        let line = |days: fn(Time) -> Schedule| {
            notice_at(
                monday_morning,
                Some(&last),
                Some((every(days, 12, 0), ago(30 * DAY))),
                None,
            )
            .map(|notice| notice.text)
        };

        assert_eq!(
            line(Schedule::EveryDay),
            Some(format!("No automatic run since Fri 4 Dec. {MISSED}"))
        );
        assert_eq!(
            line(Schedule::Weekdays),
            Some("The automatic run on Fri 4 Dec stopped.".to_owned())
        );
    }

    #[test]
    fn with_no_record_missed_runs_count_from_when_the_launch_agent_changed() {
        let line = |changed| {
            notice_of(None, Some((every(Schedule::EveryDay, 9, 0), changed)), None)
                .map(|notice| notice.text)
        };

        assert_eq!(
            line(ago(DAY + HOUR + 1)),
            Some(format!("No automatic run since yesterday. {MISSED}"))
        );
        assert_eq!(line(ago(DAY + HOUR - 1)), None);
        assert_eq!(
            notice_of(None, None, Some(LOG)).map(|notice| notice.text),
            None
        );
    }

    #[test]
    fn missed_runs_count_the_runs_a_custom_schedule_made_due() {
        let mondays_and_thursdays = Schedule::Custom(vec![
            Interval::at(Some(1), 9, 0),
            Interval::at(Some(4), 17, 30),
        ]);
        let line = |changed| {
            notice_of(None, Some((mondays_and_thursdays.clone(), changed)), None)
                .map(|notice| notice.text)
        };

        assert_eq!(
            line(ago(8 * DAY)),
            Some(format!("No automatic run since Thu 3 Dec. {MISSED}"))
        );
        assert_eq!(line(ago(4 * DAY)), None);
    }

    #[test]
    fn missed_runs_count_the_runs_a_cron_schedule_made_due_on_its_day_of_month_or_week() {
        let wednesdays_and_the_10th = Schedule::cron("0 9 10 * 3").expect("a cron expression");
        let line = |changed| {
            notice_of(None, Some((wednesdays_and_the_10th.clone(), changed)), None)
                .map(|notice| notice.text)
        };

        assert_eq!(
            line(ago(3 * DAY)),
            Some(format!("No automatic run since Tue 8 Dec. {MISSED}"))
        );
        assert_eq!(line(ago(2 * DAY)), None);
    }

    #[test]
    fn an_interactive_record_shows_no_notice_even_when_runs_were_missed() {
        let last = finished(Run::Interactive, ago(10 * DAY), LeftBehind::default());

        let notice = notice_of(
            Some(&last),
            Some((every(Schedule::EveryDay, 9, 0), ago(30 * DAY))),
            None,
        );

        assert_eq!(notice.map(|notice| notice.text), None);
    }

    #[test]
    fn a_missing_launch_agent_shows_no_notice() {
        let home = tempfile::tempdir().unwrap();
        SetupError::new(
            ago(DAY),
            Run::Unattended,
            &anyhow::anyhow!("can't read the config"),
        )
        .write(home.path())
        .unwrap();

        assert_eq!(read(home.path()).map(|notice| notice.text), None);
    }

    #[test]
    fn an_unreadable_launch_agent_shows_no_notice() {
        let home = tempfile::tempdir().unwrap();
        SetupError::new(
            ago(DAY),
            Run::Unattended,
            &anyhow::anyhow!("can't read the config"),
        )
        .write(home.path())
        .unwrap();
        let launch_agent = schedule::path(home.path());
        fs::create_dir_all(launch_agent.parent().unwrap()).unwrap();
        fs::write(&launch_agent, "not a plist").unwrap();

        assert_eq!(read(home.path()).map(|notice| notice.text), None);
    }

    #[test]
    fn every_line_fits_80_columns_in_ascii() {
        let left = |failed_steps: usize| LeftBehind {
            failed_steps: vec!["app: can't fetch".to_owned(); failed_steps],
            reviews: held(999),
            held: held(9_999),
            ..LeftBehind::default()
        };
        let wednesday_30_dec = UNIX_EPOCH + Duration::from_secs(NOW + 19 * DAY);
        let a_week_before = ago(7 * DAY);
        let scheduled = Some((every(Schedule::EveryDay, 9, 0), ago(30 * DAY)));
        for (last, scheduled) in [
            (finished(Run::Unattended, a_week_before, left(0)), scheduled),
            (stopped(a_week_before), None),
            (finished(Run::Unattended, a_week_before, left(999)), None),
            (finished(Run::Unattended, a_week_before, left(0)), None),
        ] {
            let line = notice_at(wednesday_30_dec, Some(&last), scheduled, Some(LOG))
                .expect("a notice")
                .text;

            assert!(
                line.len() <= 80 && line.is_ascii(),
                "{} columns: {line}",
                line.len()
            );
        }
    }

    #[test]
    fn the_status_line_says_when_balai_last_cleaned_and_when_it_runs_on_its_own() {
        let freed = |at: SystemTime, freed: Size| {
            Last::Finished(Record::finished(Run::Interactive, at, freed, Vec::new()))
        };
        let gigabyte = Size {
            bytes: 1_200_000_000,
            is_lower_bound: false,
        };
        let cases = [
            (None, Ok(None), "never", "off"),
            (
                Some(freed(ago(HOUR), gigabyte)),
                Ok(Some(every(Schedule::Weekdays, 12, 0))),
                "today, freed 1.2 GB",
                "weekdays at 12:00",
            ),
            (
                Some(freed(ago(DAY + 10 * HOUR + 1), Size::ZERO)),
                Ok(Some(every(Schedule::EveryDay, 9, 30))),
                "Wed 9 Dec, no space freed",
                "every day at 09:30",
            ),
            (
                None,
                Ok(Some(
                    Schedule::cron("0 9,17 * * 1-5").expect("a cron expression"),
                )),
                "never",
                "cron 0 9,17 * * 1-5",
            ),
            (
                None,
                Ok(Some(Schedule::Custom(vec![Interval::at(Some(1), 9, 0)]))),
                "never",
                "custom launchd schedule",
            ),
            (
                Some(stopped(ago(DAY))),
                Err(anyhow::anyhow!("can't read")),
                "yesterday, stopped",
                "can't read",
            ),
        ];
        for (last, scheduled, last_clean, automatic) in cases {
            let status = status_of(Ok(last.as_ref()), scheduled, ago(0), utc);
            assert_eq!(
                (status.last_clean.as_str(), status.automatic.as_str()),
                (last_clean, automatic)
            );
        }
    }
}
