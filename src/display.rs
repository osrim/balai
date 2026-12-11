use std::path::Path;

use console::measure_text_width;

pub fn count(n: usize, noun: &str) -> String {
    plural(n, noun, &format!("{noun}s"))
}

pub fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

/// `a`, `a and b`, or `a, b and c`.
/// `text` with its first letter in upper case.
pub fn sentence_case(text: &str) -> String {
    let mut letters = text.chars();
    letters
        .next()
        .map(|first| first.to_uppercase().chain(letters).collect())
        .unwrap_or_default()
}

pub fn join_and(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [only] => only.clone(),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    }
}

/// Each row's cells in aligned columns, two spaces apart, leaving out columns with no text.
pub fn columns<const N: usize>(rows: &[[String; N]]) -> Vec<String> {
    let widths: Vec<usize> = (0..N)
        .map(|column| {
            rows.iter()
                .map(|cells| measure_text_width(&cells[column]))
                .max()
                .unwrap_or_default()
        })
        .collect();
    rows.iter()
        .map(|cells| {
            let text = cells
                .iter()
                .zip(&widths)
                .filter(|(_, width)| **width > 0)
                .map(|(cell, width)| {
                    format!("{cell}{}", " ".repeat(width - measure_text_width(cell)))
                })
                .collect::<Vec<_>>()
                .join("  ");
            text.trim_end().to_owned()
        })
        .collect()
}

/// `infra`, `infra and webapp`, or `infra, webapp and 10 more`.
pub fn two_and_more(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [only] => only.clone(),
        [first, second] => format!("{first} and {second}"),
        [first, second, rest @ ..] => format!("{first}, {second} and {} more", rest.len()),
    }
}

/// `items` as the units of a list, each followed by a comma but the last.
pub fn comma_separated(items: &[String]) -> Vec<String> {
    let last = items.len().saturating_sub(1);
    items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            if index == last {
                item.clone()
            } else {
                format!("{item},")
            }
        })
        .collect()
}

/// Lines of at most `width` terminal columns, broken at spaces; a longer word keeps a line to itself.
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    wrap_hanging(text, width, 0)
}

/// `wrap`, with every line after the first indented by `indent` spaces within the `width`.
pub fn wrap_hanging(text: &str, width: usize, indent: usize) -> Vec<String> {
    wrap_units(
        text.split(' ').filter(|word| !word.is_empty()),
        width,
        indent,
    )
}

/// `wrap_hanging` over units joined by single spaces, each kept whole on one line.
pub fn wrap_units<'a>(
    units: impl IntoIterator<Item = &'a str>,
    width: usize,
    indent: usize,
) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for word in units {
        match lines.last_mut() {
            Some(line) if measure_text_width(line) + 1 + measure_text_width(word) <= width => {
                line.push(' ');
                line.push_str(word);
            }
            None => lines.push(word.to_owned()),
            Some(_) => lines.push(format!("{:indent$}{word}", "")),
        }
    }
    lines
}

/// `word` in pieces of at most `width` terminal columns, each at least one character.
pub fn split_to_width(word: &str, width: usize) -> Vec<String> {
    let mut pieces: Vec<String> = Vec::new();
    for c in word.chars() {
        match pieces.last_mut() {
            Some(piece)
                if measure_text_width(piece) + measure_text_width(c.encode_utf8(&mut [0; 4]))
                    <= width =>
            {
                piece.push(c);
            }
            _ => pieces.push(c.to_string()),
        }
    }
    pieces
}

pub fn folder(path: &Path, home: &Path) -> String {
    escaped(&match path.strip_prefix(home) {
        Ok(inside) if !inside.as_os_str().is_empty() => format!("~/{}", inside.display()),
        _ => path.display().to_string(),
    })
}

/// The path from `~/` inside the home folder, as a scan folder in the config.
// shortcut: a TOML string holds only UTF-8, so a path that isn't UTF-8 is written lossily.
pub fn tilde(path: &Path, home: &Path) -> String {
    match path.strip_prefix(home) {
        Ok(inside) if inside.as_os_str().is_empty() => "~".to_owned(),
        Ok(inside) => format!("~/{}", inside.display()),
        Err(_) => path.display().to_string(),
    }
}

/// `folder` as one word that a POSIX shell reads back as the path.
pub fn shell_folder(path: &Path, home: &Path) -> String {
    let folder = folder(path, home);
    match folder.strip_prefix("~/") {
        Some(inside) => format!("~/{}", shell_word(inside)),
        None => shell_word(&folder),
    }
}

/// `text` as one POSIX shell word, single-quoted unless every character is plain.
pub fn shell_word(text: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "/._-+=:,@%".contains(c);
    if !text.is_empty() && text.chars().all(plain) {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', r"'\''"))
    }
}

/// The lines of a tool's output that hold text, without trailing spaces.
pub fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .map(str::trim_end)
        .filter(|line| !line.is_empty())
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

/// `escaped`, line by line, so text keeps its line breaks.
pub fn escaped_lines(text: &str) -> String {
    text.split('\n').map(escaped).collect::<Vec<_>>().join("\n")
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
        escaped(&name.to_string_lossy())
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
    fn counts_a_noun_with_its_own_plural() {
        assert_eq!(plural(1, "branch", "branches"), "1 branch");
        assert_eq!(plural(4, "branch", "branches"), "4 branches");
        assert_eq!(plural(0, "repository", "repositories"), "0 repositories");
    }

    #[test]
    fn joins_two_items_with_and_and_more_with_commas_first() {
        let items = |texts: &[&str]| {
            texts
                .iter()
                .map(|&text| text.to_owned())
                .collect::<Vec<_>>()
        };

        assert_eq!(join_and(&items(&["a"])), "a");
        assert_eq!(join_and(&items(&["a", "b"])), "a and b");
        assert_eq!(join_and(&items(&["a", "b", "c"])), "a, b and c");
    }

    #[test]
    fn wraps_at_spaces_within_the_width() {
        assert_eq!(
            wrap("fetch failed, pull request #74 closed without merging", 45),
            ["fetch failed, pull request #74 closed without", "merging"]
        );
        assert_eq!(wrap("fits", 4), ["fits"]);
        assert!(wrap("", 10).is_empty());
    }

    #[test]
    fn indents_every_line_after_the_first_within_the_width() {
        assert_eq!(
            wrap_hanging("one two three four", 10, 2),
            ["one two", "  three", "  four"]
        );
    }

    #[test]
    fn wraps_wide_characters_by_terminal_columns() {
        assert_eq!(wrap("修正 機能 ab", 9), ["修正 機能", "ab"]);
    }

    #[test]
    fn keeps_a_word_longer_than_the_width_whole() {
        assert_eq!(wrap("a verylongword b", 4), ["a", "verylongword", "b"]);
    }

    #[test]
    fn splits_a_word_into_pieces_within_the_width() {
        assert_eq!(split_to_width("abcdefg", 3), ["abc", "def", "g"]);
        assert_eq!(split_to_width("修正機能", 5), ["修正", "機能"]);
        assert_eq!(split_to_width("ab", 0), ["a", "b"]);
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
    fn a_shell_reads_a_folder_written_as_a_shell_word_back_as_the_path() {
        for path in [
            "/Users/dev/projects/infra",
            "/Users/dev/team projects/o'brien app",
            "/Users/dev/café/$HOME `id`",
            "/Volumes/my work/app",
        ] {
            let shell = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(format!(
                    "printf %s {}",
                    shell_folder(Path::new(path), Path::new(HOME))
                ))
                .env("HOME", HOME)
                .output()
                .unwrap();

            assert_eq!(String::from_utf8_lossy(&shell.stdout), path);
        }
        assert_eq!(
            shell_folder(Path::new("/Users/dev/team projects/app"), Path::new(HOME)),
            "~/'team projects/app'"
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
    fn escapes_control_characters_in_a_repository_s_folder_name() {
        let repo = Path::new("/Users/dev/projects/ba\u{1b}[2Jlai");

        assert_eq!(
            repository(repo, &[repo], Path::new(HOME)),
            "ba\\u{1b}[2Jlai"
        );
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
