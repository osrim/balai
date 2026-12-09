use std::fmt;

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

/// An error as balai prints it on stderr: `error:`, its causes, then any `hint:`.
pub struct Report<'a>(pub &'a anyhow::Error);

impl Render for Report<'_> {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        let fail = decision.style(style::FAIL);
        writeln!(f, "{fail}error:{fail:#} {}", self.0)?;
        let mut causes = self.0.chain().skip(1).peekable();
        if causes.peek().is_some() {
            writeln!(f, "Caused by:")?;
        }
        for cause in causes {
            for line in cause.to_string().lines() {
                if line.is_empty() {
                    writeln!(f)?;
                } else {
                    writeln!(f, "  {line}")?;
                }
            }
        }
        if let Some(hinted) = self
            .0
            .chain()
            .find_map(|cause| cause.downcast_ref::<Hinted>())
        {
            let muted = decision.style(style::MUTED);
            writeln!(f, "{muted}hint:{muted:#} {}", hinted.hint)?;
        }
        Ok(())
    }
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
        let error = anyhow!("TOML parse error at line 1\n  |\n1 | x\n\nunknown field\n")
            .context("can't parse")
            .context("invalid config at ~/.config/balai/config.toml");

        assert_eq!(
            plain(&error),
            "error: invalid config at ~/.config/balai/config.toml\n\
             Caused by:\n  \
             can't parse\n  \
             TOML parse error at line 1\n    \
             |\n  \
             1 | x\n\
             \n  \
             unknown field\n"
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
