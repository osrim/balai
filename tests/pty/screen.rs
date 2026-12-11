/// What a terminal that does not reflow shows after it reads some output.
///
/// It knows only the sequences balai writes, and panics on any other.
pub struct Screen {
    columns: usize,
    rows: usize,
    grid: Vec<Vec<char>>,
    scrolled_off: Vec<String>,
    row: usize,
    column: usize,
    wrap_pending: bool,
    saved: (usize, usize),
    pub cursor_visible: bool,
}

impl Screen {
    pub fn new(columns: u16, rows: u16) -> Self {
        let (columns, rows) = (usize::from(columns), usize::from(rows));
        Self {
            columns,
            rows,
            grid: vec![vec![' '; columns]; rows],
            scrolled_off: Vec::new(),
            row: 0,
            column: 0,
            wrap_pending: false,
            saved: (0, 0),
            cursor_visible: true,
        }
    }

    /// Like Terminal.app: shrinking drops blank rows below the cursor first, then scrolls the
    /// top rows off; growing adds blank rows at the bottom.
    pub fn set_size(&mut self, columns: u16, rows: u16) {
        self.columns = usize::from(columns);
        for line in &mut self.grid {
            line.resize(self.columns, ' ');
        }
        self.rows = usize::from(rows);
        while self.grid.len() > self.rows && self.grid.len() > self.row + 1 {
            if self
                .grid
                .last()
                .is_some_and(|line| line.iter().all(|&char| char == ' '))
            {
                self.grid.pop();
            } else {
                break;
            }
        }
        while self.grid.len() > self.rows {
            let top = self.grid.remove(0);
            self.scrolled_off.push(text(&top));
            self.row = self.row.saturating_sub(1);
        }
        self.grid.resize(self.rows, vec![' '; self.columns]);
        self.row = self.row.min(self.rows - 1);
        self.column = self.column.min(self.columns - 1);
        self.wrap_pending = false;
    }

    /// Every line, scrolled off or on screen, without trailing blanks or blank lines at the end.
    pub fn lines(&self) -> Vec<String> {
        let mut lines: Vec<String> = self
            .scrolled_off
            .iter()
            .cloned()
            .chain(self.grid.iter().map(|line| text(line)))
            .collect();
        while lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        lines
    }

    pub fn feed(&mut self, output: &str) {
        let mut chars = output.chars();
        while let Some(char) = chars.next() {
            match char {
                '\x1b' => self.escape(&mut chars),
                '\r' => self.move_to(self.row, 0),
                '\n' => self.line_feed(),
                char if char.is_control() => panic!("unknown control {char:?} in {output:?}"),
                char => self.print(char),
            }
        }
    }

    fn escape(&mut self, chars: &mut std::str::Chars<'_>) {
        match chars.next() {
            Some('[') => {}
            Some('7') => return self.saved = (self.row, self.column),
            Some('8') => return self.move_to(self.saved.0, self.saved.1),
            other => panic!("unknown escape {other:?}"),
        }
        let mut parameters = String::new();
        let command = loop {
            match chars.next() {
                Some(char @ ('0'..='9' | ';' | '?')) => parameters.push(char),
                Some(char) => break char,
                None => panic!("unfinished escape ESC[{parameters}"),
            }
        };
        let count = parameters.parse::<usize>().unwrap_or(1).max(1);
        match (command, parameters.as_str()) {
            ('m', _) => {}
            ('A', _) => self.move_to(self.row.saturating_sub(count), self.column),
            ('B', _) => self.move_to((self.row + count).min(self.rows - 1), self.column),
            ('C', _) => self.move_to(self.row, (self.column + count).min(self.columns - 1)),
            ('D', _) => self.move_to(self.row, self.column.saturating_sub(count)),
            ('H', _) => {
                let mut position = parameters
                    .split(';')
                    .map(|number| number.parse::<usize>().unwrap_or(1).max(1) - 1);
                let row = position.next().unwrap_or(0).min(self.rows - 1);
                let column = position.next().unwrap_or(0).min(self.columns - 1);
                self.move_to(row, column);
            }
            ('K', "" | "0") => self.grid[self.row][self.column..].fill(' '),
            ('K', "2") => self.grid[self.row].fill(' '),
            ('J', "" | "0") => {
                self.grid[self.row][self.column..].fill(' ');
                for line in &mut self.grid[self.row + 1..] {
                    line.fill(' ');
                }
            }
            ('h', "?25") => self.cursor_visible = true,
            ('l', "?25") => self.cursor_visible = false,
            _ => panic!("unknown escape ESC[{parameters}{command}"),
        }
    }

    fn move_to(&mut self, row: usize, column: usize) {
        (self.row, self.column) = (row, column);
        self.wrap_pending = false;
    }

    fn line_feed(&mut self) {
        if self.row + 1 < self.rows {
            self.row += 1;
        } else {
            let top = self.grid.remove(0);
            self.scrolled_off.push(text(&top));
            self.grid.push(vec![' '; self.columns]);
        }
        self.wrap_pending = false;
    }

    fn print(&mut self, char: char) {
        if self.wrap_pending {
            self.line_feed();
            self.column = 0;
        }
        self.grid[self.row][self.column] = char;
        if self.column + 1 < self.columns {
            self.column += 1;
        } else {
            self.wrap_pending = true;
        }
    }
}

fn text(line: &[char]) -> String {
    line.iter().collect::<String>().trim_end().to_owned()
}

#[test]
fn shrinking_drops_blank_rows_below_the_cursor_first_then_scrolls_the_top_off() {
    let mut screen = Screen::new(10, 4);
    screen.feed("one\r\ntwo");

    screen.set_size(10, 2);
    screen.feed("!");
    assert_eq!(screen.lines(), ["one", "two!"]);

    screen.set_size(10, 1);
    screen.feed("\x1b[HT");
    assert_eq!(screen.lines(), ["one", "Two!"]);
}

#[test]
fn growing_adds_blank_rows_at_the_bottom() {
    let mut screen = Screen::new(10, 1);
    screen.feed("one");

    screen.set_size(12, 3);
    screen.feed("\x1b[3;1Hthree");

    assert_eq!(screen.lines(), ["one", "", "three"]);
}

#[test]
fn a_redrawn_line_replaces_the_old_one() {
    let mut screen = Screen::new(20, 4);

    screen.feed("plan\r\n? Remove? (y/N) \r\x1b[2K? Remove? yes\r\n");

    assert_eq!(screen.lines(), ["plan", "? Remove? yes"]);
}

#[test]
fn moving_up_and_erasing_below_clears_a_list() {
    let mut screen = Screen::new(20, 5);

    screen.feed("? Pick\r\n> Keep\r\n  Delete\r\n\x1b[3A\r\x1b[J? Pick Keep\r\n");

    assert_eq!(screen.lines(), ["? Pick Keep"]);
}

#[test]
fn a_long_line_wraps_and_the_bottom_line_scrolls() {
    let mut screen = Screen::new(4, 2);

    screen.feed("abcdef\r\nxy");

    assert_eq!(screen.lines(), ["abcd", "ef", "xy"]);
}

#[test]
fn moving_down_stops_at_the_bottom_row() {
    let mut screen = Screen::new(10, 2);

    screen.feed("one\r\ntwo\x1b[1Bx");

    assert_eq!(screen.lines(), ["one", "twox"]);
}

#[test]
fn restore_returns_to_the_saved_position() {
    let mut screen = Screen::new(10, 3);

    screen.feed("a\x1b7\r\nb\r\nc\x1b8\x1b[J!");

    assert_eq!(screen.lines(), ["a!"]);
}

#[test]
fn hiding_and_showing_the_cursor_is_tracked() {
    let mut screen = Screen::new(10, 2);

    screen.feed("\x1b[?25l");
    assert!(!screen.cursor_visible);
    screen.feed("\x1b[?25h");
    assert!(screen.cursor_visible);
}

#[test]
#[should_panic(expected = "unknown escape")]
fn an_unknown_sequence_panics() {
    Screen::new(10, 2).feed("\x1b[5S");
}

#[test]
fn cursor_position_moves_to_the_row_and_column_with_the_top_left_by_default() {
    let mut screen = Screen::new(10, 3);

    screen.feed("one\r\ntwo\r\nsix\x1b[2;2HW\x1b[HT");

    assert_eq!(screen.lines(), ["Tne", "tWo", "six"]);
}
