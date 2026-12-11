use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use toml::value::{Datetime, Offset};

use crate::config;
use crate::run_log;
use crate::size::Size;

/// What the last run removed and left behind, `~/Library/Application Support/balai/last-run.toml`.
/// A record that lacks a field or has an unknown one doesn't parse.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub at: Datetime,
    pub run: Run,
    pub failed_steps: Vec<String>,
    pub skipped_checks: Vec<String>,
    pub freed: Size,
    pub reviews: Vec<Held>,
    pub held: Vec<Held>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Run {
    Interactive,
    Unattended,
}

/// The run record of a run a setup error stopped: the error in place of what the run did.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetupError {
    pub at: Datetime,
    pub run: Run,
    pub error: String,
}

/// The last run record: a finished run's, or a setup error's.
#[derive(Debug, PartialEq)]
pub enum Last {
    Finished(Record),
    Stopped(SetupError),
}

/// A candidate the run left for a person, with why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Held {
    pub target: String,
    /// The candidate's path, the name of the command that would run, or a container runtime's
    /// item as its runtime, kind and name.
    pub candidate: String,
    pub size: Size,
    pub reason: Reason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reason {
    AnsweredNo,
    /// An unattended run keeps every review.
    KeptUnattended,
    /// The run was unattended, and the candidate's target doesn't run unattended.
    NotUnattended,
}

/// What one target leaves in the run record.
#[derive(Debug, Default, PartialEq)]
pub struct LeftBehind {
    pub failed_steps: Vec<String>,
    pub skipped_checks: Vec<String>,
    pub reviews: Vec<Held>,
    pub held: Vec<Held>,
}

impl Held {
    pub fn answered_no(target: &str, candidate: impl Into<String>, size: Size) -> Self {
        Self {
            target: stored_target(target).to_owned(),
            candidate: candidate.into(),
            size,
            reason: Reason::AnsweredNo,
        }
    }

    pub fn path(target: &str, path: &Path, size: Size, reason: Reason) -> Self {
        Self {
            reason,
            // shortcut: a path that isn't valid UTF-8 is kept lossily, so a reader can't find it.
            ..Self::answered_no(target, path.to_string_lossy(), size)
        }
    }
}

// The record's schema names these two targets in words, and every other target by its key.
fn stored_target(key: &str) -> &str {
    match key {
        config::GIT_TMP => "git temporary files",
        config::WORKTRUNK_TRASH => "Worktrunk trash",
        key => key,
    }
}

impl LeftBehind {
    /// What a target that doesn't run unattended leaves: every candidate it planned, held.
    pub fn not_unattended(self) -> Self {
        let not_unattended = |held: Vec<Held>| {
            held.into_iter()
                .map(|held| Held {
                    reason: Reason::NotUnattended,
                    ..held
                })
                .collect()
        };
        Self {
            reviews: not_unattended(self.reviews),
            held: not_unattended(self.held),
            ..Self::default()
        }
    }
}

impl Record {
    pub fn finished(run: Run, at: SystemTime, freed: Size, targets: Vec<LeftBehind>) -> Self {
        let mut record = Self {
            at: toml_time(at),
            run,
            failed_steps: Vec::new(),
            skipped_checks: Vec::new(),
            freed,
            reviews: Vec::new(),
            held: Vec::new(),
        };
        for target in targets {
            record.failed_steps.extend(target.failed_steps);
            record.skipped_checks.extend(target.skipped_checks);
            record.reviews.extend(target.reviews);
            record.held.extend(target.held);
        }
        record
    }

    pub fn write(&self, home: &Path) -> io::Result<()> {
        replace(home, self)
    }
}

impl SetupError {
    pub fn new(at: SystemTime, run: Run, error: &anyhow::Error) -> Self {
        Self {
            at: toml_time(at),
            run,
            error: error.to_string(),
        }
    }

    pub fn write(&self, home: &Path) -> io::Result<()> {
        replace(home, self)
    }
}

impl Last {
    /// The last record; `None` when there is none, an error when it can't be read.
    pub fn read(home: &Path) -> anyhow::Result<Option<Self>> {
        let text = match fs::read_to_string(path(home)) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let last = match toml::from_str(&text) {
            Ok(record) => Self::Finished(record),
            Err(_) => Self::Stopped(toml::from_str(&text)?),
        };
        Ok(Some(last))
    }

    /// When the run happened; `None` for a time that isn't a full UTC date and time.
    pub fn at(&self) -> Option<SystemTime> {
        let at = match self {
            Self::Finished(record) => &record.at,
            Self::Stopped(error) => &error.at,
        };
        let (Some(date), Some(time), Some(Offset::Z)) = (at.date, at.time, at.offset) else {
            return None;
        };
        let days = run_log::days_from_civil(date.year.into(), date.month.into(), date.day.into())?;
        let seconds = u64::from(time.hour) * 3600 + u64::from(time.minute) * 60;
        Some(UNIX_EPOCH + Duration::from_secs(days * 86_400 + seconds + u64::from(time.second?)))
    }

    pub fn run(&self) -> Run {
        match self {
            Self::Finished(record) => record.run,
            Self::Stopped(error) => error.run,
        }
    }
}

fn toml_time(at: SystemTime) -> Datetime {
    run_log::utc_time(at)
        .parse()
        .expect("a UTC time is a TOML datetime")
}

/// Replaces the last record through a temporary file, so a reader never sees half of one.
fn replace(home: &Path, record: &impl Serialize) -> io::Result<()> {
    let path = path(home);
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let text = toml::to_string(record).map_err(io::Error::other)?;
    let written = path.with_extension("toml.tmp");
    fs::write(&written, text)?;
    fs::rename(&written, &path)
}

pub fn path(home: &Path) -> PathBuf {
    home.join("Library/Application Support/balai/last-run.toml")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> Record {
        let size = Size {
            bytes: 2_000,
            is_lower_bound: false,
        };
        let worktrees = LeftBehind {
            failed_steps: vec!["app: can't fetch".to_owned()],
            skipped_checks: vec!["pull requests: can't find gh".to_owned()],
            reviews: vec![Held::path(
                "worktrees",
                Path::new("/w/app-work"),
                size,
                Reason::AnsweredNo,
            )],
            held: Vec::new(),
        };
        let trash = LeftBehind {
            held: vec![Held::path(
                "Worktrunk trash",
                Path::new("/t/old"),
                size,
                Reason::AnsweredNo,
            )],
            ..LeftBehind::default()
        };
        Record::finished(
            Run::Interactive,
            UNIX_EPOCH + Duration::from_secs(1_796_941_713),
            Size::UNKNOWN,
            vec![worktrees, trash],
        )
    }

    #[test]
    fn a_held_candidate_keeps_the_words_the_record_stores_for_its_target() {
        let stored = |target| {
            Held::path(
                target,
                Path::new("/t/old"),
                Size::UNKNOWN,
                Reason::AnsweredNo,
            )
            .target
        };

        assert_eq!(stored("git-tmp"), "git temporary files");
        assert_eq!(stored("worktrunk-trash"), "Worktrunk trash");
        assert_eq!(stored("codex-tmp"), "codex-tmp");
    }

    #[test]
    fn a_written_record_reads_back_whole() {
        let home = tempfile::tempdir().unwrap();

        record().write(home.path()).unwrap();

        let text = fs::read_to_string(path(home.path())).unwrap();
        assert_eq!(toml::from_str::<Record>(&text).unwrap(), record(), "{text}");
        assert!(
            text.starts_with("at = 2026-12-10T22:28:33Z\nrun = \"interactive\"\n"),
            "{text}"
        );
    }

    #[test]
    fn the_last_record_reads_back_as_a_finished_run_a_setup_error_or_nothing() {
        let home = tempfile::tempdir().unwrap();
        assert!(matches!(Last::read(home.path()), Ok(None)));

        record().write(home.path()).unwrap();
        assert_eq!(
            Last::read(home.path()).unwrap(),
            Some(Last::Finished(record()))
        );

        let at = UNIX_EPOCH + Duration::from_secs(1_796_941_713);
        let error = SetupError::new(at, Run::Unattended, &anyhow::anyhow!("no config"));
        error.write(home.path()).unwrap();
        let last = Last::read(home.path()).unwrap().unwrap();
        assert_eq!(last.at(), Some(at));
        assert_eq!(last, Last::Stopped(error));

        fs::write(path(home.path()), "at = 2026-12-10T22:28:33Z\n").unwrap();
        assert!(Last::read(home.path()).is_err());
    }

    #[test]
    fn a_record_that_lacks_a_field_or_has_an_unknown_one_is_unreadable() {
        let text = toml::to_string(&record()).unwrap();
        let lacking = text.replace("run = \"interactive\"\n", "");
        let unknown = format!("version = 2\n{text}");

        assert!(toml::from_str::<Record>(&lacking).is_err(), "{lacking}");
        assert!(toml::from_str::<Record>(&unknown).is_err(), "{unknown}");
    }

    #[test]
    fn a_write_replaces_the_last_record_and_leaves_no_temporary_file() {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir_all(path(home.path()).parent().unwrap()).unwrap();
        fs::write(path(home.path()), "an earlier record\n").unwrap();

        record().write(home.path()).unwrap();

        let folder = fs::read_dir(path(home.path()).parent().unwrap()).unwrap();
        let names: Vec<_> = folder.map(|entry| entry.unwrap().file_name()).collect();
        assert_eq!(names, ["last-run.toml"]);
        let text = fs::read_to_string(path(home.path())).unwrap();
        assert!(toml::from_str::<Record>(&text).is_ok(), "{text}");
    }
}
