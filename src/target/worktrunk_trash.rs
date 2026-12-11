use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};

use super::entries::{self, Batch, Noun, Removal};
use super::{Detail, Target, View};
use crate::display;
use crate::plan::{self, FailedSection, Failure, Plan, SkippedCheck, Step};
use crate::progress::{self, End, Phase, Progress};
use crate::prompt::{Applying, Launch, Prompt};
use crate::run_record::LeftBehind;
use crate::screen::Render;
use crate::size::{self, Size};
use crate::style;
use crate::term::Decision;
use crate::worktrees::Found;

/// Worktrunk stages a removed worktree here, as `<name>-<unix time>`.
const TRASH: &str = "wt/trash";
const MINIMUM_AGE: Duration = Duration::from_secs(24 * 60 * 60);
const REMOVING: &str = "Removing worktrees in Worktrunk's trash";

/// The entries Worktrunk staged for deletion more than 24 hours ago, in each repository.
pub struct WorktrunkTrash<'a> {
    repositories: Vec<Found>,
    home: &'a Path,
    /// The config file, which the hint of a skipped scan folder names.
    config: &'a Path,
    entries: Vec<Entry>,
    /// The checks finding the repositories skipped.
    skipped_checks: Vec<SkippedCheck>,
    /// Trash folders balai couldn't read, after the failures to find the repositories.
    failures: Vec<Failure>,
    noun: Noun,
    removal: Removal,
}

#[derive(Debug)]
struct Entry {
    /// The main worktree of the repository whose trash holds the entry.
    repo: PathBuf,
    path: PathBuf,
    size: Size,
}

impl<'a> WorktrunkTrash<'a> {
    /// `unreported_discovery` is what finding the repositories added to the plan, when no other
    /// target reports it.
    pub fn new(
        repositories: Vec<Found>,
        unreported_discovery: Plan,
        home: &'a Path,
        config: &'a Path,
    ) -> Self {
        Self {
            repositories,
            home,
            config,
            entries: Vec::new(),
            skipped_checks: unreported_discovery.skipped_checks,
            failures: unreported_discovery.failures,
            noun: Noun::of("worktrunk-trash"),
            removal: Removal::default(),
        }
    }

    fn total(&self) -> Size {
        self.entries.iter().map(|entry| entry.size).sum()
    }

    /// The repository column of each entry, which tells apart two repositories with one name.
    fn repository_names(&self) -> Vec<String> {
        let repositories: Vec<&Path> = self.entries.iter().map(|entry| &*entry.repo).collect();
        self.entries
            .iter()
            .map(|entry| display::repository(&entry.repo, &repositories, self.home))
            .collect()
    }

    /// How the live line names each entry: its repository and its name.
    fn items(&self) -> Vec<String> {
        self.repository_names()
            .into_iter()
            .zip(&self.entries)
            .map(|(repository, entry)| format!("{repository} {}", Self::entry_name(entry)))
            .collect()
    }

    fn entry_name(entry: &Entry) -> String {
        let name = entry.path.file_name().unwrap_or(entry.path.as_os_str());
        display::escaped(&name.to_string_lossy())
    }
}

impl Target for WorktrunkTrash<'_> {
    fn name(&self) -> &str {
        "Worktrunk trash"
    }

    fn in_repositories(&self) -> bool {
        true
    }

    fn plan(&mut self, progress: &dyn Progress) {
        let cutoff = SystemTime::now()
            .checked_sub(MINIMUM_AGE)
            .unwrap_or(UNIX_EPOCH);
        for repo in &self.repositories {
            let trash = repo.common_dir.join(TRASH);
            match entries_staged_before(&trash, cutoff) {
                Ok(paths) => self.entries.extend(paths.into_iter().map(|path| Entry {
                    repo: repo.main.clone(),
                    path,
                    size: Size::ZERO,
                })),
                Err(error) => self.failures.push(Failure {
                    step: Step::Path(trash),
                    error,
                }),
            }
        }
        if self.entries.is_empty() {
            return;
        }
        progress.phase(Phase::Counted {
            activity: progress::MEASURING,
            items: self.items(),
        });
        let paths: Vec<&Path> = self.entries.iter().map(|entry| &*entry.path).collect();
        let sizes = size::measure_each(&paths, |item| progress.finished(item));
        for (entry, size) in self.entries.iter_mut().zip(sizes) {
            entry.size = size;
        }
        let measured = self.noun.count(self.entries.len());
        progress.end(End::Done(format!("Measured {measured} · {}", self.total())));
    }

    fn listing(&self, view: View) -> Box<dyn Render + '_> {
        Box::new(Listing {
            trash: self,
            width: view.width,
            dry_run: view.dry_run,
            lists_items: view.detail != Detail::Short,
        })
    }

    fn dry_run_work(&self) -> Vec<String> {
        if self.entries.is_empty() {
            return Vec::new();
        }
        vec![format!("remove {}", self.noun.count(self.entries.len()))]
    }

    fn questions(&self) -> usize {
        usize::from(!self.entries.is_empty())
    }

    fn ask(&mut self, prompt: &mut dyn Prompt, _: &mut dyn Launch) -> Result<()> {
        let entries = self.entries.iter().map(|entry| &*entry.path);
        self.removal.ask(prompt, &self.noun, entries, self.total())
    }

    fn apply(&mut self, applying: &mut dyn Applying) {
        let batch = Batch {
            entries: self
                .entries
                .iter()
                .map(|entry| (&*entry.path, entry.size))
                .collect(),
            noun: &self.noun,
            activity: REMOVING,
            items: self.items(),
            home: self.home,
            tmp: None,
            recheck: &|_| Ok(true),
        };
        self.removal.apply(applying, batch);
    }

    fn outcome(&self, view: View) -> Box<dyn Render + '_> {
        let plan_failures = if view.plan_view {
            &self.failures[..]
        } else {
            &[]
        };
        Box::new(self.removal.outcome(
            &self.noun,
            plan_failures,
            self.home,
            (view.width, view.detail == Detail::Verbose),
        ))
    }

    fn failures_before_removal(&self) -> Box<dyn Render + '_> {
        Box::new(FailedSection(entries::failed(
            &self.failures,
            &[],
            self.home,
        )))
    }

    fn planned_size(&self) -> Option<Size> {
        (!self.entries.is_empty()).then(|| self.total())
    }

    fn freed(&self) -> Option<Size> {
        self.removal.freed()
    }

    fn has_failed_steps(&self) -> bool {
        !self.failures.is_empty() || self.removal.has_failed_steps()
    }

    fn left_behind(&self) -> LeftBehind {
        let mut left = self.removal.left_behind(
            self.name(),
            &self.failures,
            self.home,
            self.entries.iter().map(|entry| (&*entry.path, entry.size)),
        );
        left.skipped_checks = self
            .skipped_checks
            .iter()
            .map(|check| check.cause(self.home))
            .collect();
        left
    }
}

/// The entries Worktrunk staged in `trash` before `cutoff` and that haven't changed since,
/// sorted; none when there is no trash.
fn entries_staged_before(trash: &Path, cutoff: SystemTime) -> Result<Vec<PathBuf>> {
    let read = || -> std::io::Result<Vec<PathBuf>> {
        let listed = match fs::read_dir(trash) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            listed => listed?,
        };
        let mut old = Vec::new();
        for entry in listed {
            let entry = entry?;
            if staging_time(&entry.file_name()).is_none_or(|staged| staged >= cutoff) {
                continue;
            }
            let modified = match entry.metadata() {
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                metadata => metadata?.modified()?,
            };
            if modified < cutoff {
                old.push(entry.path());
            }
        }
        old.sort();
        Ok(old)
    };
    read().context("can't read the Worktrunk trash")
}

/// When Worktrunk staged an entry, from its `<name>-<unix time>` name; none for an entry it
/// didn't stage.
fn staging_time(name: &OsStr) -> Option<SystemTime> {
    let (_, seconds) = name.to_str()?.rsplit_once('-')?;
    UNIX_EPOCH.checked_add(Duration::from_secs(seconds.parse().ok()?))
}

/// The plan's section for the trash, and the trash folders balai couldn't read.
struct Listing<'a> {
    trash: &'a WorktrunkTrash<'a>,
    width: usize,
    dry_run: bool,
    /// Lists each item under its heading.
    lists_items: bool,
}

impl Render for Listing<'_> {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        let trash = self.trash;
        if !trash.entries.is_empty() {
            writeln!(f)?;
            plan::write_action(
                f,
                decision,
                (self.width, self.dry_run),
                &format!("Remove {}", trash.noun.count(trash.entries.len())),
                &trash.total().to_string(),
            )?;
        }
        if !trash.entries.is_empty() && self.lists_items {
            let repositories = trash.repository_names();
            let names: Vec<String> = trash
                .entries
                .iter()
                .map(WorktrunkTrash::entry_name)
                .collect();
            let sizes: Vec<String> = trash
                .entries
                .iter()
                .map(|entry| entry.size.to_string())
                .collect();
            let widest = |column: &[String]| {
                column
                    .iter()
                    .map(|cell| cell.chars().count())
                    .max()
                    .unwrap_or(0)
            };
            let (repository_width, name_width, size_width) =
                (widest(&repositories), widest(&names), widest(&sizes));
            let repo_style = decision.style(style::REPO);
            for ((repository, name), size) in repositories.iter().zip(&names).zip(&sizes) {
                writeln!(
                    f,
                    "  {repo_style}{repository:<repository_width$}{repo_style:#}  \
{name:<name_width$}  {size:>size_width$}"
                )?;
            }
        }
        if !trash.skipped_checks.is_empty() {
            writeln!(f)?;
            plan::write_skipped_checks(
                f,
                decision,
                &trash.skipped_checks,
                trash.home,
                trash.config,
            )?;
        }
        if !trash.failures.is_empty() {
            writeln!(f)?;
            entries::failed(&trash.failures, &[], trash.home).render(f, decision)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::os::unix::fs::symlink;

    use super::*;
    use crate::progress::Silent;
    use crate::screen::Styled;
    use crate::test_support::{Recorder, Reply, Script, answer_then_apply};

    const CONFIG: &str = "/config.toml";

    const VIEW: View = View {
        width: 80,
        dry_run: false,
        detail: Detail::Items,
        plan_view: false,
    };

    struct Home {
        _dir: tempfile::TempDir,
        home: PathBuf,
        outside: PathBuf,
    }

    impl Home {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let home = root.join("home");
            let outside = root.join("outside");
            fs::create_dir_all(&home).unwrap();
            fs::create_dir_all(&outside).unwrap();
            Self {
                _dir: dir,
                home,
                outside,
            }
        }

        /// A repository under `parent` with a checkout's `.git` folder.
        fn repository(&self, parent: &Path, name: &str) -> Found {
            let main = parent.join(name);
            let common_dir = main.join(".git");
            fs::create_dir_all(&common_dir).unwrap();
            Found { main, common_dir }
        }

        fn trash(&self, repo: &Found) -> WorktrunkTrash<'_> {
            WorktrunkTrash::new(
                vec![repo.clone()],
                Plan::default(),
                &self.home,
                Path::new(CONFIG),
            )
        }
    }

    /// A trash entry holding a file of `bytes`, last changed `age` ago.
    fn entry(repo: &Found, name: &str, bytes: usize, age: Duration) -> PathBuf {
        let path = repo.common_dir.join(TRASH).join(name);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("file"), vec![b'x'; bytes]).unwrap();
        File::open(&path)
            .unwrap()
            .set_modified(SystemTime::now() - age)
            .unwrap();
        path
    }

    const OLD: Duration = Duration::from_secs(25 * 60 * 60);
    const NEW: Duration = Duration::from_secs(23 * 60 * 60);

    fn names(trash: &WorktrunkTrash) -> Vec<String> {
        trash
            .entries
            .iter()
            .map(WorktrunkTrash::entry_name)
            .collect()
    }

    fn render(value: &dyn Render) -> String {
        Styled::new(value, Decision::PLAIN).to_string()
    }

    fn apply(trash: &mut WorktrunkTrash, replies: Vec<Reply>) -> (Script, Result<()>) {
        answer_then_apply(trash, replies)
    }

    #[test]
    fn plans_the_entries_older_than_24_hours_with_their_sizes() {
        let home = Home::new();
        let repo = home.repository(&home.home.join("code"), "app");
        entry(&repo, "old-1733000000", 10_000, OLD);
        entry(&repo, "new-1733090000", 10_000, NEW);
        let mut trash = home.trash(&repo);
        let recorder = Recorder::default();

        trash.plan(&recorder);

        assert_eq!(names(&trash), ["old-1733000000"]);
        assert!(trash.entries[0].size.bytes >= 10_000, "{:?}", trash.entries);
        assert_eq!(
            recorder.events().last(),
            Some(&format!(
                r#"Done("Measured 1 worktree in Worktrunk's trash · {}")"#,
                trash.total()
            ))
        );
        assert_eq!(
            trash.dry_run_work(),
            ["remove 1 worktree in Worktrunk's trash"]
        );
    }

    #[test]
    fn an_old_folder_staged_within_24_hours_waits() {
        let home = Home::new();
        let repo = home.repository(&home.home.join("code"), "app");
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let staged_now = format!("idle-{}", now.as_secs());
        entry(&repo, &staged_now, 10_000, OLD);
        let mut trash = home.trash(&repo);

        trash.plan(&Silent);

        assert!(trash.entries.is_empty(), "{:?}", trash.entries);
    }

    #[test]
    fn leaves_entries_worktrunk_did_not_stage_alone() {
        let home = Home::new();
        let repo = home.repository(&home.home.join("code"), "app");
        entry(&repo, "manual-backup", 10_000, OLD);
        entry(&repo, "1733000000", 10_000, OLD);
        let mut trash = home.trash(&repo);

        trash.plan(&Silent);

        assert!(trash.entries.is_empty(), "{:?}", trash.entries);
    }

    #[test]
    fn a_repository_without_trash_adds_nothing_and_asks_nothing() {
        let home = Home::new();
        let repo = home.repository(&home.home.join("code"), "app");
        let mut trash = home.trash(&repo);

        trash.plan(&Silent);
        let (script, applied) = apply(&mut trash, Vec::new());

        applied.unwrap();
        assert!(script.questions.is_empty());
        assert_eq!(render(&*trash.listing(VIEW)), "");
        assert!(trash.dry_run_work().is_empty());
        assert_eq!(render(&*trash.outcome(VIEW)), "");
        assert!(!trash.has_failed_steps());
    }

    #[test]
    fn the_plan_lists_each_entry_with_its_size_under_a_heading_with_the_total() {
        let home = Home::new();
        let mut trash =
            WorktrunkTrash::new(Vec::new(), Plan::default(), &home.home, Path::new(CONFIG));
        trash.entries = [
            ("app", "feature-x-1733000000", 400_000_000),
            ("infra", "old-1732000000", 800_000_000),
        ]
        .into_iter()
        .map(|(repo, name, bytes)| Entry {
            repo: home.home.join("code").join(repo),
            path: home
                .home
                .join("code")
                .join(repo)
                .join(".git/wt/trash")
                .join(name),
            size: Size {
                bytes,
                is_lower_bound: false,
            },
        })
        .collect();

        assert_eq!(
            render(&*trash.listing(VIEW)),
            "\n+ Remove 2 worktrees in Worktrunk's trash  1.2 GB\n  \
             app    feature-x-1733000000  400.0 MB\n  \
             infra  old-1732000000        800.0 MB\n"
        );
        assert_eq!(trash.planned_size(), Some(trash.total()));
    }

    #[test]
    fn asks_once_and_removes_every_entry_on_yes() {
        let home = Home::new();
        let repo = home.repository(&home.home.join("code"), "app");
        let one = entry(&repo, "one-1733000000", 10_000, OLD);
        let two = entry(&repo, "two-1733000000", 10_000, OLD);
        let mut trash = home.trash(&repo);
        trash.plan(&Silent);
        let total = trash.total();

        let (script, applied) = apply(&mut trash, vec![Reply::Yes]);

        applied.unwrap();
        assert_eq!(
            script.questions,
            [format!(
                "Remove 2 worktrees in Worktrunk's trash ({total})?"
            )]
        );
        assert!(!one.exists() && !two.exists());
        assert_eq!(
            render(&*trash.outcome(VIEW)),
            format!("\nRemoved 2 worktrees in Worktrunk's trash. Freed {total}.\n")
        );
        assert_eq!(trash.freed(), Some(total));
        assert!(!trash.has_failed_steps());
    }

    #[test]
    fn no_keeps_every_entry() {
        let home = Home::new();
        let repo = home.repository(&home.home.join("code"), "app");
        let one = entry(&repo, "one-1733000000", 10_000, OLD);
        let mut trash = home.trash(&repo);
        trash.plan(&Silent);

        let (_, applied) = apply(&mut trash, vec![Reply::No]);

        applied.unwrap();
        assert!(one.exists());
        assert_eq!(
            render(&*trash.outcome(VIEW)),
            "\nKept 1 worktree in Worktrunk's trash.\n"
        );
        assert_eq!(trash.freed(), None);
    }

    #[test]
    fn an_entry_outside_home_is_kept_as_a_failed_step() {
        let home = Home::new();
        let inside = home.repository(&home.home.join("code"), "app");
        let outside = home.repository(&home.outside, "infra");
        let kept = entry(&outside, "old-1733000000", 10_000, OLD);
        let removed = entry(&inside, "old-1733000000", 10_000, OLD);
        let mut trash = WorktrunkTrash::new(
            vec![inside, outside],
            Plan::default(),
            &home.home,
            Path::new(CONFIG),
        );
        trash.plan(&Silent);

        let (_, applied) = apply(&mut trash, vec![Reply::Yes]);

        applied.unwrap();
        assert!(kept.exists());
        assert!(!removed.exists());
        assert!(trash.has_failed_steps());
        let outcome = render(&*trash.outcome(VIEW));
        assert!(
            outcome.starts_with("\nRemoved 1 worktree in Worktrunk's trash. Freed "),
            "{outcome}"
        );
        assert!(
            outcome.ends_with(&format!(
                "\nFailed\n  x {}: won't remove a path outside your home folder\n",
                kept.display()
            )),
            "{outcome}"
        );
    }

    #[test]
    fn a_symlink_entry_goes_and_its_target_stays() {
        let home = Home::new();
        let repo = home.repository(&home.home.join("code"), "app");
        let target = home.home.join("keep");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("file"), "keep").unwrap();
        let link = repo.common_dir.join(TRASH).join("link-1733000000");
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        symlink(&target, &link).unwrap();
        let mut trash = home.trash(&repo);
        trash.entries.push(Entry {
            repo: repo.main.clone(),
            path: link.clone(),
            size: Size::ZERO,
        });

        let (_, applied) = apply(&mut trash, vec![Reply::Yes]);

        applied.unwrap();
        assert!(fs::symlink_metadata(&link).is_err());
        assert!(target.join("file").exists());
    }

    #[test]
    fn a_trash_folder_balai_cannot_read_is_a_failed_step() {
        let home = Home::new();
        let repo = home.repository(&home.home.join("code"), "app");
        fs::create_dir_all(repo.common_dir.join("wt")).unwrap();
        fs::write(repo.common_dir.join(TRASH), "not a folder").unwrap();
        let mut trash = home.trash(&repo);

        trash.plan(&Silent);

        assert!(trash.has_failed_steps());
        let listing = render(&*trash.listing(VIEW));
        assert!(
            listing.starts_with(
                "\nFailed\n  x ~/code/app/.git/wt/trash: can't read the Worktrunk trash: "
            ),
            "{listing}"
        );
    }
}
