use anstyle::{AnsiColor, Color, Style};

pub const HEADING: Style = Style::new().bold();
pub const REPO: Style = HEADING;
pub const STRONG: Style = HEADING;
pub const MUTED: Style = Style::new().dimmed();
pub const DONE: Style = Style::new().fg_color(Some(Color::Ansi(AnsiColor::Green)));
pub const WARN: Style = Style::new().fg_color(Some(Color::Ansi(AnsiColor::Yellow)));
pub const FAIL: Style = Style::new().fg_color(Some(Color::Ansi(AnsiColor::Red)));
pub const FAIL_HEADING: Style = FAIL.bold();

pub struct Glyph {
    pub unicode: &'static str,
    pub ascii: &'static str,
}

pub const DONE_MARK: Glyph = Glyph {
    unicode: "✓",
    ascii: "+",
};
pub const FAIL_MARK: Glyph = Glyph {
    unicode: "✗",
    ascii: "x",
};
