use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};

use super::entries::{self, Batch, Noun, Removal};
use super::{Detail, Target, View};
use crate::config::PathTarget;
use crate::detached;
use crate::display;
use crate::glob;
use crate::plan::{self, FailedSection, Failure, Step};
use crate::progress::{self, End, Phase, Progress};
use crate::prompt::{Applying, Launch, Prompt};
use crate::run_record::LeftBehind;
use crate::safety::{self, Allowed, Tmp};
use crate::screen::Render;
use crate::size::{self, Size};
use crate::style;
use crate::term::Decision;

const REMOVING: &str = "Removing paths";

/// The paths that match a path target's patterns and haven't changed for its age.
pub struct Paths<'a> {
    target: &'a PathTarget,
    home: &'a Path,
    /// The target's name as the plan shows it.
    name: String,
    noun: Noun,
    /// A match is old when nothing in it changed since this time, fixed before the plan.
    cutoff: SystemTime,
    tmp: Tmp,
    /// What `lsof` listed, asked once when a match first lands in `tmp`.
    working_folders: Option<Result<Vec<PathBuf>>>,
    candidates: Vec<Candidate>,
    skipped: Vec<Skipped>,
    /// Folders on the way to a match that balai couldn't read.
    failures: Vec<Failure>,
    removal: Removal,
}

#[derive(Debug)]
struct Candidate {
    path: PathBuf,
    size: Size,
}

/// A match the safety rule refuses, which stays whatever its age.
#[derive(Debug)]
struct Skipped {
    path: PathBuf,
    reason: String,
}

impl<'a> Paths<'a> {
    pub fn new(target: &'a PathTarget, home: &'a Path) -> Self {
        let name = display::escaped(&target.name);
        Self {
            target,
            home,
            noun: match super::label(&target.name) {
                Some(label) => Noun {
                    one: label.one.to_owned(),
                    many: label.many.to_owned(),
                },
                None => Noun {
                    one: format!("{name} path"),
                    many: format!("{name} paths"),
                },
            },
            name,
            cutoff: SystemTime::now()
                .checked_sub(target.older_than)
                .unwrap_or(UNIX_EPOCH),
            tmp: Tmp::system(),
            working_folders: None,
            candidates: Vec::new(),
            skipped: Vec::new(),
            failures: Vec::new(),
            removal: Removal::default(),
        }
    }

    fn total(&self) -> Size {
        self.candidates.iter().map(|candidate| candidate.size).sum()
    }

    fn items(&self) -> Vec<String> {
        self.candidates
            .iter()
            .map(|candidate| display::folder(&candidate.path, self.home))
            .collect()
    }

    /// Every path the patterns match, once each, sorted.
    fn matches(&mut self) -> Vec<PathBuf> {
        let mut matches = Vec::new();
        for pattern in &self.target.patterns {
            let expansion = glob::expand(pattern, None);
            matches.extend(expansion.matches);
            self.failures.extend(
                expansion
                    .unreadable
                    .into_iter()
                    .map(|(folder, error)| Failure {
                        step: Step::Path(folder),
                        error: anyhow::Error::new(error).context("can't read the folder"),
                    }),
            );
        }
        matches.sort();
        matches.dedup();
        matches
    }
}

impl Target for Paths<'_> {
    fn name(&self) -> &str {
        &self.name
    }

    fn in_repositories(&self) -> bool {
        false
    }

    fn plan(&mut self, progress: &dyn Progress) {
        let (cutoff, target) = (self.cutoff, self.target);
        for path in self.matches() {
            let allowed = match safety::removable_match(&path, self.home, &self.tmp) {
                Ok(allowed) => allowed,
                Err(refusal) => {
                    self.skipped.push(Skipped {
                        path,
                        reason: format!("{refusal:#}"),
                    });
                    continue;
                }
            };
            if !of_type(target, &path)
                || !unchanged_since(&path, cutoff)
                || self
                    .candidates
                    .last()
                    .is_some_and(|outer| path.starts_with(&outer.path))
            {
                continue;
            }
            // shortcut: the working folders are read once, so a process that moves in after the plan isn't seen.
            if let Allowed::InsideTmp { entry } = allowed {
                let uid = self.tmp.uid;
                match self
                    .working_folders
                    .get_or_insert_with(|| working_folders(uid))
                {
                    Ok(folders) if folders.iter().any(|folder| folder.starts_with(&entry)) => {
                        continue;
                    }
                    Ok(_) => {}
                    Err(_) => {
                        self.candidates.clear();
                        return;
                    }
                }
            }
            self.candidates.push(Candidate {
                path,
                size: Size::ZERO,
            });
        }
        if self.candidates.is_empty() {
            return;
        }
        progress.phase(Phase::Counted {
            activity: progress::MEASURING,
            items: self.items(),
        });
        let paths: Vec<&Path> = self
            .candidates
            .iter()
            .map(|candidate| &*candidate.path)
            .collect();
        let sizes = size::measure_each(&paths, |item| progress.finished(item));
        for (candidate, size) in self.candidates.iter_mut().zip(sizes) {
            candidate.size = size;
        }
        let measured = self.noun.count(self.candidates.len());
        progress.end(End::Done(format!("Measured {measured} · {}", self.total())));
    }

    fn listing(&self, view: View) -> Box<dyn Render + '_> {
        Box::new(Listing {
            paths: self,
            width: view.width,
            dry_run: view.dry_run,
            lists_items: view.detail != Detail::Short,
        })
    }

    fn dry_run_work(&self) -> Vec<String> {
        if self.candidates.is_empty() {
            return Vec::new();
        }
        vec![format!("remove {}", self.noun.count(self.candidates.len()))]
    }

    fn questions(&self) -> usize {
        usize::from(!self.candidates.is_empty())
    }

    fn ask(&mut self, prompt: &mut dyn Prompt, _: &mut dyn Launch) -> Result<()> {
        let entries = self.candidates.iter().map(|entry| &*entry.path);
        self.removal.ask(prompt, &self.noun, entries, self.total())
    }

    fn apply(&mut self, applying: &mut dyn Applying) {
        let (cutoff, home, target, tmp) = (self.cutoff, self.home, self.target, &self.tmp);
        let recheck = |path: &Path| -> Result<bool> {
            safety::removable_match(path, home, tmp)?;
            Ok(of_type(target, path) && unchanged_since(path, cutoff))
        };
        let batch = Batch {
            entries: self
                .candidates
                .iter()
                .map(|candidate| (&*candidate.path, candidate.size))
                .collect(),
            noun: &self.noun,
            activity: REMOVING,
            items: self.items(),
            home: self.home,
            tmp: Some(tmp),
            recheck: &recheck,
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
        (!self.candidates.is_empty()).then(|| self.total())
    }

    fn freed(&self) -> Option<Size> {
        self.removal.freed()
    }

    fn has_failed_steps(&self) -> bool {
        !self.failures.is_empty() || self.removal.has_failed_steps()
    }

    fn left_behind(&self) -> LeftBehind {
        self.removal.left_behind(
            &self.name,
            &self.failures,
            self.home,
            self.candidates
                .iter()
                .map(|candidate| (&*candidate.path, candidate.size)),
        )
    }
}

/// The working folders of the user's running processes, from one `lsof` call.
fn working_folders(uid: u32) -> Result<Vec<PathBuf>> {
    let mut lsof = Command::new("/usr/sbin/lsof");
    lsof.args(["-a", "-d", "cwd", "-u", &uid.to_string(), "-Fn"]);
    let Some(output) =
        detached::run(&mut lsof, detached::deadline(), || false).context("can't run lsof")?
    else {
        bail!(
            "lsof got no answer within {}",
            detached::seconds(detached::deadline())
        );
    };
    if !output.status.success() {
        bail!(
            "lsof exited with {}",
            output
                .status
                .code()
                .map_or_else(|| "a signal".to_owned(), |code| format!("code {code}"))
        );
    }
    Ok(output
        .stdout
        .split(|&byte| byte == b'\n')
        .filter_map(|line| line.strip_prefix(b"n"))
        .flat_map(names)
        .collect())
}

/// The paths an `lsof` name field may print; `^` stays as is, so a caret form may be literal.
fn names(field: &[u8]) -> Vec<PathBuf> {
    let mut names = vec![unescaped(field, false)];
    let with_controls = unescaped(field, true);
    if with_controls != names[0] {
        names.push(with_controls);
    }
    names
}

/// `field` with lsof's escapes decoded: `\\`, `\b`, `\f`, `\n`, `\r`, `\t`, `\xNN`, and with
/// `carets`, `^@` to `^_` and `^?`.
fn unescaped(field: &[u8], carets: bool) -> PathBuf {
    let mut bytes = Vec::with_capacity(field.len());
    let mut i = 0;
    while i < field.len() {
        let (byte, width) = match (field[i], field.get(i + 1).copied()) {
            (b'\\', Some(b'x')) => field
                .get(i + 2..i + 4)
                .and_then(hex)
                .map_or((b'\\', 1), |byte| (byte, 4)),
            (b'\\', Some(b'\\')) => (b'\\', 2),
            (b'\\', Some(b'b')) => (0x08, 2),
            (b'\\', Some(b'f')) => (0x0c, 2),
            (b'\\', Some(b'n')) => (b'\n', 2),
            (b'\\', Some(b'r')) => (b'\r', 2),
            (b'\\', Some(b't')) => (b'\t', 2),
            (b'^', Some(control @ (b'@'..=b'_' | b'?'))) if carets => (control ^ 0x40, 2),
            (byte, _) => (byte, 1),
        };
        bytes.push(byte);
        i += width;
    }
    PathBuf::from(OsStr::from_bytes(&bytes))
}

fn hex(digits: &[u8]) -> Option<u8> {
    u8::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()
}

/// Whether `path` is of the type the target removes, read without following a symlink; a socket,
/// or a folder that holds one, never is.
fn of_type(target: &PathTarget, path: &Path) -> bool {
    let typed = !target.files_only
        || fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_file());
    typed && !safety::any_inside(path, &|_, file_type| file_type.is_socket()).unwrap_or(true)
}

/// Whether nothing at `path`, or anywhere inside it when it is a folder, changed since `cutoff`;
/// a path balai can't read counts as changed.
pub(super) fn unchanged_since(path: &Path, cutoff: SystemTime) -> bool {
    let unchanged = || -> io::Result<bool> {
        let metadata = fs::symlink_metadata(path)?;
        if metadata.modified()? >= cutoff {
            return Ok(false);
        }
        if !metadata.is_dir() {
            return Ok(true);
        }
        for entry in fs::read_dir(path)? {
            if !unchanged_since(&entry?.path(), cutoff) {
                return Ok(false);
            }
        }
        Ok(true)
    };
    unchanged().unwrap_or(false)
}

/// The plan's sections for one path target: what it removes, what it skips, and the folders
/// balai couldn't read.
struct Listing<'a> {
    paths: &'a Paths<'a>,
    width: usize,
    dry_run: bool,
    /// Lists each item under its heading.
    lists_items: bool,
}

impl Render for Listing<'_> {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        let paths = self.paths;
        if !paths.candidates.is_empty() {
            writeln!(f)?;
            plan::write_action(
                f,
                decision,
                (self.width, self.dry_run),
                &format!("Remove {}", paths.noun.count(paths.candidates.len())),
                &paths.total().to_string(),
            )?;
        }
        if !paths.candidates.is_empty() && self.lists_items {
            let rows: Vec<(String, String)> = paths
                .candidates
                .iter()
                .map(|candidate| {
                    (
                        display::folder(&candidate.path, paths.home),
                        candidate.size.to_string(),
                    )
                })
                .collect();
            let folder_width = widest(rows.iter().map(|(folder, _)| folder));
            let size_width = widest(rows.iter().map(|(_, size)| size));
            for (folder, size) in &rows {
                writeln!(f, "  {folder:<folder_width$}  {size:>size_width$}")?;
            }
        }
        if !paths.skipped.is_empty() && self.lists_items {
            writeln!(f)?;
            plan::write_heading(
                f,
                decision,
                self.width,
                (style::SKIP_MARK, style::MUTED),
                &format!("Leave {} alone", paths.noun.count(paths.skipped.len())),
                "",
            )?;
            let folders: Vec<String> = paths
                .skipped
                .iter()
                .map(|skipped| display::folder(&skipped.path, paths.home))
                .collect();
            let folder_width = widest(folders.iter());
            let muted = decision.style(style::MUTED);
            for (folder, skipped) in folders.iter().zip(&paths.skipped) {
                let reason = display::escaped(&skipped.reason);
                writeln!(f, "  {folder:<folder_width$}  {muted}{reason}{muted:#}")?;
            }
        }
        if let Some(Err(error)) = &paths.working_folders {
            writeln!(f)?;
            let heading = decision.style(style::HEADING);
            writeln!(f, "{heading}Couldn't check{heading:#}")?;
            let error = display::escaped(&format!("{error:#}"));
            writeln!(
                f,
                "  {}: can't list the working folders: {error}",
                paths.name
            )?;
            plan::write_hint(
                f,
                decision,
                &format!(
                    "check that lsof runs, or set enabled = false in [targets.{}]",
                    paths.name
                ),
            )?;
        }
        if !paths.failures.is_empty() {
            writeln!(f)?;
            entries::failed(&paths.failures, &[], paths.home).render(f, decision)?;
        }
        Ok(())
    }
}

fn widest<'a>(column: impl Iterator<Item = &'a String>) -> usize {
    column.map(|cell| cell.chars().count()).max().unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::os::unix::net::UnixListener;
    use std::time::Duration;

    use super::*;
    use crate::progress::Silent;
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
    const NEW: Duration = Duration::from_secs(60 * 60);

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

        fn target(&self, patterns: &[&str]) -> PathTarget {
            PathTarget {
                name: "codex-tmp".to_owned(),
                unattended: false,
                patterns: patterns
                    .iter()
                    .map(|pattern| self.home.join(pattern))
                    .collect(),
                older_than: DAY * 14,
                files_only: false,
            }
        }

        /// A file of `bytes` at `relative`, last changed `age` ago.
        fn file(&self, relative: &str, bytes: usize, age: Duration) -> PathBuf {
            let path = self.home.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, vec![b'x'; bytes]).unwrap();
            age_path(&path, age);
            path
        }
    }

    fn age_path(path: &Path, age: Duration) {
        File::open(path)
            .unwrap()
            .set_modified(SystemTime::now() - age)
            .unwrap();
    }

    fn planned<'a>(target: &'a PathTarget, home: &'a Home) -> Paths<'a> {
        let mut paths = Paths::new(target, &home.home);
        paths.plan(&Silent);
        paths
    }

    /// A target whose patterns sit in a stand-in for `/private/tmp`, inside `home.outside`.
    fn tmp_target(home: &Home, patterns: &[&str]) -> (PathTarget, Tmp) {
        let tmp = Tmp {
            root: home.outside.join("tmp"),
            uid: rustix::process::getuid().as_raw(),
            tmpdir: None,
        };
        fs::create_dir_all(&tmp.root).unwrap();
        let target = PathTarget {
            name: "tmp".to_owned(),
            patterns: patterns
                .iter()
                .map(|pattern| tmp.root.join(pattern))
                .collect(),
            older_than: DAY,
            ..home.target(&[])
        };
        (target, tmp)
    }

    fn planned_in_tmp<'a>(
        target: &'a PathTarget,
        home: &'a Home,
        tmp: &Tmp,
        working_folders: Vec<PathBuf>,
    ) -> Paths<'a> {
        let mut paths = Paths::new(target, &home.home);
        paths.tmp = tmp.clone();
        paths.working_folders = Some(Ok(working_folders));
        paths.plan(&Silent);
        paths
    }

    fn old_folder(path: &Path) {
        fs::create_dir_all(path).unwrap();
        age_path(path, OLD);
    }

    #[test]
    fn an_old_entry_in_tmp_that_the_user_owns_is_planned_and_removed() {
        let home = Home::new();
        let (target, tmp) = tmp_target(&home, &["*"]);
        let entry = tmp.root.join("pytest-of-someone");
        old_folder(&entry);
        let mut paths = planned_in_tmp(&target, &home, &tmp, Vec::new());
        assert_eq!(paths.candidates.len(), 1, "{:?}", paths.skipped);

        let (_, applied) = apply(&mut paths, vec![Reply::Yes]);

        applied.unwrap();
        assert!(!entry.exists());
        assert!(tmp.root.exists());
    }

    #[test]
    fn an_entry_that_holds_a_working_folder_stays_and_its_idle_sibling_goes() {
        let home = Home::new();
        let (target, tmp) = tmp_target(&home, &["*", "claude-*/*/*"]);
        let busy = tmp.root.join("claude-501/project/busy");
        let idle = tmp.root.join("claude-501/project/idle");
        old_folder(&busy.join("scratchpad"));
        for folder in [&busy, &idle, &tmp.root.join("claude-501/project")] {
            old_folder(folder);
        }
        age_path(&tmp.root.join("claude-501"), OLD);
        let shell = tmp.root.join("claude-501/project/busy/scratchpad");

        let paths = planned_in_tmp(&target, &home, &tmp, vec![shell]);

        let planned: Vec<&Path> = paths.candidates.iter().map(|c| &*c.path).collect();
        assert_eq!(planned, [&*idle]);
    }

    #[test]
    fn an_entry_that_is_a_working_folder_stays() {
        let home = Home::new();
        let (target, tmp) = tmp_target(&home, &["*"]);
        let entry = tmp.root.join("build");
        old_folder(&entry);

        let paths = planned_in_tmp(&target, &home, &tmp, vec![entry]);

        assert!(paths.candidates.is_empty(), "{:?}", paths.candidates);
    }

    #[test]
    fn a_failed_working_folder_lookup_skips_the_target_as_a_skipped_check() {
        let home = Home::new();
        let (target, tmp) = tmp_target(&home, &["*"]);
        old_folder(&tmp.root.join("build"));
        let mut paths = Paths::new(&target, &home.home);
        paths.tmp = tmp;
        paths.working_folders = Some(Err(anyhow::anyhow!("lsof exited with code 1")));

        paths.plan(&Silent);

        assert!(paths.candidates.is_empty(), "{:?}", paths.candidates);
        assert_eq!(
            render(&*paths.listing(VIEW)),
            "\nCouldn't check\n  tmp: can't list the working folders: lsof exited with code 1\n    \
             hint: check that lsof runs, or set enabled = false in [targets.tmp]\n"
        );
        assert!(!paths.has_failed_steps());
    }

    #[test]
    fn a_target_with_no_match_in_tmp_asks_lsof_nothing() {
        let home = Home::new();
        home.file("logs/one.log", 10, OLD);
        let target = home.target(&["logs/*"]);

        let paths = planned(&target, &home);

        assert!(paths.working_folders.is_none());
        assert_eq!(paths.candidates.len(), 1);
    }

    #[test]
    fn lsof_lists_the_working_folder_of_this_process() {
        let here = std::env::current_dir().unwrap().canonicalize().unwrap();

        let folders = working_folders(rustix::process::getuid().as_raw()).unwrap();

        assert!(folders.contains(&here), "{here:?} not in {folders:?}");
    }

    #[test]
    fn a_socket_is_never_matched() {
        let home = Home::new();
        let (target, tmp) = tmp_target(&home, &["*"]);
        let target = PathTarget {
            older_than: Duration::ZERO,
            ..target
        };
        let _listener = UnixListener::bind(tmp.root.join("agent.sock")).unwrap();

        let paths = planned_in_tmp(&target, &home, &tmp, Vec::new());

        assert!(paths.candidates.is_empty(), "{:?}", paths.candidates);
    }

    #[test]
    fn a_folder_that_holds_a_socket_is_never_matched() {
        let home = Home::new();
        let (target, tmp) = tmp_target(&home, &["*"]);
        let target = PathTarget {
            older_than: Duration::ZERO,
            ..target
        };
        fs::create_dir(tmp.root.join("tmux-501")).unwrap();
        let _listener = UnixListener::bind(tmp.root.join("tmux-501/default")).unwrap();

        let paths = planned_in_tmp(&target, &home, &tmp, Vec::new());

        assert!(paths.candidates.is_empty(), "{:?}", paths.candidates);
    }

    #[test]
    fn a_name_from_lsof_is_unescaped() {
        let decoded = |name: &[u8]| -> Vec<PathBuf> { names(name).into_iter().collect() };

        assert_eq!(decoded(br"/t/caf\xc3\xa9"), [PathBuf::from("/t/café")]);
        assert_eq!(decoded(br"/t/a\\b\tc"), [PathBuf::from("/t/a\\b\tc")]);
        assert_eq!(
            decoded(b"/t/c^@d"),
            [PathBuf::from("/t/c^@d"), PathBuf::from("/t/c\0d")]
        );
    }

    fn candidates(paths: &Paths, home: &Home) -> Vec<String> {
        paths
            .candidates
            .iter()
            .map(|candidate| {
                candidate
                    .path
                    .strip_prefix(&home.home)
                    .unwrap()
                    .display()
                    .to_string()
            })
            .collect()
    }

    fn render(value: &dyn Render) -> String {
        Styled::new(value, Decision::PLAIN).to_string()
    }

    fn apply(paths: &mut Paths, replies: Vec<Reply>) -> (Script, Result<()>) {
        answer_then_apply(paths, replies)
    }

    #[test]
    fn plans_the_matches_older_than_the_age_with_their_sizes() {
        let home = Home::new();
        home.file(".codex/.tmp/git-old/file", 10_000, OLD);
        age_path(&home.home.join(".codex/.tmp/git-old"), OLD);
        home.file(".codex/.tmp/git-new/file", 10_000, NEW);
        home.file(".codex/.tmp/other/file", 10_000, OLD);
        age_path(&home.home.join(".codex/.tmp/other"), OLD);
        let target = home.target(&[".codex/.tmp/git-*"]);
        let mut paths = Paths::new(&target, &home.home);
        let recorder = Recorder::default();

        paths.plan(&recorder);

        assert_eq!(
            recorder.events().last(),
            Some(&format!(
                r#"Done("Measured 1 Codex temporary checkout · {}")"#,
                paths.total()
            ))
        );
        assert_eq!(candidates(&paths, &home), [".codex/.tmp/git-old"]);
        assert!(
            paths.candidates[0].size.bytes >= 10_000,
            "{paths:?}",
            paths = paths.candidates
        );
        assert_eq!(paths.dry_run_work(), ["remove 1 Codex temporary checkout"]);
    }

    #[test]
    fn a_folder_with_a_recent_change_inside_it_stays() {
        let home = Home::new();
        home.file("logs/provider/old.log", 10, OLD);
        home.file("logs/provider/deep/new.log", 10, NEW);
        age_path(&home.home.join("logs/provider/deep"), OLD);
        age_path(&home.home.join("logs/provider"), OLD);
        let target = home.target(&["logs/*"]);

        let paths = planned(&target, &home);

        assert!(paths.candidates.is_empty(), "{:?}", paths.candidates);
    }

    #[test]
    fn a_match_inside_another_match_is_planned_once() {
        let home = Home::new();
        home.file("logs/provider/old.log", 10, OLD);
        age_path(&home.home.join("logs/provider"), OLD);
        home.file("logs/terminals/old.log", 10, OLD);
        home.file("logs/terminals/new.log", 10, NEW);
        let target = home.target(&["logs/*", "logs/*/*"]);

        let paths = planned(&target, &home);

        assert_eq!(
            candidates(&paths, &home),
            ["logs/provider", "logs/terminals/old.log"]
        );
    }

    #[test]
    fn a_files_only_target_removes_the_files_and_leaves_a_folder_whose_name_matches() {
        let home = Home::new();
        let log = home.file("logs/provider.old/events.log", 10, OLD);
        let keep = home.file("logs/provider.old/.keep", 10, OLD);
        age_path(&home.home.join("logs/provider.old"), OLD);
        let target = PathTarget {
            files_only: true,
            ..home.target(&["logs/*", "logs/*/*"])
        };
        let mut paths = planned(&target, &home);
        assert_eq!(candidates(&paths, &home), ["logs/provider.old/events.log"]);

        let (_, applied) = apply(&mut paths, vec![Reply::Yes]);

        applied.unwrap();
        assert!(!log.exists() && keep.exists());
    }

    #[test]
    fn a_removal_ends_with_one_row_of_what_it_removed_and_freed() {
        let home = Home::new();
        home.file("logs/one.log", 1_000, OLD);
        home.file("logs/two.log", 1_000, OLD);
        let target = home.target(&["logs/*"]);
        let mut paths = planned(&target, &home);

        let (script, applied) = apply(&mut paths, vec![Reply::Yes]);

        applied.unwrap();
        assert_eq!(
            script.events.events().last().map(String::as_str),
            Some(r#"Done("Removed 2 Codex temporary checkouts · 8.2 kB")"#)
        );
    }

    #[test]
    fn a_removal_with_a_failed_entry_ends_with_a_failed_row_and_removes_the_rest() {
        let home = Home::new();
        home.file("logs/one.log", 1_000, OLD);
        home.file("locked/two.log", 1_000, OLD);
        let target = home.target(&["logs/*", "locked/*"]);
        let mut paths = planned(&target, &home);
        let locked = home.home.join("locked");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();

        let (script, applied) = apply(&mut paths, vec![Reply::Yes]);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();

        applied.unwrap();
        assert!(!home.home.join("logs/one.log").exists());
        assert_eq!(
            script.events.events().last().map(String::as_str),
            Some(r#"Failed("Removed 1 Codex temporary checkout · 4.1 kB · 1 failed")"#)
        );
    }

    #[test]
    fn a_files_only_target_skips_a_symlink_match() {
        let home = Home::new();
        home.file("keep/file.log", 10, OLD);
        fs::create_dir_all(home.home.join("logs")).unwrap();
        symlink(
            home.home.join("keep/file.log"),
            home.home.join("logs/link.log"),
        )
        .unwrap();
        let target = PathTarget {
            older_than: Duration::ZERO,
            files_only: true,
            ..home.target(&["logs/*"])
        };

        let paths = planned(&target, &home);

        assert!(paths.candidates.is_empty(), "{:?}", paths.candidates);
        assert_eq!(render(&*paths.listing(VIEW)), "");
    }

    #[test]
    fn a_files_only_target_lists_a_symlink_match_outside_home_under_skip() {
        let home = Home::new();
        fs::write(home.outside.join("external.log"), "log\n").unwrap();
        fs::create_dir_all(home.home.join("logs")).unwrap();
        symlink(
            home.outside.join("external.log"),
            home.home.join("logs/external.log"),
        )
        .unwrap();
        let target = PathTarget {
            older_than: Duration::ZERO,
            files_only: true,
            ..home.target(&["logs/*"])
        };

        let paths = planned(&target, &home);

        assert_eq!(
            render(&*paths.listing(VIEW)),
            "\n- Leave 1 Codex temporary checkout alone\n  \
             ~/logs/external.log  won't remove a path outside your home folder\n"
        );
    }

    #[test]
    fn a_file_replaced_by_a_folder_after_the_plan_is_kept_by_a_files_only_target() {
        let home = Home::new();
        let log = home.file("logs/server.log", 10, OLD);
        let target = PathTarget {
            files_only: true,
            ..home.target(&["logs/*"])
        };
        let mut paths = planned(&target, &home);
        fs::remove_file(&log).unwrap();
        home.file("logs/server.log/inner", 10, OLD);
        age_path(&log, OLD);

        let (_, applied) = apply(&mut paths, vec![Reply::Yes]);

        applied.unwrap();
        assert!(log.join("inner").exists());
        assert_eq!(
            render(&*paths.outcome(VIEW)),
            "\nKept 1 Codex temporary checkout.\n"
        );
        assert!(!paths.has_failed_steps());
    }

    #[test]
    fn a_target_whose_patterns_match_nothing_adds_nothing_and_asks_nothing() {
        let home = Home::new();
        let target = home.target(&[".codex/.tmp/git-*"]);
        let mut paths = planned(&target, &home);

        let (script, applied) = apply(&mut paths, Vec::new());

        applied.unwrap();
        assert!(script.questions.is_empty());
        assert_eq!(render(&*paths.listing(VIEW)), "");
        assert!(paths.dry_run_work().is_empty());
        assert_eq!(render(&*paths.outcome(VIEW)), "");
        assert!(!paths.has_failed_steps());
    }

    #[test]
    fn a_match_that_resolves_outside_home_is_skipped_and_asks_nothing() {
        let home = Home::new();
        fs::create_dir_all(home.outside.join("tmp/git-a")).unwrap();
        age_path(&home.outside.join("tmp/git-a"), OLD);
        symlink(home.outside.join("tmp"), home.home.join("tmp")).unwrap();
        let target = home.target(&["tmp/git-*"]);
        let mut paths = planned(&target, &home);

        let (script, applied) = apply(&mut paths, Vec::new());

        applied.unwrap();
        assert!(script.questions.is_empty());
        assert!(paths.candidates.is_empty());
        assert_eq!(
            render(&*paths.listing(VIEW)),
            "\n- Leave 1 Codex temporary checkout alone\n  \
             ~/tmp/git-a  won't remove a path outside your home folder\n"
        );
        assert!(paths.dry_run_work().is_empty());
        assert!(!paths.has_failed_steps());
    }

    #[test]
    fn a_pattern_for_home_itself_is_skipped() {
        let home = Home::new();
        let target = PathTarget {
            name: "home".to_owned(),
            unattended: false,
            patterns: vec![home.home.clone()],
            older_than: Duration::ZERO,
            files_only: false,
        };

        let paths = planned(&target, &home);

        assert!(paths.candidates.is_empty());
        assert_eq!(paths.skipped.len(), 1, "{:?}", paths.skipped);
    }

    #[test]
    fn the_plan_lists_each_path_with_its_size_under_a_heading_with_the_total() {
        let home = Home::new();
        let target = home.target(&[]);
        let mut paths = Paths::new(&target, &home.home);
        paths.candidates = [
            (".codex/.tmp/git-abc", 400_000_000),
            (".codex/.tmp/git-de", 800_000_000),
        ]
        .into_iter()
        .map(|(path, bytes)| Candidate {
            path: home.home.join(path),
            size: Size {
                bytes,
                is_lower_bound: false,
            },
        })
        .collect();

        assert_eq!(
            render(&*paths.listing(VIEW)),
            "\n+ Remove 2 Codex temporary checkouts  1.2 GB\n  \
             ~/.codex/.tmp/git-abc  400.0 MB\n  \
             ~/.codex/.tmp/git-de   800.0 MB\n"
        );
        assert_eq!(paths.planned_size(), Some(paths.total()));
    }

    #[test]
    fn a_name_with_control_characters_is_escaped() {
        let home = Home::new();
        let mut target = home.target(&[]);
        target.name = "logs\x1b[2J".to_owned();

        let paths = Paths::new(&target, &home.home);

        assert_eq!(paths.name(), "logs\\u{1b}[2J");
        assert_eq!(paths.noun.count(2), "2 logs\\u{1b}[2J paths");
    }

    #[test]
    fn asks_once_and_removes_every_path_on_yes() {
        let home = Home::new();
        let one = home.file("logs/one.log", 10_000, OLD);
        let two = home.file("logs/two.log", 10_000, OLD);
        let target = home.target(&["logs/*"]);
        let mut paths = planned(&target, &home);
        let total = paths.total();

        let (script, applied) = apply(&mut paths, vec![Reply::Yes]);

        applied.unwrap();
        assert_eq!(
            script.questions,
            [format!("Remove 2 Codex temporary checkouts ({total})?")]
        );
        assert!(!one.exists() && !two.exists());
        assert_eq!(
            render(&*paths.outcome(VIEW)),
            format!("\nRemoved 2 Codex temporary checkouts. Freed {total}.\n")
        );
        assert_eq!(paths.freed(), Some(total));
        assert!(!paths.has_failed_steps());
    }

    #[test]
    fn the_verbose_summary_lists_each_path_removed_and_kept() {
        let home = Home::new();
        home.file("logs/one.log", 10, OLD);
        let target = home.target(&["logs/*"]);
        let verbose = View {
            detail: Detail::Verbose,
            ..VIEW
        };
        let mut removed = planned(&target, &home);
        let mut kept = planned(&target, &home);

        apply(&mut removed, vec![Reply::Yes]).1.unwrap();
        apply(&mut kept, vec![Reply::No]).1.unwrap();

        let total = removed.total();
        assert_eq!(
            render(&*removed.outcome(verbose)),
            format!("\nRemoved 1 Codex temporary checkout. Freed {total}.\n  ~/logs/one.log\n")
        );
        assert_eq!(
            render(&*kept.outcome(verbose)),
            "\nKept 1 Codex temporary checkout.\n  ~/logs/one.log\n"
        );
    }

    #[test]
    fn no_keeps_every_path() {
        let home = Home::new();
        let one = home.file("logs/one.log", 10, OLD);
        let target = home.target(&["logs/*"]);
        let mut paths = planned(&target, &home);

        let (_, applied) = apply(&mut paths, vec![Reply::No]);

        applied.unwrap();
        assert!(one.exists());
        assert_eq!(
            render(&*paths.outcome(VIEW)),
            "\nKept 1 Codex temporary checkout.\n"
        );
        assert_eq!(paths.freed(), None);
    }

    #[test]
    fn a_symlink_match_goes_and_its_target_stays() {
        let home = Home::new();
        let kept = home.file("keep/file", 10, OLD);
        let link = home.home.join("logs/link");
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        symlink(home.home.join("keep"), &link).unwrap();
        let target = PathTarget {
            older_than: Duration::ZERO,
            ..home.target(&["logs/*"])
        };
        let mut paths = planned(&target, &home);
        assert_eq!(candidates(&paths, &home), ["logs/link"]);

        let (_, applied) = apply(&mut paths, vec![Reply::Yes]);

        applied.unwrap();
        assert!(fs::symlink_metadata(&link).is_err());
        assert!(kept.exists());
    }

    #[test]
    fn a_symlink_match_to_a_path_outside_home_is_skipped() {
        let home = Home::new();
        fs::create_dir_all(home.outside.join("volume")).unwrap();
        let link = home.home.join("logs/link");
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        symlink(home.outside.join("volume"), &link).unwrap();
        let target = PathTarget {
            older_than: Duration::ZERO,
            ..home.target(&["logs/*"])
        };

        let paths = planned(&target, &home);

        assert!(paths.candidates.is_empty(), "{:?}", paths.candidates);
        assert_eq!(
            render(&*paths.listing(VIEW)),
            "\n- Leave 1 Codex temporary checkout alone\n  \
             ~/logs/link  won't remove a path outside your home folder\n"
        );
    }

    #[test]
    fn a_symlink_match_pointed_outside_home_after_the_plan_stays_as_a_failed_step() {
        let home = Home::new();
        home.file("keep/file", 10, OLD);
        fs::create_dir_all(home.outside.join("volume")).unwrap();
        let link = home.home.join("logs/link");
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        symlink(home.home.join("keep"), &link).unwrap();
        let target = PathTarget {
            older_than: Duration::ZERO,
            ..home.target(&["logs/*"])
        };
        let mut paths = planned(&target, &home);
        fs::remove_file(&link).unwrap();
        symlink(home.outside.join("volume"), &link).unwrap();

        let (_, applied) = apply(&mut paths, vec![Reply::Yes]);

        applied.unwrap();
        assert!(fs::symlink_metadata(&link).is_ok());
        assert!(paths.has_failed_steps());
    }

    #[test]
    fn a_path_changed_after_the_plan_is_kept() {
        let home = Home::new();
        let changed = home.file("logs/changed.log", 10, OLD);
        let old = home.file("logs/old.log", 10, OLD);
        let target = home.target(&["logs/*"]);
        let mut paths = planned(&target, &home);
        fs::write(&changed, "new line\n").unwrap();

        let (_, applied) = apply(&mut paths, vec![Reply::Yes]);

        applied.unwrap();
        assert!(changed.exists() && !old.exists());
        assert!(
            render(&*paths.outcome(VIEW)).ends_with("\nKept 1 Codex temporary checkout.\n"),
            "{}",
            render(&*paths.outcome(VIEW))
        );
        assert!(!paths.has_failed_steps());
    }

    #[test]
    fn a_path_changed_after_the_plan_is_kept_with_a_zero_age() {
        let home = Home::new();
        let changed = home.file("logs/changed.log", 10, OLD);
        let target = PathTarget {
            older_than: Duration::ZERO,
            ..home.target(&["logs/*"])
        };
        let mut paths = planned(&target, &home);
        fs::write(&changed, "new line\n").unwrap();

        let (_, applied) = apply(&mut paths, vec![Reply::Yes]);

        applied.unwrap();
        assert!(changed.exists());
    }

    #[test]
    fn a_folder_balai_cannot_read_is_a_failed_step() {
        let home = Home::new();
        let locked = home.home.join("locked");
        fs::create_dir_all(&locked).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let target = home.target(&["locked/*"]);

        let paths = planned(&target, &home);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();

        assert!(paths.has_failed_steps());
        let listing = render(&*paths.listing(VIEW));
        assert!(
            listing.starts_with("\nFailed\n  x ~/locked: can't read the folder: "),
            "{listing}"
        );
    }
}
