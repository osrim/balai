use std::env;
use std::ffi::{OsStr, OsString};

use anstyle::Style;

/// The variables that decide how balai styles a stream, read once at start.
pub struct Env {
    no_color: Option<OsString>,
    clicolor_force: Option<OsString>,
    clicolor: Option<OsString>,
    term: Option<OsString>,
}

impl Env {
    pub fn from_process() -> Self {
        Self::read(|name| env::var_os(name))
    }

    pub fn read(lookup: impl Fn(&str) -> Option<OsString>) -> Self {
        Self {
            no_color: lookup("NO_COLOR"),
            clicolor_force: lookup("CLICOLOR_FORCE"),
            clicolor: lookup("CLICOLOR"),
            term: lookup("TERM"),
        }
    }

    /// A prompt redraws itself, which a missing or `dumb` terminal type cannot do.
    pub fn can_move_cursor(&self) -> bool {
        self.term
            .as_deref()
            .is_some_and(|term| !term.is_empty() && term != "dumb")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decision {
    pub colour: bool,
}

impl Decision {
    pub const PLAIN: Self = Self { colour: false };

    /// The role's style when colour is on, else no style at all.
    pub fn style(self, role: Style) -> Style {
        if self.colour { role } else { Style::new() }
    }
}

/// The first rule that applies wins.
pub fn decide(env: &Env, is_terminal: bool) -> Decision {
    let set = |value: &Option<OsString>| value.as_deref().is_some_and(|value| !value.is_empty());
    let is = |value: &Option<OsString>, text: &str| value.as_deref() == Some(OsStr::new(text));
    let colour = if set(&env.no_color) {
        false
    } else if set(&env.clicolor_force) && !is(&env.clicolor_force, "0") {
        true
    } else if is(&env.clicolor, "0") || !set(&env.term) || is(&env.term, "dumb") {
        false
    } else {
        is_terminal
    };
    Decision { colour }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TERMINAL: bool = true;
    const PIPE: bool = false;

    fn env(vars: &[(&str, &str)]) -> Env {
        Env::read(|name| {
            vars.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| OsString::from(value))
        })
    }

    fn colour(vars: &[(&str, &str)], is_terminal: bool) -> bool {
        decide(&env(vars), is_terminal).colour
    }

    #[test]
    fn no_color_turns_colour_off_before_any_other_rule() {
        let vars = [
            ("NO_COLOR", "1"),
            ("CLICOLOR_FORCE", "1"),
            ("TERM", "xterm-256color"),
        ];

        assert!(!colour(&vars, TERMINAL));
    }

    #[test]
    fn an_empty_no_color_is_ignored() {
        assert!(colour(&[("NO_COLOR", ""), ("TERM", "xterm")], TERMINAL));
    }

    #[test]
    fn clicolor_force_turns_colour_on_when_piped() {
        assert!(colour(&[("CLICOLOR_FORCE", "1"), ("TERM", "xterm")], PIPE));
    }

    #[test]
    fn clicolor_force_wins_over_clicolor_0_and_a_dumb_terminal() {
        let vars = [("CLICOLOR_FORCE", "1"), ("CLICOLOR", "0"), ("TERM", "dumb")];

        assert!(colour(&vars, PIPE));
    }

    #[test]
    fn clicolor_force_0_does_not_force() {
        assert!(!colour(&[("CLICOLOR_FORCE", "0"), ("TERM", "xterm")], PIPE));
    }

    #[test]
    fn an_empty_clicolor_force_does_not_force() {
        assert!(!colour(&[("CLICOLOR_FORCE", ""), ("TERM", "xterm")], PIPE));
    }

    #[test]
    fn clicolor_0_turns_colour_off_on_a_terminal() {
        assert!(!colour(&[("CLICOLOR", "0"), ("TERM", "xterm")], TERMINAL));
    }

    #[test]
    fn an_unset_or_empty_term_turns_colour_off() {
        assert!(!colour(&[], TERMINAL));
        assert!(!colour(&[("TERM", "")], TERMINAL));
    }

    #[test]
    fn a_dumb_terminal_has_no_colour() {
        assert!(!colour(&[("TERM", "dumb")], TERMINAL));
    }

    #[test]
    fn clicolor_1_does_not_colour_a_dumb_terminal() {
        assert!(!colour(&[("CLICOLOR", "1"), ("TERM", "dumb")], TERMINAL));
    }

    #[test]
    fn ci_does_not_colour_a_dumb_terminal_or_a_pipe() {
        assert!(!colour(&[("CI", "true"), ("TERM", "dumb")], TERMINAL));
        assert!(!colour(&[("CI", "true"), ("TERM", "xterm")], PIPE));
    }

    #[test]
    fn a_stream_that_is_not_a_terminal_has_no_colour() {
        assert!(!colour(&[("TERM", "xterm-256color")], PIPE));
    }

    #[test]
    fn a_terminal_has_colour_otherwise() {
        assert!(colour(&[("TERM", "xterm-256color")], TERMINAL));
        assert!(colour(&[("CLICOLOR", "1"), ("TERM", "xterm")], TERMINAL));
    }

    #[test]
    fn only_a_named_terminal_other_than_dumb_can_move_the_cursor() {
        assert!(env(&[("TERM", "xterm-256color")]).can_move_cursor());
        assert!(!env(&[("TERM", "dumb")]).can_move_cursor());
        assert!(!env(&[("TERM", "")]).can_move_cursor());
        assert!(!env(&[]).can_move_cursor());
    }

    #[test]
    fn a_plain_decision_drops_the_style() {
        let bold = Style::new().bold();

        assert_eq!(Decision::PLAIN.style(bold), Style::new());
        assert_eq!(Decision { colour: true }.style(bold), bold);
    }
}
