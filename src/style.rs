use anstyle::{AnsiColor, Color, Style};

const fn colour(colour: AnsiColor) -> Style {
    Style::new().fg_color(Some(Color::Ansi(colour)))
}

pub const TITLE: Style = colour(AnsiColor::Magenta).bold();
pub const HEADING: Style = Style::new().bold();
pub const REPO: Style = colour(AnsiColor::Cyan);
pub const COMMAND: Style = colour(AnsiColor::Cyan).bold();
pub const STRONG: Style = HEADING;
pub const MUTED: Style = Style::new().dimmed();
pub const DONE: Style = colour(AnsiColor::Green);
pub const WARN: Style = colour(AnsiColor::Yellow);
pub const OPEN: Style = colour(AnsiColor::Blue);
pub const CLOSED: Style = colour(AnsiColor::Magenta);
pub const FAIL: Style = colour(AnsiColor::Red);
pub const FAIL_HEADING: Style = FAIL.bold();
pub const SELECTED: Style = colour(AnsiColor::Cyan);
pub const QUESTION: Style = colour(AnsiColor::Cyan).bold();
pub const HINT: Style = colour(AnsiColor::BrightBlack);

#[derive(Clone, Copy)]
pub struct Glyph {
    pub unicode: &'static str,
    pub ascii: &'static str,
}

pub const SELECTED_MARK: Glyph = Glyph {
    unicode: "➤",
    ascii: ">",
};
pub const ARROW: Glyph = Glyph {
    unicode: "→",
    ascii: "->",
};
pub const DONE_MARK: Glyph = Glyph {
    unicode: "✓",
    ascii: "+",
};
pub const FAIL_MARK: Glyph = Glyph {
    unicode: "✗",
    ascii: "x",
};
pub const QUESTION_MARK: Glyph = Glyph {
    unicode: "?",
    ascii: "?",
};
pub const KEPT_MARK: Glyph = Glyph {
    unicode: "·",
    ascii: "-",
};
pub const SKIP_MARK: Glyph = Glyph {
    unicode: "–",
    ascii: "-",
};
pub const SKIPPED_CHECK_MARK: Glyph = Glyph {
    unicode: "◎",
    ascii: "-",
};
pub const CHANGES_MARK: Glyph = Glyph {
    unicode: "✎",
    ascii: "*",
};
pub const OPEN_MARK: Glyph = Glyph {
    unicode: "↗",
    ascii: ">",
};
pub const CLOSED_MARK: Glyph = Glyph {
    unicode: "✕",
    ascii: "x",
};
pub const EMPTY_MARK: Glyph = Glyph {
    unicode: "○",
    ascii: "o",
};
pub const RULE: Glyph = Glyph {
    unicode: "─",
    ascii: "-",
};
pub const MOVE_KEYS: Glyph = Glyph {
    unicode: "↑↓",
    ascii: "up/down",
};
