use anstyle::{AnsiColor, Color, Style};

pub const HEADING: Style = Style::new().bold();
pub const STRONG: Style = HEADING;
pub const MUTED: Style = Style::new().dimmed();
pub const FAIL: Style = Style::new().fg_color(Some(Color::Ansi(AnsiColor::Red)));
pub const FAIL_HEADING: Style = FAIL.bold();
