use std::path::Path;

pub fn count(n: usize, noun: &str) -> String {
    if n == 1 {
        format!("1 {noun}")
    } else {
        format!("{n} {noun}s")
    }
}

pub fn folder(path: &Path, home: &Path) -> String {
    escaped(&match path.strip_prefix(home) {
        Ok(inside) if !inside.as_os_str().is_empty() => format!("~/{}", inside.display()),
        _ => path.display().to_string(),
    })
}

/// Writes control characters as escapes, so a name with a line break stays on one row.
pub fn escaped(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_control() {
                c.escape_debug().to_string()
            } else {
                c.to_string()
            }
        })
        .collect()
}

pub fn branch(name: Option<&str>) -> &str {
    name.unwrap_or("(detached HEAD)")
}

/// A repository as the live line names it.
pub fn folder_name(repo: &Path) -> String {
    escaped(
        &repo
            .file_name()
            .unwrap_or(repo.as_os_str())
            .to_string_lossy(),
    )
}

/// The main checkout's folder name, or its `~/` path when another repository shares that name.
pub fn repository(repo: &Path, repositories: &[&Path], home: &Path) -> String {
    let name = repo.file_name().unwrap_or(repo.as_os_str());
    let shared = repositories
        .iter()
        .any(|other| *other != repo && other.file_name() == Some(name));
    if shared {
        folder(repo, home)
    } else {
        name.to_string_lossy().into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOME: &str = "/Users/dev";

    #[test]
    fn counts_without_a_plural_marker() {
        assert_eq!(count(0, "file"), "0 files");
        assert_eq!(count(1, "file"), "1 file");
        assert_eq!(count(2, "commit"), "2 commits");
    }

    #[test]
    fn writes_a_folder_under_home_from_the_tilde() {
        let path = Path::new("/Users/dev/worktrees/app/t3-1dda59de");

        assert_eq!(folder(path, Path::new(HOME)), "~/worktrees/app/t3-1dda59de");
    }

    #[test]
    fn keeps_a_folder_outside_home_and_home_itself_in_full() {
        let home = Path::new(HOME);

        assert_eq!(
            folder(Path::new("/Volumes/work/app"), home),
            "/Volumes/work/app"
        );
        assert_eq!(
            folder(Path::new("/Users/devops/app"), home),
            "/Users/devops/app"
        );
        assert_eq!(folder(home, home), HOME);
    }

    #[test]
    fn escapes_control_characters_in_a_folder() {
        let path = Path::new("/Users/dev/new\nline\tfolder\u{1b}[31m");

        assert_eq!(
            folder(path, Path::new(HOME)),
            "~/new\\nline\\tfolder\\u{1b}[31m"
        );
    }

    #[test]
    fn labels_a_detached_head() {
        assert_eq!(branch(Some("feature")), "feature");
        assert_eq!(branch(None), "(detached HEAD)");
    }

    #[test]
    fn names_a_repository_by_its_folder() {
        let balai = Path::new("/Users/dev/projects/balai");
        let infra = Path::new("/Users/dev/projects/infra");

        assert_eq!(repository(balai, &[balai, infra], Path::new(HOME)), "balai");
    }

    #[test]
    fn names_two_repositories_that_share_a_folder_name_by_their_paths() {
        let mine = Path::new("/Users/dev/projects/app");
        let work = Path::new("/Users/dev/work/app");
        let repositories = [mine, work];

        assert_eq!(
            repository(mine, &repositories, Path::new(HOME)),
            "~/projects/app"
        );
        assert_eq!(
            repository(work, &repositories, Path::new(HOME)),
            "~/work/app"
        );
    }
}
