use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

const EXAMPLE: &str = r#"roots = ["~/projects"]

[worktrees]
idle_days = 3"#;

#[derive(Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub roots: Vec<PathBuf>,
    #[serde(default)]
    pub worktrees: Worktrees,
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

pub fn load() -> Result<Config> {
    let home = env::home_dir().context("can't find your home folder")?;
    read(
        &path(env::var_os("XDG_CONFIG_HOME").as_deref(), &home),
        &home,
    )
}

pub fn path(xdg_config_home: Option<&OsStr>, home: &Path) -> PathBuf {
    let config_home = xdg_config_home
        .map(Path::new)
        .filter(|dir| dir.is_absolute())
        .map_or_else(|| home.join(".config"), Path::to_path_buf);
    config_home.join("balai").join("config.toml")
}

pub fn read(path: &Path, home: &Path) -> Result<Config> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => bail!(
            "balai has no config at {}. Create it with the folders that hold your projects, for example:\n\n{EXAMPLE}",
            path.display()
        ),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("can't read the config at {}", path.display()));
        }
    };
    let mut config: Config =
        toml::from_str(&text).with_context(|| format!("invalid config at {}", path.display()))?;
    for root in &mut config.roots {
        let expanded = expand_tilde(root, home);
        if !expanded.is_absolute() {
            bail!(
                "invalid config at {}: the root {:?} is not an absolute path. Start it with / or ~/",
                path.display(),
                root.display().to_string()
            );
        }
        *root = expanded;
    }
    Ok(config)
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

            assert!(error.contains(&format!("\"{root}\"")), "{error}");
            assert!(error.contains(&path.display().to_string()), "{error}");
        }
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
    fn read_names_the_path_and_shows_an_example_when_the_file_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");

        let error = error_text(&read(&path, Path::new(HOME)).unwrap_err());

        assert!(error.contains(&path.display().to_string()), "{error}");
        assert!(error.contains(EXAMPLE), "{error}");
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

        assert!(error.contains("roots"), "{error}");
    }
}
