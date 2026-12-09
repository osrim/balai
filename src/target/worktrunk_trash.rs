use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};

use super::{Target, View};
use crate::display::{self, plural};
use crate::plan::{self, Failed, Failure, Step};
use crate::progress::{self, Phase, Progress};
use crate::prompt::{Interrupted, Launch, Prompt};
use crate::safety;
use crate::screen::Render;
use crate::size::{self, Size};
use crate::style;
use crate::term::Decision;
use crate::worktrees::Found;

/// Worktrunk stages a removed worktree here, as `<name>-<unix time>`.
const TRASH: &str = "wt/trash";
const MINIMUM_AGE: Duration = Duration::from_secs(24 * 60 * 60);
const REMOVING: &str = "Removing Worktrunk trash";

/// The entries Worktrunk staged for deletion more than 24 hours ago, in each repository.
pub struct WorktrunkTrash<'a> {
    repositories: Vec<Found>,
    home: &'a Path,
    entries: Vec<Entry>,
    /// Trash folders balai couldn't read.
    failures: Vec<Failure>,
    summary: Summary,
}

#[derive(Debug)]
struct Entry {
    /// The main worktree of the repository whose trash holds the entry.
    repo: PathBuf,
    path: PathBuf,
    size: Size,
}

#[derive(Debug, Default)]
struct Summary {
    asked: bool,
    interrupted: bool,
    removed: usize,
    kept: usize,
    freed: Size,
    failures: Vec<Failure>,
}

impl<'a> WorktrunkTrash<'a> {
    pub fn new(repositories: Vec<Found>, home: &'a Path) -> Self {
        Self {
            repositories,
            home,
            entries: Vec::new(),
            failures: Vec::new(),
            summary: Summary::default(),
        }
    }

    fn total(&self) -> Size {
        self.entries.iter().map(|entry| entry.size).sum()
    }

    fn entries_noun(n: usize) -> String {
        plural(n, "Worktrunk trash entry", "Worktrunk trash entries")
    }

    /// The repository column of each entry, which tells apart two repositories with one name.
    fn repository_names(&self) -> Vec<String> {
        let repositories: Vec<&Path> = self.entries.iter().map(|entry| &*entry.repo).collect();
        self.entries
            .iter()
            .map(|entry| {
                display::escaped(&display::repository(&entry.repo, &repositories, self.home))
            })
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

    fn remove_each(&mut self, prompt: &mut dyn Prompt) {
        prompt.start_progress(Phase::Counted {
            activity: REMOVING,
            items: self.items(),
        });
        for (index, entry) in self.entries.iter().enumerate() {
            prompt.progress().started(index);
            match remove(&entry.path, self.home) {
                Ok(()) => {
                    self.summary.removed += 1;
                    self.summary.freed = self.summary.freed + entry.size;
                }
                Err(error) => self.summary.failures.push(Failure {
                    step: Step::Path(entry.path.clone()),
                    error,
                }),
            }
            prompt.progress().finished(index);
        }
    }
}

impl Target for WorktrunkTrash<'_> {
    fn name(&self) -> &'static str {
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
    }

    fn listing(&self, view: View) -> Box<dyn Render + '_> {
        Box::new(Listing {
            trash: self,
            width: view.width,
        })
    }

    fn dry_run_work(&self) -> Vec<String> {
        if self.entries.is_empty() {
            return Vec::new();
        }
        vec![format!("remove {}", Self::entries_noun(self.entries.len()))]
    }

    fn apply(&mut self, prompt: &mut dyn Prompt, _: &mut dyn Launch) -> Result<()> {
        if self.entries.is_empty() {
            return Ok(());
        }
        self.summary.asked = true;
        self.summary.kept = self.entries.len();
        prompt.show(&"\n".to_owned());
        let question = format!(
            "Remove {} ({})?",
            Self::entries_noun(self.entries.len()),
            self.total()
        );
        match prompt.confirm(&question) {
            Ok(true) => {
                self.summary.kept = 0;
                self.remove_each(prompt);
                Ok(())
            }
            Ok(false) => Ok(()),
            Err(error) => {
                self.summary.interrupted = error.is::<Interrupted>();
                Err(error)
            }
        }
    }

    fn outcome(&self, view: View) -> Box<dyn Render + '_> {
        Box::new(Outcome {
            trash: self,
            width: view.width,
        })
    }

    fn has_failed_steps(&self) -> bool {
        !self.failures.is_empty() || !self.summary.failures.is_empty()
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

/// Removes the entry itself, never what a symlink entry points at.
fn remove(path: &Path, home: &Path) -> Result<()> {
    let path = safety::removable_entry(path, home)?;
    let metadata = fs::symlink_metadata(&path).context("can't read the entry")?;
    if metadata.is_dir() {
        fs::remove_dir_all(&path)
    } else {
        fs::remove_file(&path)
    }
    .context("can't remove the entry")
}

/// The plan's section for the trash, and the trash folders balai couldn't read.
struct Listing<'a> {
    trash: &'a WorktrunkTrash<'a>,
    width: usize,
}

impl Render for Listing<'_> {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        let trash = self.trash;
        if !trash.entries.is_empty() {
            writeln!(f)?;
            plan::write_heading(
                f,
                decision,
                self.width,
                (style::DONE_MARK, style::DONE),
                &format!(
                    "Remove {}",
                    WorktrunkTrash::entries_noun(trash.entries.len())
                ),
                &trash.total().to_string(),
            )?;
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
        if !trash.failures.is_empty() {
            writeln!(f)?;
            failed(&trash.failures, trash.home).render(f, decision)?;
        }
        Ok(())
    }
}

fn failed<'a>(failures: &'a [Failure], home: &'a Path) -> Failed<'a> {
    Failed {
        unanswered: &[],
        default_branches: &EMPTY,
        failures,
        repositories: &[],
        home,
    }
}

static EMPTY: BTreeMap<PathBuf, String> = BTreeMap::new();

/// What the run removed and kept from the trash, after the questions.
struct Outcome<'a> {
    trash: &'a WorktrunkTrash<'a>,
    width: usize,
}

impl Render for Outcome<'_> {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        let summary = &self.trash.summary;
        if !summary.asked {
            return Ok(());
        }
        writeln!(f)?;
        if summary.removed > 0 {
            let heading = decision.style(style::HEADING);
            let result = format!(
                "Removed {}. Freed {}.",
                WorktrunkTrash::entries_noun(summary.removed),
                summary.freed
            );
            for line in display::wrap_hanging(&result, self.width, 2) {
                writeln!(f, "{heading}{line}{heading:#}")?;
            }
        }
        if summary.kept > 0 {
            writeln!(f, "Kept {}.", WorktrunkTrash::entries_noun(summary.kept))?;
        }
        if summary.removed == 0 && summary.kept == 0 {
            writeln!(f, "Nothing removed.")?;
        }
        if !summary.failures.is_empty() {
            writeln!(f)?;
            failed(&summary.failures, self.trash.home).render(f, decision)?;
        }
        if summary.interrupted {
            writeln!(f, "Stopped.")?;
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
    use crate::test_support::{Launched, Reply, Script};

    const VIEW: View = View {
        width: 80,
        dry_run: false,
        verbose: false,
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
            WorktrunkTrash::new(vec![repo.clone()], &self.home)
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
        let mut script = Script::new(replies);
        let applied = trash.apply(&mut script, &mut Launched::default());
        (script, applied)
    }

    #[test]
    fn plans_the_entries_older_than_24_hours_with_their_sizes() {
        let home = Home::new();
        let repo = home.repository(&home.home.join("code"), "app");
        entry(&repo, "old-1733000000", 10_000, OLD);
        entry(&repo, "new-1733090000", 10_000, NEW);
        let mut trash = home.trash(&repo);

        trash.plan(&Silent);

        assert_eq!(names(&trash), ["old-1733000000"]);
        assert!(trash.entries[0].size.bytes >= 10_000, "{:?}", trash.entries);
        assert_eq!(trash.dry_run_work(), ["remove 1 Worktrunk trash entry"]);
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
        let mut trash = WorktrunkTrash::new(Vec::new(), &home.home);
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
            "\n+ Remove 2 Worktrunk trash entries  1.2 GB\n  \
             app    feature-x-1733000000  400.0 MB\n  \
             infra  old-1732000000        800.0 MB\n"
        );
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
            [format!("Remove 2 Worktrunk trash entries ({total})?")]
        );
        assert!(!one.exists() && !two.exists());
        assert_eq!(
            render(&*trash.outcome(VIEW)),
            format!("\nRemoved 2 Worktrunk trash entries. Freed {total}.\n")
        );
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
            "\nKept 1 Worktrunk trash entry.\n"
        );
    }

    #[test]
    fn ctrl_c_at_the_question_stops_and_removes_nothing() {
        let home = Home::new();
        let repo = home.repository(&home.home.join("code"), "app");
        let one = entry(&repo, "one-1733000000", 10_000, OLD);
        let mut trash = home.trash(&repo);
        trash.plan(&Silent);

        let (_, applied) = apply(&mut trash, vec![Reply::Interrupt]);

        assert!(applied.unwrap_err().is::<Interrupted>());
        assert!(one.exists());
        assert_eq!(
            render(&*trash.outcome(VIEW)),
            "\nKept 1 Worktrunk trash entry.\nStopped.\n"
        );
    }

    #[test]
    fn an_entry_outside_home_is_kept_as_a_failed_step() {
        let home = Home::new();
        let inside = home.repository(&home.home.join("code"), "app");
        let outside = home.repository(&home.outside, "infra");
        let kept = entry(&outside, "old-1733000000", 10_000, OLD);
        let removed = entry(&inside, "old-1733000000", 10_000, OLD);
        let mut trash = WorktrunkTrash::new(vec![inside, outside], &home.home);
        trash.plan(&Silent);

        let (_, applied) = apply(&mut trash, vec![Reply::Yes]);

        applied.unwrap();
        assert!(kept.exists());
        assert!(!removed.exists());
        assert!(trash.has_failed_steps());
        let outcome = render(&*trash.outcome(VIEW));
        assert!(
            outcome.starts_with("\nRemoved 1 Worktrunk trash entry. Freed "),
            "{outcome}"
        );
        assert!(
            outcome.ends_with(&format!(
                "\nFailed\n  x {}: refused to remove a path outside your home folder\n",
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
