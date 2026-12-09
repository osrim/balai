use std::env;
use std::ffi::{OsStr, OsString};

use anstyle::Style;

use crate::style::Glyph;

/// The variables that decide how balai styles a stream, read once at start.
pub struct Env {
    no_color: Option<OsString>,
    clicolor_force: Option<OsString>,
    clicolor: Option<OsString>,
    term: Option<OsString>,
    lc_all: Option<OsString>,
    lc_ctype: Option<OsString>,
    lang: Option<OsString>,
    columns: Option<OsString>,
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
            lc_all: lookup("LC_ALL"),
            lc_ctype: lookup("LC_CTYPE"),
            lang: lookup("LANG"),
            columns: lookup("COLUMNS"),
        }
    }

    /// A prompt redraws itself, which a missing or `dumb` terminal type cannot do.
    pub fn can_move_cursor(&self) -> bool {
        self.term_is_set() && self.term.as_deref() != Some(OsStr::new("dumb"))
    }

    pub fn term_is_set(&self) -> bool {
        self.term.as_deref().is_some_and(|term| !term.is_empty())
    }

    /// The terminal's columns when stdout is one, else a positive `COLUMNS`, else 80.
    pub fn width(&self, terminal_columns: Option<u16>) -> usize {
        terminal_columns
            .filter(|&columns| columns > 0)
            .map(usize::from)
            .or_else(|| {
                self.columns
                    .as_deref()?
                    .to_str()?
                    .parse()
                    .ok()
                    .filter(|&columns| columns > 0)
            })
            .unwrap_or(80)
    }

    fn has_utf8_locale(&self) -> bool {
        [&self.lc_all, &self.lc_ctype, &self.lang]
            .into_iter()
            .flatten()
            .find(|value| !value.is_empty())
            .is_some_and(|locale| {
                let locale = locale.to_string_lossy().to_ascii_lowercase();
                locale.contains("utf-8") || locale.contains("utf8")
            })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decision {
    pub colour: bool,
    pub unicode: bool,
}

impl Decision {
    #[cfg(test)]
    pub const PLAIN: Self = Self {
        colour: false,
        unicode: false,
    };

    pub fn glyph(self, glyph: Glyph) -> &'static str {
        if self.unicode {
            glyph.unicode
        } else {
            glyph.ascii
        }
    }

    /// The role's style when colour is on, else no style at all.
    pub fn style(self, role: Style) -> Style {
        if self.colour { role } else { Style::new() }
    }
}

/// For colour, the first rule that applies wins.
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
    Decision {
        colour,
        unicode: is_terminal && env.can_move_cursor() && env.has_utf8_locale(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TERMINAL: bool = true;
    const PIPE: bool = false;
    const COLOUR: Decision = Decision {
        colour: true,
        unicode: false,
    };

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

    fn unicode(vars: &[(&str, &str)], is_terminal: bool) -> bool {
        decide(&env(vars), is_terminal).unicode
    }

    const XTERM: (&str, &str) = ("TERM", "xterm-256color");

    #[test]
    fn the_width_is_the_terminal_width_first() {
        assert_eq!(env(&[("COLUMNS", "100")]).width(Some(120)), 120);
    }

    #[test]
    fn the_width_is_a_positive_columns_off_a_terminal() {
        assert_eq!(env(&[("COLUMNS", "100")]).width(None), 100);
        assert_eq!(env(&[("COLUMNS", "100")]).width(Some(0)), 100);
    }

    #[test]
    fn the_width_is_80_without_a_usable_columns() {
        assert_eq!(env(&[]).width(None), 80);
        assert_eq!(env(&[("COLUMNS", "0")]).width(None), 80);
        assert_eq!(env(&[("COLUMNS", "-5")]).width(None), 80);
        assert_eq!(env(&[("COLUMNS", "wide")]).width(None), 80);
    }

    #[test]
    fn a_utf8_locale_on_a_terminal_gets_unicode_glyphs() {
        assert!(unicode(&[XTERM, ("LANG", "en_US.UTF-8")], TERMINAL));
        assert!(unicode(&[XTERM, ("LC_CTYPE", "sv_SE.utf8")], TERMINAL));
        assert!(unicode(&[XTERM, ("LC_ALL", "C.Utf-8")], TERMINAL));
    }

    #[test]
    fn another_locale_or_none_gets_ascii_glyphs() {
        assert!(!unicode(&[XTERM, ("LANG", "C")], TERMINAL));
        assert!(!unicode(&[XTERM, ("LANG", "en_US.ISO8859-1")], TERMINAL));
        assert!(!unicode(&[XTERM], TERMINAL));
    }

    #[test]
    fn the_first_locale_variable_that_is_set_and_not_empty_decides() {
        let c_overrides = [XTERM, ("LC_ALL", "C"), ("LANG", "en_US.UTF-8")];
        let empty_is_skipped = [XTERM, ("LC_ALL", ""), ("LC_CTYPE", "en_US.UTF-8")];
        let ctype_before_lang = [XTERM, ("LC_CTYPE", "C"), ("LANG", "en_US.UTF-8")];

        assert!(!unicode(&c_overrides, TERMINAL));
        assert!(unicode(&empty_is_skipped, TERMINAL));
        assert!(!unicode(&ctype_before_lang, TERMINAL));
    }

    #[test]
    fn a_dumb_or_unknown_terminal_gets_ascii_glyphs() {
        assert!(!unicode(
            &[("TERM", "dumb"), ("LANG", "en_US.UTF-8")],
            TERMINAL
        ));
        assert!(!unicode(&[("TERM", ""), ("LANG", "en_US.UTF-8")], TERMINAL));
        assert!(!unicode(&[("LANG", "en_US.UTF-8")], TERMINAL));
    }

    #[test]
    fn a_stream_that_is_not_a_terminal_gets_ascii_glyphs_even_when_colour_is_forced() {
        let forced = [XTERM, ("LANG", "en_US.UTF-8"), ("CLICOLOR_FORCE", "1")];

        assert!(colour(&forced, PIPE));
        assert!(!unicode(&forced, PIPE));
    }

    #[test]
    fn no_color_keeps_unicode_glyphs() {
        assert!(unicode(
            &[XTERM, ("LANG", "en_US.UTF-8"), ("NO_COLOR", "1")],
            TERMINAL
        ));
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
        assert_eq!(COLOUR.style(bold), bold);
    }
}
