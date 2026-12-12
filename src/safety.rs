use std::env;
use std::fs::{self, FileType};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

pub const OUTSIDE_HOME: &str = "outside your home folder";
pub const TMP: &str = "/private/tmp";

/// `/private/tmp`, or `BALAI_TEST_TMP` in a debug build.
pub fn tmp_root() -> PathBuf {
    env::var_os("BALAI_TEST_TMP")
        .filter(|_| cfg!(debug_assertions))
        .map_or_else(|| PathBuf::from(TMP), PathBuf::from)
}

/// The folder outside home where a path target may remove the current user's entries.
#[derive(Debug, Clone)]
pub struct Tmp {
    pub root: PathBuf,
    pub uid: u32,
    /// `$TMPDIR` resolved, which stays with the apps that keep live state there.
    pub tmpdir: Option<PathBuf>,
}

impl Tmp {
    pub fn system() -> Self {
        Self {
            root: tmp_root(),
            uid: rustix::process::getuid().as_raw(),
            tmpdir: env::var_os("TMPDIR").and_then(|tmpdir| Path::new(&tmpdir).canonicalize().ok()),
        }
    }

    /// Whether `resolved` is an entry inside the folder; fails on the folder itself and on an
    /// entry another user owns.
    fn holds(&self, resolved: &Path) -> Result<bool> {
        if resolved == self.root {
            bail!("won't remove {} itself", self.root.display());
        }
        if !resolved.starts_with(&self.root) {
            return Ok(false);
        }
        let metadata = fs::symlink_metadata(resolved)
            .with_context(|| format!("can't resolve {}", resolved.display()))?;
        if metadata.uid() != self.uid {
            bail!("won't remove a path another user owns");
        }
        Ok(true)
    }
}

/// Where a path target's match may be removed from.
#[derive(Debug, PartialEq)]
pub enum Allowed {
    InsideHome,
    /// `entry` is the match with the folder that holds it resolved.
    InsideTmp {
        entry: PathBuf,
    },
}

/// The home folder, resolved once for the checks of one plan.
pub struct Home<'a> {
    path: &'a Path,
    resolved: Option<PathBuf>,
}

impl<'a> Home<'a> {
    pub fn resolve(path: &'a Path) -> Self {
        Self {
            path,
            resolved: path.canonicalize().ok(),
        }
    }
}

/// The rule for a path target's match: what it resolves to and the folder that holds it both
/// stay inside home, or inside `tmp` as entries the current user owns.
pub fn removable_match(path: &Path, home: &Home, tmp: &Tmp) -> Result<Allowed> {
    let resolved = path
        .canonicalize()
        .with_context(|| format!("can't resolve {}", path.display()))?;
    if !tmp.holds(&resolved)? {
        inside_home(resolved, home)?;
    }
    let entry = removable_entry(path, home, Some(tmp))?;
    if !entry.starts_with(&tmp.root) {
        return Ok(Allowed::InsideHome);
    }
    if tmp
        .tmpdir
        .as_ref()
        .is_some_and(|tmpdir| entry.starts_with(tmpdir) || tmpdir.starts_with(&entry))
    {
        bail!("won't remove $TMPDIR or a path in it");
    }
    let inside_a_checkout = entry
        .ancestors()
        .skip(1)
        .take_while(|folder| *folder != tmp.root)
        .any(|folder| fs::symlink_metadata(folder.join(".git")).is_ok());
    let holds_a_checkout = inside_a_checkout
        || any_inside(&entry, &|found, _| found.ends_with(".git"))
            .with_context(|| format!("can't read {}", entry.display()))?;
    if holds_a_checkout {
        bail!("won't remove a git checkout {OUTSIDE_HOME}");
    }
    Ok(Allowed::InsideTmp { entry })
}

/// Whether `found` holds for `path` or, when it is a folder, for anything inside it, read
/// without following a symlink.
pub fn any_inside(path: &Path, found: &dyn Fn(&Path, FileType) -> bool) -> io::Result<bool> {
    let file_type = fs::symlink_metadata(path)?.file_type();
    if found(path, file_type) {
        return Ok(true);
    }
    if file_type.is_dir() {
        for child in children(path)? {
            if any_inside(&child?, found)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// The paths in the folder at `path`, read before any is opened, so a walk that descends holds
/// one folder handle at a time.
pub fn children(path: &Path) -> io::Result<Vec<io::Result<PathBuf>>> {
    Ok(fs::read_dir(path)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect())
}

pub fn removable(path: &Path, home: &Path) -> Result<PathBuf> {
    let resolved = path
        .canonicalize()
        .with_context(|| format!("can't resolve {}", path.display()))?;
    inside_home(resolved, &Home::resolve(home))
}

/// Resolves only the folder that holds `path`, so removing a symlink removes the link itself.
/// With `tmp`, an entry the current user owns inside it may go too.
pub fn removable_entry(path: &Path, home: &Home, tmp: Option<&Tmp>) -> Result<PathBuf> {
    let entry = resolved_entry(path)?;
    match tmp {
        Some(tmp) if tmp.holds(&entry)? => Ok(entry),
        _ => inside_home(entry, home),
    }
}

fn resolved_entry(path: &Path) -> Result<PathBuf> {
    let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
        bail!("can't resolve {}", path.display());
    };
    let folder = folder
        .canonicalize()
        .with_context(|| format!("can't resolve {}", path.display()))?;
    Ok(folder.join(name))
}

fn inside_home(resolved: PathBuf, home: &Home) -> Result<PathBuf> {
    let home = match &home.resolved {
        Some(resolved) => resolved.clone(),
        // Resolving again gives the refusal the cause the first attempt dropped.
        None => home
            .path
            .canonicalize()
            .with_context(|| format!("can't resolve your home folder {}", home.path.display()))?,
    };
    if resolved == home {
        bail!("won't remove your home folder itself");
    }
    if !resolved.starts_with(&home) {
        bail!("won't remove a path {OUTSIDE_HOME}");
    }
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    struct Dirs {
        _dir: tempfile::TempDir,
        home: PathBuf,
        outside: PathBuf,
    }

    fn dirs() -> Dirs {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let home = root.join("home");
        let outside = root.join("outside");
        fs::create_dir_all(home.join("work/feature")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        Dirs {
            _dir: dir,
            home,
            outside,
        }
    }

    fn refusal(path: &Path, home: &Path) -> String {
        format!("{:#}", removable(path, home).unwrap_err())
    }

    #[test]
    fn allows_a_folder_inside_home() {
        let dirs = dirs();
        let path = dirs.home.join("work/feature");

        assert_eq!(removable(&path, &dirs.home).unwrap(), path);
    }

    #[test]
    fn refuses_a_folder_outside_home() {
        let dirs = dirs();

        let error = refusal(&dirs.outside, &dirs.home);

        assert!(error.contains("outside your home folder"), "{error}");
    }

    #[test]
    fn refuses_home_itself() {
        let dirs = dirs();

        let error = refusal(&dirs.home.join("work/.."), &dirs.home);

        assert!(error.contains("home folder itself"), "{error}");
    }

    #[test]
    fn refuses_a_symlink_in_home_that_resolves_outside() {
        let dirs = dirs();
        let link = dirs.home.join("link");
        symlink(&dirs.outside, &link).unwrap();

        let error = refusal(&link, &dirs.home);

        assert!(error.contains("outside your home folder"), "{error}");
    }

    #[test]
    fn an_entry_that_is_a_symlink_resolves_to_the_link_not_its_target() {
        let dirs = dirs();
        let link = dirs.home.join("work/link");
        symlink(dirs.home.join("work/feature"), &link).unwrap();

        assert_eq!(
            removable_entry(&link, &Home::resolve(&dirs.home), None).unwrap(),
            link
        );
    }

    #[test]
    fn an_entry_whose_folder_resolves_outside_home_is_refused() {
        let dirs = dirs();
        fs::create_dir(dirs.outside.join("entry")).unwrap();
        symlink(&dirs.outside, dirs.home.join("elsewhere")).unwrap();

        let error = format!(
            "{:#}",
            removable_entry(
                &dirs.home.join("elsewhere/entry"),
                &Home::resolve(&dirs.home),
                None
            )
            .unwrap_err()
        );

        assert!(error.contains("outside your home folder"), "{error}");
    }

    #[test]
    fn an_entry_that_names_home_is_refused() {
        let dirs = dirs();

        let error = format!(
            "{:#}",
            removable_entry(&dirs.home.join("work/.."), &Home::resolve(&dirs.home), None)
                .unwrap_err()
        );

        assert!(error.contains("can't resolve"), "{error}");
    }

    fn tmp(dirs: &Dirs) -> Tmp {
        let root = dirs.outside.join("tmp");
        fs::create_dir_all(&root).unwrap();
        Tmp {
            root,
            uid: rustix::process::getuid().as_raw(),
            tmpdir: None,
        }
    }

    fn match_refusal(path: &Path, dirs: &Dirs, tmp: &Tmp) -> String {
        format!(
            "{:#}",
            removable_match(path, &Home::resolve(&dirs.home), tmp).unwrap_err()
        )
    }

    #[test]
    fn a_match_inside_home_is_allowed_as_inside_home() {
        let dirs = dirs();
        let tmp = tmp(&dirs);

        let allowed = removable_match(
            &dirs.home.join("work/feature"),
            &Home::resolve(&dirs.home),
            &tmp,
        );

        assert_eq!(allowed.unwrap(), Allowed::InsideHome);
    }

    #[test]
    fn a_match_inside_tmp_that_the_user_owns_is_allowed() {
        let dirs = dirs();
        let tmp = tmp(&dirs);
        let entry = tmp.root.join("claude-501/project/session");
        fs::create_dir_all(&entry).unwrap();

        let allowed = removable_match(&entry, &Home::resolve(&dirs.home), &tmp);

        assert_eq!(allowed.unwrap(), Allowed::InsideTmp { entry });
    }

    #[test]
    fn an_entry_in_tmp_that_holds_a_git_checkout_is_refused() {
        let dirs = dirs();
        let tmp = tmp(&dirs);
        let entry = tmp.root.join("agent");
        fs::create_dir_all(entry.join("worktree")).unwrap();
        fs::write(entry.join("worktree/.git"), "gitdir: /elsewhere\n").unwrap();

        let error = match_refusal(&entry, &dirs, &tmp);

        assert!(error.contains("git checkout"), "{error}");
    }

    #[test]
    fn a_match_inside_a_git_checkout_in_tmp_is_refused() {
        let dirs = dirs();
        let tmp = tmp(&dirs);
        let checkout = tmp.root.join("agent/worktree");
        fs::create_dir_all(checkout.join("results")).unwrap();
        fs::write(checkout.join(".git"), "gitdir: /elsewhere\n").unwrap();

        let error = match_refusal(&checkout.join("results"), &dirs, &tmp);

        assert!(error.contains("git checkout"), "{error}");
    }

    #[test]
    fn tmpdir_an_entry_that_holds_it_and_an_entry_inside_it_are_refused() {
        let dirs = dirs();
        let mut tmp = tmp(&dirs);
        let tmpdir = tmp.root.join("short/tmpdir");
        fs::create_dir_all(tmpdir.join("cache")).unwrap();
        tmp.tmpdir = Some(tmpdir.clone());

        for path in [&tmpdir, &tmp.root.join("short"), &tmpdir.join("cache")] {
            let error = match_refusal(path, &dirs, &tmp);

            assert!(error.contains("$TMPDIR"), "{error}");
        }
    }

    #[test]
    fn tmp_itself_is_refused() {
        let dirs = dirs();
        let tmp = tmp(&dirs);

        let error = match_refusal(&tmp.root, &dirs, &tmp);

        assert!(error.contains("won't remove"), "{error}");
        assert!(error.contains("itself"), "{error}");
    }

    #[test]
    fn a_match_inside_tmp_that_another_user_owns_is_refused() {
        let dirs = dirs();
        let mut tmp = tmp(&dirs);
        let entry = tmp.root.join("theirs");
        fs::create_dir(&entry).unwrap();
        tmp.uid += 1;

        let error = match_refusal(&entry, &dirs, &tmp);

        assert!(error.contains("another user owns"), "{error}");
    }

    #[test]
    fn a_symlink_in_tmp_that_resolves_outside_home_and_tmp_is_refused() {
        let dirs = dirs();
        let tmp = tmp(&dirs);
        let link = tmp.root.join("link");
        symlink(&dirs.outside, &link).unwrap();

        let error = match_refusal(&link, &dirs, &tmp);

        assert!(error.contains("outside your home folder"), "{error}");
    }

    #[test]
    fn a_match_outside_home_and_tmp_is_refused() {
        let dirs = dirs();
        let tmp = tmp(&dirs);

        let error = match_refusal(&dirs.outside, &dirs, &tmp);

        assert!(error.contains("outside your home folder"), "{error}");
    }

    #[test]
    fn the_worktree_rule_takes_no_tmp_exception() {
        let dirs = dirs();
        let entry = tmp(&dirs).root.join("worktree");
        fs::create_dir(&entry).unwrap();

        assert!(refusal(&entry, &dirs.home).contains("outside your home folder"));
    }

    #[test]
    fn allows_a_folder_when_home_is_reached_through_a_symlink() {
        let dirs = dirs();
        let home_link = dirs.outside.join("home-link");
        symlink(&dirs.home, &home_link).unwrap();
        let path = dirs.home.join("work/feature");

        assert_eq!(removable(&path, &home_link).unwrap(), path);
    }
}
