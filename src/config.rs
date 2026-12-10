use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use serde::Deserialize;

use crate::display;
use crate::error::Hinted;

const CREATE_HINT: &str = r#"create it with the folders that hold your projects, for example:

    roots = ["~/projects"]

    [worktrees]
    idle_days = 3"#;

#[derive(Debug, PartialEq)]
pub struct Config {
    pub roots: Vec<PathBuf>,
    pub worktrees: Worktrees,
    pub targets: Targets,
}

/// The file as written, where a missing `roots` is an error balai words itself.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    roots: Option<Vec<PathBuf>>,
    #[serde(default)]
    worktrees: Worktrees,
    #[serde(default)]
    targets: Targets,
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Worktrees {
    pub idle_days: u32,
}

impl Default for Worktrees {
    fn default() -> Self {
        Self { idle_days: 3 }
    }
}

/// The `[targets.<name>]` tables, one per target.
#[derive(Debug, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Targets {
    #[serde(rename = "worktrunk-trash")]
    pub worktrunk_trash: Switch,
}

/// A built-in target's table, where `enabled = false` turns the target off.
#[derive(Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Switch {
    pub enabled: bool,
}

impl Default for Switch {
    fn default() -> Self {
        Self { enabled: true }
    }
}

pub fn path(xdg_config_home: Option<&OsStr>, home: &Path) -> PathBuf {
    let config_home = xdg_config_home
        .map(Path::new)
        .filter(|dir| dir.is_absolute())
        .map_or_else(|| home.join(".config"), Path::to_path_buf);
    config_home.join("balai").join("config.toml")
}

pub fn read(path: &Path, home: &Path) -> Result<Config> {
    let shown = display::folder(path, home);
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            bail!(Hinted::new(
                format!("balai has no config at {shown}"),
                CREATE_HINT
            ));
        }
        Err(error) => {
            bail!(Hinted::new(
                format!("can't read the config at {shown}\n{error}"),
                "check that it is a UTF-8 text file you can read",
            ));
        }
    };
    let file: File = toml::from_str(&text).map_err(|error| {
        Hinted::new(
            format!("invalid config at {shown}\n{error}"),
            "fix the line shown",
        )
    })?;
    let Some(roots) = file.roots else {
        bail!(Hinted::new(
            format!("the config at {shown} has no roots key"),
            r#"list the folders that hold your projects: roots = ["~/projects"]"#,
        ));
    };
    let roots = roots
        .into_iter()
        .map(|root| {
            let expanded = expand_tilde(&root, home);
            if !expanded.is_absolute() {
                bail!(Hinted::new(
                    format!("a root in {shown} is not absolute: {}", root.display()),
                    "start it with / or ~/",
                ));
            }
            Ok(expanded)
        })
        .collect::<Result<_>>()?;
    Ok(Config {
        roots,
        worktrees: file.worktrees,
        targets: file.targets,
    })
}

fn expand_tilde(path: &Path, home: &Path) -> PathBuf {
    match path.strip_prefix("~") {
        Ok(rest) => home.join(rest),
        Err(_) => path.to_path_buf(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{assert_error_screen, plain_report};
    use std::fs;

    const HOME: &str = "/Users/someone";

    fn write_config(text: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, text).unwrap();
        (dir, path)
    }

    fn error_text(error: &anyhow::Error) -> String {
        format!("{error:#}")
    }

    #[test]
    fn path_defaults_to_dot_config_in_home() {
        assert_eq!(
            path(None, Path::new(HOME)),
            Path::new("/Users/someone/.config/balai/config.toml")
        );
    }

    #[test]
    fn path_uses_xdg_config_home_when_set() {
        assert_eq!(
            path(Some(OsStr::new("/elsewhere")), Path::new(HOME)),
            Path::new("/elsewhere/balai/config.toml")
        );
    }

    #[test]
    fn path_ignores_an_empty_xdg_config_home() {
        assert_eq!(
            path(Some(OsStr::new("")), Path::new(HOME)),
            Path::new("/Users/someone/.config/balai/config.toml")
        );
    }

    #[test]
    fn path_ignores_a_relative_xdg_config_home() {
        assert_eq!(
            path(Some(OsStr::new("relative")), Path::new(HOME)),
            Path::new("/Users/someone/.config/balai/config.toml")
        );
    }

    #[test]
    fn read_expands_tilde_in_roots() {
        let (_dir, path) = write_config(r#"roots = ["~", "~/projects", "/srv/code"]"#);

        let config = read(&path, Path::new(HOME)).unwrap();

        assert_eq!(
            config.roots,
            [
                PathBuf::from("/Users/someone"),
                PathBuf::from("/Users/someone/projects"),
                PathBuf::from("/srv/code"),
            ]
        );
    }

    #[test]
    fn read_rejects_a_relative_root() {
        for root in ["projects", "~other/x", ""] {
            let (_dir, path) = write_config(&format!("roots = [\"/srv/code\", \"{root}\"]"));

            let error = error_text(&read(&path, Path::new(HOME)).unwrap_err());

            assert_eq!(
                error,
                format!("a root in {} is not absolute: {root}", path.display())
            );
        }
    }

    /// A home folder holding `text` as its config, and the config's path.
    fn config_in_home(text: Option<&str>) -> (tempfile::TempDir, PathBuf) {
        let home = tempfile::tempdir().unwrap();
        let path = path(None, home.path());
        if let Some(text) = text {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
        }
        (home, path)
    }

    #[test]
    fn a_missing_config_renders_as_screen_26() {
        let (home, path) = config_in_home(None);

        let error = read(&path, home.path()).unwrap_err();

        assert_error_screen("error-26-no-config.txt", &error);
    }

    #[test]
    fn an_invalid_config_renders_as_screen_27() {
        let (home, path) = config_in_home(Some(
            "roots = [\"~/projects\"]\n\n[worktrees]\nidle_day = 3\n",
        ));

        let error = read(&path, home.path()).unwrap_err();

        assert_error_screen("error-27-config-invalid.txt", &error);
    }

    #[test]
    fn a_syntax_error_renders_as_screen_27() {
        let (home, path) = config_in_home(Some(
            "roots = [\"~/projects\"\n\n[worktrees]\nidle_days = 3\n",
        ));

        let error = read(&path, home.path()).unwrap_err();

        assert_error_screen("error-27-config-syntax.txt", &error);
    }

    #[test]
    fn an_unreadable_config_shows_the_reason_under_the_error_then_a_hint() {
        let (home, path) = config_in_home(None);
        fs::create_dir_all(&path).unwrap();

        let error = read(&path, home.path()).unwrap_err();

        assert_eq!(
            plain_report(&error),
            "error: can't read the config at ~/.config/balai/config.toml\n  \
             Is a directory (os error 21)\n\
             hint: check that it is a UTF-8 text file you can read\n"
        );
    }

    #[test]
    fn a_config_without_roots_renders_as_screen_28() {
        let (home, path) = config_in_home(Some("[worktrees]\nidle_days = 3\n"));

        let error = read(&path, home.path()).unwrap_err();

        assert_error_screen("error-28-no-roots.txt", &error);
    }

    #[test]
    fn a_relative_root_renders_as_screen_28() {
        let (home, path) = config_in_home(Some("roots = [\"projects\"]\n"));

        let error = read(&path, home.path()).unwrap_err();

        assert_error_screen("error-28-relative-root.txt", &error);
    }

    #[test]
    fn a_relative_root_with_an_escape_sequence_is_escaped_in_the_error() {
        let (home, path) = config_in_home(Some("roots = [\"projects\\u001b[2J\"]\n"));

        let error = read(&path, home.path()).unwrap_err();

        assert_eq!(
            plain_report(&error),
            "error: a root in ~/.config/balai/config.toml is not absolute: projects\\u{1b}[2J\n\
             hint: start it with / or ~/\n"
        );
    }

    #[test]
    fn a_syntax_error_on_a_line_with_an_escape_sequence_shows_it_escaped() {
        let (home, path) = config_in_home(Some("roots = [\"~/projects\x1b[2J\"\n"));

        let shown = plain_report(&read(&path, home.path()).unwrap_err());

        assert!(shown.contains("~/projects\\u{1b}[2J"), "{shown}");
        assert!(!shown.contains('\x1b'), "{shown:?}");
    }

    #[test]
    fn read_defaults_idle_days_to_three() {
        let (_dir, path) = write_config(r#"roots = ["/srv/code"]"#);

        assert_eq!(read(&path, Path::new(HOME)).unwrap().worktrees.idle_days, 3);
    }

    #[test]
    fn read_defaults_idle_days_in_an_empty_worktrees_table() {
        let (_dir, path) = write_config("roots = []\n\n[worktrees]\n");

        assert_eq!(read(&path, Path::new(HOME)).unwrap().worktrees.idle_days, 3);
    }

    #[test]
    fn read_takes_idle_days_from_the_worktrees_table() {
        let (_dir, path) = write_config("roots = []\n\n[worktrees]\nidle_days = 7\n");

        assert_eq!(read(&path, Path::new(HOME)).unwrap().worktrees.idle_days, 7);
    }

    #[test]
    fn the_worktrunk_trash_target_is_on_by_default() {
        let (_dir, path) = write_config("roots = []\n");

        assert!(
            read(&path, Path::new(HOME))
                .unwrap()
                .targets
                .worktrunk_trash
                .enabled
        );
    }

    #[test]
    fn enabled_false_turns_the_worktrunk_trash_target_off() {
        let (_dir, path) =
            write_config("roots = []\n\n[targets.worktrunk-trash]\nenabled = false\n");

        assert!(
            !read(&path, Path::new(HOME))
                .unwrap()
                .targets
                .worktrunk_trash
                .enabled
        );
    }

    #[test]
    fn an_unknown_key_in_a_target_table_is_an_error_that_names_it() {
        let (_dir, path) =
            write_config("roots = []\n\n[targets.worktrunk-trash]\nenable = false\n");

        let error = error_text(&read(&path, Path::new(HOME)).unwrap_err());

        assert!(error.contains("line 4"), "{error}");
        assert!(error.contains("unknown field `enable`"), "{error}");
    }

    #[test]
    fn an_unknown_target_is_an_error_that_names_it() {
        let (_dir, path) = write_config("roots = []\n\n[targets.trash]\nenabled = false\n");

        let error = error_text(&read(&path, Path::new(HOME)).unwrap_err());

        assert!(error.contains("unknown field `trash`"), "{error}");
    }

    #[test]
    fn read_points_at_a_syntax_error() {
        let (_dir, path) = write_config("roots = [\"~/projects\"\n");

        let error = error_text(&read(&path, Path::new(HOME)).unwrap_err());

        assert!(error.contains(&path.display().to_string()), "{error}");
        assert!(error.contains("line 1"), "{error}");
    }

    #[test]
    fn read_points_at_a_wrong_type() {
        let (_dir, path) = write_config("roots = []\n\n[worktrees]\nidle_days = \"three\"\n");

        let error = error_text(&read(&path, Path::new(HOME)).unwrap_err());

        assert!(error.contains("line 4"), "{error}");
        assert!(error.contains("idle_days"), "{error}");
    }

    #[test]
    fn read_rejects_an_unknown_key() {
        let (_dir, path) = write_config("roots = []\nidle_days = 3\n");

        let error = error_text(&read(&path, Path::new(HOME)).unwrap_err());

        assert!(error.contains("idle_days"), "{error}");
    }

    #[test]
    fn read_requires_roots() {
        let (_dir, path) = write_config("[worktrees]\nidle_days = 3\n");

        let error = error_text(&read(&path, Path::new(HOME)).unwrap_err());

        assert!(error.ends_with("has no roots key"), "{error}");
        assert!(!error.contains("TOML parse error"), "{error}");
    }
}
