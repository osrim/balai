use std::fmt;

use crate::display;
use crate::screen::Render;
use crate::style;
use crate::term::Decision;

/// An error whose remedy balai prints on its own `hint:` line.
#[derive(Debug)]
pub struct Hinted {
    message: String,
    hint: String,
}

impl Hinted {
    pub fn new(message: impl Into<String>, hint: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            hint: hint.into(),
        }
    }
}

impl fmt::Display for Hinted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Hinted {}

/// An error as balai prints it on stderr: `error:` and the message, its causes, then any `hint:`.
pub struct Report<'a>(pub &'a anyhow::Error);

impl Render for Report<'_> {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        let fail = decision.style(style::FAIL);
        let message = display::escaped_lines(&self.0.to_string());
        let (first, rest) = message.split_once('\n').unwrap_or((&message, ""));
        writeln!(f, "{fail}error:{fail:#} {first}")?;
        write_indented(f, rest)?;
        let mut causes = self.0.chain().skip(1).peekable();
        if causes.peek().is_some() {
            writeln!(f, "Caused by:")?;
        }
        for cause in causes {
            write_indented(f, &display::escaped_lines(&cause.to_string()))?;
        }
        if let Some(hinted) = self
            .0
            .chain()
            .find_map(|cause| cause.downcast_ref::<Hinted>())
        {
            let muted = decision.style(style::MUTED);
            let hint = display::escaped_lines(&hinted.hint);
            writeln!(f, "{muted}hint:{muted:#} {hint}")?;
        }
        Ok(())
    }
}

fn write_indented(f: &mut fmt::Formatter<'_>, text: &str) -> fmt::Result {
    for line in text.lines() {
        if line.is_empty() {
            writeln!(f)?;
        } else {
            writeln!(f, "  {line}")?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screen::Styled;
    use crate::test_support::{STYLED, sgr_codes, strip};
    use anyhow::anyhow;

    fn plain(error: &anyhow::Error) -> String {
        Styled::new(&Report(error), Decision::PLAIN).to_string()
    }

    #[test]
    fn an_error_without_causes_is_one_labelled_line() {
        assert_eq!(
            plain(&anyhow!("can't find your home folder")),
            "error: can't find your home folder\n"
        );
    }

    #[test]
    fn causes_follow_under_caused_by_indented_two() {
        let error = anyhow!("first\n  nested\n\nlast\n")
            .context("can't open the lock file ~/.local/state/balai/lock")
            .context("can't start");

        assert_eq!(
            plain(&error),
            "error: can't start\n\
             Caused by:\n  \
             can't open the lock file ~/.local/state/balai/lock\n  \
             first\n    \
             nested\n\
             \n  \
             last\n"
        );
    }

    #[test]
    fn the_message_continues_indented_two_under_the_error_label() {
        let error = anyhow!(Hinted::new(
            "invalid config at ~/.config/balai/config.toml\n\
             TOML parse error at line 1\n  |\n1 | x\n\nunknown field\n",
            "fix the line shown",
        ));

        assert_eq!(
            plain(&error),
            "error: invalid config at ~/.config/balai/config.toml\n  \
             TOML parse error at line 1\n    \
             |\n  \
             1 | x\n\
             \n  \
             unknown field\n\
             hint: fix the line shown\n"
        );
    }

    #[test]
    fn a_hint_is_its_own_line_after_the_error() {
        let error = anyhow!(Hinted::new(
            "another balai run is in progress",
            "wait for it to finish, then run balai clean again"
        ));

        assert_eq!(
            plain(&error),
            "error: another balai run is in progress\n\
             hint: wait for it to finish, then run balai clean again\n"
        );
    }

    #[test]
    fn a_hint_under_a_context_still_shows_after_the_causes() {
        let error = anyhow!(Hinted::new("the lock is held", "wait")).context("can't start");

        assert_eq!(
            plain(&error),
            "error: can't start\nCaused by:\n  the lock is held\nhint: wait\n"
        );
    }

    #[test]
    fn control_characters_in_the_message_causes_and_hint_are_escaped_and_line_breaks_kept() {
        let error = anyhow!(Hinted::new(
            "can't read /tmp/a\x1b[2J\nsecond\tline",
            "remove ~/b\x1b[2J\n  then run balai again",
        ))
        .context("can't open /tmp/c\x1b[2J");

        assert_eq!(
            plain(&error),
            "error: can't open /tmp/c\\u{1b}[2J\n\
             Caused by:\n  \
             can't read /tmp/a\\u{1b}[2J\n  \
             second\\tline\n\
             hint: remove ~/b\\u{1b}[2J\n  then run balai again\n"
        );
    }

    #[test]
    fn only_the_error_label_is_red_and_the_hint_label_faint() {
        let error = anyhow!(Hinted::new("no config", "create it"));

        let styled = Styled::new(&Report(&error), STYLED).to_string();

        assert!(
            styled.starts_with("\x1b[31merror:\x1b[0m no config\n"),
            "{styled:?}"
        );
        assert!(
            styled.ends_with("\x1b[2mhint:\x1b[0m create it\n"),
            "{styled:?}"
        );
        assert_eq!(sgr_codes(&styled), ["31", "0", "2", "0"]);
        assert_eq!(strip(&styled), plain(&error));
    }
}
