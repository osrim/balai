use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};

use super::entries::{self, Batch, Noun, Removal};
use super::paths::unchanged_since;
use super::{Detail, Heading, Section, Target, View};
use crate::config;
use crate::display::{self, plural};
use crate::plan::{self, Failed, Failure, Plan, SkippedCheck, Step};
use crate::pool;
use crate::progress::{self, End, Phase, Progress};
use crate::prompt::{Applying, Launch, Prompt};
use crate::run_record::LeftBehind;
use crate::safety;
use crate::screen::Render;
use crate::size::{self, Size};
use crate::style;
use crate::term::Decision;
use crate::worktrees::Found;

/// git's own grace period before `git prune` removes a temporary file.
const MINIMUM_AGE: Duration = Duration::from_secs(14 * 24 * 60 * 60);
const REMOVING: &str = "Removing leftover git fetch files";

/// The temporary files a fetch that stopped halfway left in each repository's objects, once
/// they are 14 days old.
pub struct GitTmp<'a> {
    repositories: Vec<Found>,
    home: &'a Path,
    /// The config file, which the hint of a skipped scan folder names.
    config: &'a Path,
    /// A file is old when nothing in it changed since this time, fixed before the plan.
    cutoff: SystemTime,
    files: Vec<TmpFile>,
    /// The checks finding the repositories skipped.
    skipped_checks: Vec<SkippedCheck>,
    /// The failures to find the repositories, object folders balai couldn't read, and old
    /// files the `$HOME` guard refuses.
    failures: Vec<Failure>,
    noun: Noun,
    removal: Removal,
}

#[derive(Debug)]
struct TmpFile {
    /// The main worktree of the repository whose objects hold the file.
    repo: PathBuf,
    path: PathBuf,
    size: Size,
}

impl<'a> GitTmp<'a> {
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
            cutoff: SystemTime::now()
                .checked_sub(MINIMUM_AGE)
                .unwrap_or(UNIX_EPOCH),
            files: Vec::new(),
            skipped_checks: unreported_discovery.skipped_checks,
            failures: unreported_discovery.failures,
            noun: Noun::of("git-tmp"),
            removal: Removal::default(),
        }
    }

    fn total(&self) -> Size {
        self.files.iter().map(|file| file.size).sum()
    }

    /// How the live line names each file: its repository and its name.
    fn items(&self) -> Vec<String> {
        self.files
            .iter()
            .map(|file| {
                let name = file.path.file_name().unwrap_or(file.path.as_os_str());
                format!(
                    "{} {}",
                    display::folder_name(&file.repo),
                    display::escaped(&name.to_string_lossy())
                )
            })
            .collect()
    }

    /// Each repository with files, in plan order, with their count and size.
    fn per_repository(&self) -> Vec<(&Path, usize, Size)> {
        let mut rows: Vec<(&Path, usize, Size)> = Vec::new();
        for file in &self.files {
            match rows.last_mut() {
                Some((repo, count, size)) if *repo == file.repo => {
                    *count += 1;
                    *size = *size + file.size;
                }
                _ => rows.push((&file.repo, 1, file.size)),
            }
        }
        rows
    }
}

impl Target for GitTmp<'_> {
    fn name(&self) -> &str {
        config::GIT_TMP
    }

    fn in_repositories(&self) -> bool {
        true
    }

    fn plan(&mut self, progress: &dyn Progress) {
        let cutoff = self.cutoff;
        let home = safety::Home::resolve(self.home);
        let scanned = pool::each(self.repositories.iter().collect(), |repo: &Found| {
            let objects = repo.common_dir.join("objects");
            let (mut paths, mut files, mut failures) = (Vec::new(), Vec::new(), Vec::new());
            for (folder, prefix) in temporary_folders(&objects) {
                match temporary_files(&folder, prefix) {
                    Ok(found) => paths.extend(found),
                    Err(error) => failures.push(Failure {
                        step: Step::Path(folder),
                        error,
                    }),
                }
            }
            paths.sort();
            for path in paths {
                if !unchanged_since(&path, cutoff) {
                    continue;
                }
                match safety::removable_entry(&path, &home, None) {
                    Ok(_) => files.push(TmpFile {
                        repo: repo.main.clone(),
                        path,
                        size: Size::ZERO,
                    }),
                    Err(error) => failures.push(Failure {
                        step: Step::Path(path),
                        error,
                    }),
                }
            }
            (files, failures)
        });
        for (files, failures) in scanned {
            self.files.extend(files);
            self.failures.extend(failures);
        }
        if self.files.is_empty() {
            return;
        }
        progress.phase(Phase::Counted {
            activity: progress::MEASURING,
            items: self.items(),
        });
        let paths: Vec<&Path> = self.files.iter().map(|file| &*file.path).collect();
        let sizes = size::measure_each(&paths, |item| progress.finished(item));
        for (file, size) in self.files.iter_mut().zip(sizes) {
            file.size = size;
        }
        let measured = self.noun.count(self.files.len());
        progress.end(End::Done(format!("Measured {measured} · {}", self.total())));
    }

    fn sections(&self, view: View) -> Vec<Section<'_>> {
        let mut sections = Vec::new();
        if !self.files.is_empty() {
            let lists_items = view.detail != Detail::Short;
            sections.push(Section::new(
                self.noun.removal(self.files.len(), self.total()),
                move |f, decision| match lists_items {
                    true => self.write_repositories(f, decision),
                    false => Ok(()),
                },
            ));
        }
        if !self.skipped_checks.is_empty() {
            sections.push(Section::new(Heading::Skipped, |f, decision| {
                plan::write_skipped_checks(
                    f,
                    decision,
                    &self.skipped_checks,
                    self.home,
                    self.config,
                )
            }));
        }
        sections.extend(entries::failed_section(&self.failures, self.home));
        sections
    }

    fn ask(&mut self, prompt: &mut dyn Prompt, _: &mut dyn Launch) -> Result<()> {
        let entries = self.files.iter().map(|entry| &*entry.path);
        self.removal.ask(prompt, &self.noun, entries, self.total())
    }

    fn apply(&mut self, applying: &mut dyn Applying) {
        let cutoff = self.cutoff;
        let batch = Batch {
            entries: self
                .files
                .iter()
                .map(|file| (&*file.path, file.size))
                .collect(),
            noun: &self.noun,
            activity: REMOVING,
            items: self.items(),
            home: self.home,
            tmp: None,
            recheck: &|path| Ok(unchanged_since(path, cutoff)),
        };
        self.removal.apply(applying, batch);
    }

    fn result(&self, view: View) -> Box<dyn Render + '_> {
        Box::new(
            self.removal
                .outcome(self.home, (view.width, view.detail == Detail::Verbose)),
        )
    }

    fn failed(&self) -> Failed<'_> {
        self.removal.failed(&self.failures, self.home)
    }

    fn planned_size(&self) -> Option<Size> {
        (!self.files.is_empty()).then(|| self.total())
    }

    fn freed(&self) -> Option<Size> {
        self.removal.freed()
    }

    fn left_behind(&self) -> LeftBehind {
        let mut left = self.removal.left_behind(
            self.name(),
            self.failed().steps(),
            self.files.iter().map(|file| (&*file.path, file.size)),
        );
        left.skipped_checks = self
            .skipped_checks
            .iter()
            .map(|check| check.cause(self.home))
            .collect();
        left
    }
}

/// The folders where `git prune` looks for temporary files, with the prefix of their names:
/// `objects/tmp_*`, `objects/pack/tmp_*` and `objects/<xx>/tmp_obj_*`.
fn temporary_folders(objects: &Path) -> Vec<(PathBuf, &'static [u8])> {
    let mut folders = vec![
        (objects.to_owned(), &b"tmp_"[..]),
        (objects.join("pack"), &b"tmp_"[..]),
    ];
    if let Ok(listed) = fs::read_dir(objects) {
        let mut loose: Vec<PathBuf> = listed
            .filter_map(|entry| entry.ok())
            .filter(|entry| is_loose_object_folder(entry.file_name().as_bytes()))
            .map(|entry| entry.path())
            .collect();
        loose.sort();
        folders.extend(loose.into_iter().map(|folder| (folder, &b"tmp_obj_"[..])));
    }
    folders
}

fn is_loose_object_folder(name: &[u8]) -> bool {
    name.len() == 2 && name.iter().all(u8::is_ascii_hexdigit)
}

/// The entries of `folder` whose names start with `prefix`; none when there is no folder.
fn temporary_files(folder: &Path, prefix: &[u8]) -> Result<Vec<PathBuf>> {
    let read = || -> std::io::Result<Vec<PathBuf>> {
        let listed = match fs::read_dir(folder) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            listed => listed?,
        };
        let mut found = Vec::new();
        for entry in listed {
            let entry = entry?;
            if entry.file_name().as_bytes().starts_with(prefix) {
                found.push(entry.path());
            }
        }
        Ok(found)
    };
    read().context("can't read the folder")
}

impl GitTmp<'_> {
    /// One row per repository: its files and their size.
    fn write_repositories(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        let rows = self.per_repository();
        let repositories: Vec<&Path> = rows.iter().map(|(repo, _, _)| *repo).collect();
        let cells: Vec<(String, String, String)> = rows
            .iter()
            .map(|(repo, count, size)| {
                (
                    display::repository(repo, &repositories, self.home),
                    plural(*count, "file", "files"),
                    size.to_string(),
                )
            })
            .collect();
        let widest = |cell: fn(&(String, String, String)) -> &String| {
            cells
                .iter()
                .map(|row| cell(row).chars().count())
                .max()
                .unwrap_or(0)
        };
        let repository_width = widest(|row| &row.0);
        let count_width = widest(|row| &row.1);
        let size_width = widest(|row| &row.2);
        let repo_style = decision.style(style::REPO);
        for (repository, count, size) in &cells {
            writeln!(
                f,
                "  {repo_style}{repository:<repository_width$}{repo_style:#}  \
{count:<count_width$}  {size:>size_width$}"
            )?;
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
    use crate::prompt::Interrupted;
    use crate::screen::Styled;
    use crate::test_support::{Recorder, Reply, Script, answer_then_apply};

    const VIEW: View = View {
        width: 80,
        dry_run: false,
        detail: Detail::Items,
        plan_view: false,
    };
    const DAY: Duration = Duration::from_secs(24 * 60 * 60);
    const OLD: Duration = Duration::from_secs(15 * 24 * 60 * 60);
    const NEW: Duration = Duration::from_secs(13 * 24 * 60 * 60);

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
            fs::create_dir_all(common_dir.join("objects/pack")).unwrap();
            Found { main, common_dir }
        }

        fn tmp(&self, repositories: &[&Found]) -> GitTmp<'_> {
            GitTmp::new(
                repositories.iter().map(|repo| (*repo).clone()).collect(),
                Plan::default(),
                &self.home,
                Path::new("config.toml"),
            )
        }
    }

    /// A file of `bytes` at `relative` in the repository's common git folder, last changed `age`
    /// ago.
    fn file(repo: &Found, relative: &str, bytes: usize, age: Duration) -> PathBuf {
        let path = repo.common_dir.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, vec![b'x'; bytes]).unwrap();
        age_to(&path, age);
        path
    }

    fn age_to(path: &Path, age: Duration) {
        File::open(path)
            .unwrap()
            .set_modified(SystemTime::now() - age)
            .unwrap();
    }

    fn planned(tmp: &GitTmp) -> Vec<String> {
        tmp.files
            .iter()
            .map(|file| {
                file.path
                    .strip_prefix(file.repo.join(".git"))
                    .unwrap()
                    .display()
                    .to_string()
            })
            .collect()
    }

    fn render(value: &dyn Render) -> String {
        Styled::new(value, Decision::PLAIN).to_string()
    }

    fn apply(tmp: &mut GitTmp, replies: Vec<Reply>) -> (Script, Result<()>) {
        answer_then_apply(tmp, replies)
    }

    #[test]
    fn plans_the_temporary_files_git_prune_removes_once_14_days_old() {
        let home = Home::new();
        let repo = home.repository(&home.home.join("code"), "app");
        file(&repo, "objects/tmp_objdir-incoming-a1", 10, OLD);
        file(&repo, "objects/pack/tmp_pack_b2", 10_000, OLD);
        file(&repo, "objects/pack/tmp_idx_c3", 10, OLD);
        file(&repo, "objects/3f/tmp_obj_d4", 10, OLD);
        file(&repo, "objects/pack/tmp_pack_fresh", 10, NEW);
        let mut tmp = home.tmp(&[&repo]);
        let recorder = Recorder::default();

        tmp.plan(&recorder);

        assert_eq!(
            recorder.events().last(),
            Some(&format!(
                r#"Done("Measured 4 leftover git fetch files · {}")"#,
                tmp.total()
            ))
        );
        assert_eq!(
            planned(&tmp),
            [
                "objects/3f/tmp_obj_d4",
                "objects/pack/tmp_idx_c3",
                "objects/pack/tmp_pack_b2",
                "objects/tmp_objdir-incoming-a1",
            ]
        );
        assert!(tmp.total().bytes >= 10_030, "{:?}", tmp.files);
    }

    #[test]
    fn leaves_every_other_file_in_the_objects_alone() {
        let home = Home::new();
        let repo = home.repository(&home.home.join("code"), "app");
        file(&repo, "objects/pack/pack-e5.pack", 10, OLD);
        file(&repo, "objects/3f/0123456789abcdef", 10, OLD);
        file(&repo, "objects/3f/tmp_pack_e6", 10, OLD);
        file(&repo, "objects/info/tmp_f7", 10, OLD);
        file(&repo, "objects/zz/tmp_obj_a8", 10, OLD);
        file(&repo, "tmp_b9", 10, OLD);
        let mut tmp = home.tmp(&[&repo]);

        tmp.plan(&Silent);

        assert!(tmp.files.is_empty(), "{:?}", tmp.files);
    }

    #[test]
    fn a_temporary_folder_waits_until_nothing_in_it_changed_for_14_days() {
        let home = Home::new();
        let repo = home.repository(&home.home.join("code"), "app");
        file(
            &repo,
            "objects/tmp_objdir-incoming-a1/pack/tmp_pack_x",
            10,
            NEW,
        );
        age_to(&repo.common_dir.join("objects/tmp_objdir-incoming-a1"), OLD);
        let mut tmp = home.tmp(&[&repo]);

        tmp.plan(&Silent);

        assert!(tmp.files.is_empty(), "{:?}", tmp.files);
    }

    #[test]
    fn a_repository_without_temporary_files_adds_nothing_and_asks_nothing() {
        let home = Home::new();
        let repo = home.repository(&home.home.join("code"), "app");
        let mut tmp = home.tmp(&[&repo]);

        tmp.plan(&Silent);
        let (script, applied) = apply(&mut tmp, Vec::new());

        applied.unwrap();
        assert!(script.questions.is_empty());
        assert_eq!(render(&*tmp.listing(VIEW)), "");
        assert!(tmp.planned_size().is_none());
        assert_eq!(render(&*tmp.outcome(VIEW)), "");
        assert!(!tmp.has_failed_steps());
    }

    #[test]
    fn the_plan_lists_one_line_per_repository_with_its_files_and_size() {
        let home = Home::new();
        let mut tmp = home.tmp(&[]);
        tmp.files = [
            ("app", "objects/pack/tmp_pack_a", 400_000_000),
            ("app", "objects/pack/tmp_pack_b", 400_000_000),
            ("infra", "objects/pack/tmp_pack_c", 1_000),
        ]
        .into_iter()
        .map(|(repo, relative, bytes)| {
            let repo = home.home.join("code").join(repo);
            TmpFile {
                path: repo.join(".git").join(relative),
                repo,
                size: Size {
                    bytes,
                    is_lower_bound: false,
                },
            }
        })
        .collect();

        assert_eq!(
            render(&*tmp.listing(VIEW)),
            "\nLeftover git fetch files\n  + Remove 3  800.0 MB\n    \
             app    2 files  800.0 MB\n    \
             infra  1 file     1.0 kB\n"
        );
        assert_eq!(tmp.planned_size(), Some(tmp.total()));
    }

    #[test]
    fn asks_once_and_removes_every_file_on_yes() {
        let home = Home::new();
        let app = home.repository(&home.home.join("code"), "app");
        let infra = home.repository(&home.home.join("code"), "infra");
        let one = file(&app, "objects/pack/tmp_pack_a", 10_000, OLD);
        let two = file(&infra, "objects/3f/tmp_obj_b", 10_000, OLD);
        let mut tmp = home.tmp(&[&app, &infra]);
        tmp.plan(&Silent);
        let total = tmp.total();

        let (script, applied) = apply(&mut tmp, vec![Reply::Yes]);

        applied.unwrap();
        assert_eq!(
            script.questions,
            [format!("Remove 2 leftover git fetch files ({total})?")]
        );
        assert!(!one.exists() && !two.exists());
        assert_eq!(
            render(&*tmp.outcome(VIEW)),
            format!("\nLeftover git fetch files\n  + Removed 2  {total}\n")
        );
        assert_eq!(tmp.freed(), Some(total));
        assert!(!tmp.has_failed_steps());
    }

    #[test]
    fn no_keeps_every_file() {
        let home = Home::new();
        let repo = home.repository(&home.home.join("code"), "app");
        let kept = file(&repo, "objects/pack/tmp_pack_a", 10, OLD);
        let mut tmp = home.tmp(&[&repo]);
        tmp.plan(&Silent);

        let (_, applied) = apply(&mut tmp, vec![Reply::No]);

        applied.unwrap();
        assert!(kept.exists());
        assert_eq!(
            render(&*tmp.outcome(VIEW)),
            "\nLeftover git fetch files\n  - Kept 1\n"
        );
    }

    #[test]
    fn ctrl_c_at_the_question_stops_and_removes_nothing() {
        let home = Home::new();
        let repo = home.repository(&home.home.join("code"), "app");
        let kept = file(&repo, "objects/pack/tmp_pack_a", 10, OLD);
        let mut tmp = home.tmp(&[&repo]);
        tmp.plan(&Silent);

        let (_, applied) = apply(&mut tmp, vec![Reply::Interrupt]);

        assert!(applied.unwrap_err().is::<Interrupted>());
        assert!(kept.exists());
    }

    #[test]
    fn a_file_that_changed_since_the_plan_is_kept() {
        let home = Home::new();
        let repo = home.repository(&home.home.join("code"), "app");
        let resumed = file(&repo, "objects/pack/tmp_pack_a", 10, OLD);
        let mut tmp = home.tmp(&[&repo]);
        tmp.plan(&Silent);
        age_to(&resumed, DAY);

        let (_, applied) = apply(&mut tmp, vec![Reply::Yes]);

        applied.unwrap();
        assert!(resumed.exists());
        assert_eq!(
            render(&*tmp.outcome(VIEW)),
            "\nLeftover git fetch files\n  - Kept 1\n"
        );
        assert!(!tmp.has_failed_steps());
    }

    #[test]
    fn an_old_file_outside_home_is_a_failed_step_in_the_plan() {
        let home = Home::new();
        let outside = home.repository(&home.outside, "infra");
        let kept = file(&outside, "objects/pack/tmp_pack_a", 10, OLD);
        let mut tmp = home.tmp(&[&outside]);

        tmp.plan(&Silent);

        assert!(tmp.files.is_empty(), "{:?}", tmp.files);
        assert!(tmp.has_failed_steps());
        assert_eq!(
            render(&*tmp.listing(VIEW)),
            format!(
                "\nLeftover git fetch files\n  x {}: won't remove a path outside your home folder\n",
                kept.display()
            )
        );
    }

    #[test]
    fn a_file_whose_folder_moved_outside_home_since_the_plan_is_a_failed_step() {
        let home = Home::new();
        let repo = home.repository(&home.home.join("code"), "app");
        let planned = file(&repo, "objects/pack/tmp_pack_a", 10, OLD);
        let mut tmp = home.tmp(&[&repo]);
        tmp.plan(&Silent);
        let moved = home.outside.join("pack");
        fs::rename(planned.parent().unwrap(), &moved).unwrap();
        symlink(&moved, planned.parent().unwrap()).unwrap();

        let (_, applied) = apply(&mut tmp, vec![Reply::Yes]);

        applied.unwrap();
        assert!(moved.join("tmp_pack_a").exists());
        assert!(tmp.has_failed_steps());
    }

    #[test]
    fn an_objects_folder_balai_cannot_read_is_a_failed_step() {
        let home = Home::new();
        let repo = home.repository(&home.home.join("code"), "app");
        fs::remove_dir_all(repo.common_dir.join("objects/pack")).unwrap();
        fs::write(repo.common_dir.join("objects/pack"), "not a folder").unwrap();
        let mut tmp = home.tmp(&[&repo]);

        tmp.plan(&Silent);

        assert!(tmp.has_failed_steps());
        let listing = render(&*tmp.listing(VIEW));
        assert!(
            listing
                .starts_with("\nLeftover git fetch files\n  x ~/code/app/.git/objects/pack: can't read the folder"),
            "{listing}"
        );
    }

    #[test]
    fn the_outcome_after_the_plan_view_repeats_the_skipped_discovery_checks() {
        let home = Home::new();
        let skipped = Plan {
            skipped_checks: vec![SkippedCheck::ScanFolderNotFound(home.home.join("code"))],
            ..Plan::default()
        };
        let tmp = GitTmp::new(Vec::new(), skipped, &home.home, Path::new("config.toml"));
        let after_the_plan_view = View {
            plan_view: true,
            ..VIEW
        };

        let outcome = render(&*tmp.outcome(after_the_plan_view));

        assert!(outcome.contains("folder not found: ~/code"), "{outcome}");
    }
}
