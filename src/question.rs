use std::fmt;
use std::iter;

use anstyle::Style;
use console::Key;

use crate::display;
use crate::style;
use crate::term::Decision;

#[derive(Debug, PartialEq, Eq)]
pub enum Pressed<T> {
    Waiting,
    Answered(T),
    Stopped,
    Left,
}

/// What a question shows while it waits, and how it takes each key.
pub trait Field {
    type Answer;
    fn press(&mut self, key: &Key) -> Pressed<Self::Answer>;
    fn lines(&self, question: &str, width: usize, decision: Decision) -> Vec<String>;
    fn label(answer: &Self::Answer) -> String;
}

/// A yes or no question with a field of one letter, which only Enter answers.
#[derive(Default)]
pub struct YesNo {
    typed: Option<bool>,
    default: bool,
}

impl YesNo {
    /// A question that Enter on an empty field answers yes.
    pub fn yes_by_default() -> Self {
        Self {
            typed: None,
            default: true,
        }
    }
}

impl Field for YesNo {
    type Answer = bool;

    fn press(&mut self, key: &Key) -> Pressed<bool> {
        match key {
            Key::Char('y' | 'Y') => self.typed = Some(true),
            Key::Char('n' | 'N') => self.typed = Some(false),
            Key::Backspace => self.typed = None,
            Key::Enter => return Pressed::Answered(self.typed.unwrap_or(self.default)),
            Key::Escape => return Pressed::Answered(false),
            Key::CtrlC => return Pressed::Stopped,
            _ => {}
        }
        Pressed::Waiting
    }

    fn lines(&self, question: &str, width: usize, decision: Decision) -> Vec<String> {
        let muted = decision.style(style::MUTED);
        let default = if self.default { "(Y/n)" } else { "(y/N)" };
        // Laid out with a letter in the field, so typing one never moves the line break.
        let field = format!("{muted}{default}{muted:#} y");
        let mut lines = wrapped(asked(question, decision, style::STRONG), [field], width);
        if let Some(last) = lines.last_mut() {
            last.pop();
            last.push_str(match self.typed {
                Some(true) => "y",
                Some(false) => "n",
                None => "",
            });
        }
        lines
    }

    fn label(yes: &bool) -> String {
        if *yes { "yes" } else { "no" }.to_owned()
    }
}

/// A Settings question, which `q` and Esc leave.
pub struct Leaving<F>(pub F);

impl<F: Field> Field for Leaving<F> {
    type Answer = F::Answer;

    fn press(&mut self, key: &Key) -> Pressed<F::Answer> {
        match key {
            Key::Char('q') | Key::Escape => Pressed::Left,
            _ => self.0.press(key),
        }
    }

    fn lines(&self, question: &str, width: usize, decision: Decision) -> Vec<String> {
        self.0.lines(question, width, decision)
    }

    fn label(answer: &F::Answer) -> String {
        F::label(answer)
    }
}

pub const CHECKLIST_KEYS: &str =
    "up/down to move, space to check, enter to go on, q to leave, ctrl-c to stop";

/// Rows with a box each, which Space moves to the row's next mark, and an optional last row of
/// an action.
pub struct Checklist {
    rows: Vec<Row>,
    /// Dimmed lines below the rows, which the highlight skips.
    notes: Vec<String>,
    action: Option<&'static str>,
    highlight: usize,
}

/// A row of a checklist.
pub struct Row {
    pub text: String,
    pub mark: Mark,
    /// The marks Space cycles through, in order.
    pub marks: &'static [Mark],
    /// The line about the row while it has a mark; none for a mark not listed.
    pub about: Vec<(Mark, String)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    Checked,
    /// Keeps what the config has, instead of the change the row offers.
    Kept,
    Unchecked,
}

pub const TWO_STATES: [Mark; 2] = [Mark::Checked, Mark::Unchecked];
pub const THREE_STATES: [Mark; 3] = [Mark::Checked, Mark::Kept, Mark::Unchecked];

impl Mark {
    fn shown(self) -> char {
        match self {
            Self::Checked => 'x',
            Self::Kept => '~',
            Self::Unchecked => ' ',
        }
    }

    fn style(self) -> Style {
        match self {
            Self::Checked => style::DONE,
            Self::Kept => style::WARN,
            Self::Unchecked => style::MUTED,
        }
    }
}

/// The marks of a checklist, and whether Enter chose its action.
#[derive(Debug, PartialEq, Eq)]
pub struct Checked {
    pub marks: Vec<Mark>,
    pub action: Option<&'static str>,
}

impl Checklist {
    /// `rows` as (text, checked), each with a box that Space checks or unchecks.
    pub fn new(rows: Vec<(String, bool)>) -> Self {
        Self::of(
            rows.into_iter()
                .map(|(text, checked)| Row {
                    text,
                    mark: if checked {
                        Mark::Checked
                    } else {
                        Mark::Unchecked
                    },
                    marks: &TWO_STATES,
                    about: Vec::new(),
                })
                .collect(),
        )
    }

    pub fn of(rows: Vec<Row>) -> Self {
        Self {
            rows,
            notes: Vec::new(),
            action: None,
            highlight: 0,
        }
    }

    pub fn with_notes(self, notes: Vec<String>) -> Self {
        Self { notes, ..self }
    }

    /// Adds a last row that Enter answers with `action` instead of going on.
    pub fn with_action(self, action: &'static str) -> Self {
        Self {
            action: Some(action),
            ..self
        }
    }

    fn row_count(&self) -> usize {
        self.rows.len() + usize::from(self.action.is_some())
    }
}

impl Field for Checklist {
    type Answer = Checked;

    fn press(&mut self, key: &Key) -> Pressed<Checked> {
        match key {
            Key::ArrowUp => self.highlight = self.highlight.saturating_sub(1),
            Key::ArrowDown => {
                self.highlight = (self.highlight + 1).min(self.row_count().saturating_sub(1));
            }
            Key::Char(' ') => {
                if let Some(row) = self.rows.get_mut(self.highlight) {
                    let at = row.marks.iter().position(|mark| *mark == row.mark);
                    let next = at.map_or(0, |at| (at + 1) % row.marks.len());
                    row.mark = row.marks[next];
                }
            }
            Key::Enter => {
                return Pressed::Answered(Checked {
                    marks: self.rows.iter().map(|row| row.mark).collect(),
                    action: self.action.filter(|_| self.highlight == self.rows.len()),
                });
            }
            Key::CtrlC => return Pressed::Stopped,
            _ => {}
        }
        Pressed::Waiting
    }

    fn lines(&self, question: &str, width: usize, decision: Decision) -> Vec<String> {
        let muted = decision.style(style::MUTED);
        let selected = decision.style(style::SELECTED);
        let marker = decision.glyph(style::SELECTED_MARK);
        let boxes = self.rows.iter().enumerate().map(|(at, row)| {
            let mark = decision.style(row.mark.style());
            let shown = format!("{mark}[{}]{mark:#}", row.mark.shown());
            if at == self.highlight {
                format!(
                    "{selected}{marker} {selected:#}{shown}{selected} {}{selected:#}",
                    row.text
                )
            } else {
                format!("  {shown} {}", row.text)
            }
        });
        let action = self.action.map(|action| {
            if self.highlight == self.rows.len() {
                format!("{selected}{marker} +   {action}{selected:#}")
            } else {
                format!("  {muted}+   {action}{muted:#}")
            }
        });
        let mut rows: Vec<String> = boxes.chain(action).collect();
        let notes = self
            .notes
            .iter()
            .map(|note| format!("  {muted}{note}{muted:#}"));
        rows.splice(self.rows.len()..self.rows.len(), notes);
        let about = self
            .rows
            .get(self.highlight)
            .and_then(|row| row.about.iter().find(|(mark, _)| *mark == row.mark))
            .map(|(_, about)| display::wrap(about, width))
            .unwrap_or_default();
        let hint = decision.style(style::HINT);
        let keys = display::wrap(CHECKLIST_KEYS, width)
            .into_iter()
            .map(|line| format!("{hint}{line}{hint:#}"));
        asked_lines(question, width, decision)
            .into_iter()
            .chain(rows)
            .chain(about)
            .chain(keys)
            .collect()
    }

    fn label(checked: &Checked) -> String {
        if let Some(action) = checked.action {
            return action.to_owned();
        }
        let count = checked
            .marks
            .iter()
            .filter(|mark| **mark != Mark::Unchecked)
            .count();
        format!("{count} of {}", checked.marks.len())
    }
}

/// A line of text that Enter submits and Esc closes with no answer.
#[derive(Default)]
pub struct Typed {
    text: String,
}

impl Field for Typed {
    type Answer = Option<String>;

    fn press(&mut self, key: &Key) -> Pressed<Option<String>> {
        match key {
            Key::Char(typed) if !typed.is_control() => self.text.push(*typed),
            Key::Backspace => {
                self.text.pop();
            }
            Key::Enter => return Pressed::Answered(Some(self.text.clone())),
            Key::Escape => return Pressed::Answered(None),
            Key::CtrlC => return Pressed::Stopped,
            _ => {}
        }
        Pressed::Waiting
    }

    fn lines(&self, question: &str, width: usize, decision: Decision) -> Vec<String> {
        wrapped(
            asked(question, decision, style::STRONG),
            [self.text.clone()],
            width,
        )
    }

    fn label(typed: &Option<String>) -> String {
        typed.clone().unwrap_or_default()
    }
}

/// A choice in a list, which its letter answers.
pub trait Lettered: fmt::Display + Clone {
    /// Lowercase, as a split arrow key arrives as `[` and `A` to `D`.
    fn letter(&self) -> char;
}

/// A list of choices with a highlight, which an arrow moves and Enter chooses. A choice's
/// letter answers at once.
pub struct List<'a, C> {
    choices: &'a [C],
    highlight: usize,
    /// The choice the list starts on, which Esc chooses.
    start: usize,
    letter_answers: bool,
    keys: &'static str,
    /// A line under the question.
    context: Option<String>,
}

impl<'a, C: Lettered> List<'a, C> {
    /// A list that starts on the choice at `start`, with `keys` as its hint line.
    pub fn starting_on(choices: &'a [C], start: usize, keys: &'static str) -> Self {
        Self {
            choices,
            highlight: start,
            start,
            letter_answers: true,
            keys,
            context: None,
        }
    }

    /// A letter only moves the highlight to its choice, and Enter alone answers.
    pub fn with_letters_moving(self) -> Self {
        Self {
            letter_answers: false,
            ..self
        }
    }

    /// Shows `context` under the question, wrapped with an indent of 2.
    pub fn with_context(self, context: String) -> Self {
        Self {
            context: Some(context),
            ..self
        }
    }

    /// Highlights the choice at `at`, leaving the one Esc chooses.
    pub fn highlighting(self, at: usize) -> Self {
        Self {
            highlight: at,
            ..self
        }
    }

    /// One row per choice with its letter, the highlighted one cyan with a marker.
    pub fn rows(&self, decision: Decision) -> Vec<String> {
        let selected = decision.style(style::SELECTED);
        let marker = decision.glyph(style::SELECTED_MARK);
        self.choices
            .iter()
            .enumerate()
            .map(|(at, choice)| {
                let row = format!("{}  {choice}", choice.letter());
                if at == self.highlight {
                    format!("{selected}{marker} {row}{selected:#}")
                } else {
                    format!("  {row}")
                }
            })
            .collect()
    }
}

impl<C: Lettered> Field for List<'_, C> {
    type Answer = C;

    fn press(&mut self, key: &Key) -> Pressed<C> {
        match key {
            Key::ArrowUp => self.highlight = self.highlight.saturating_sub(1),
            Key::ArrowDown => self.highlight = (self.highlight + 1).min(self.choices.len() - 1),
            Key::Char(letter) => {
                if let Some(at) = self.choices.iter().position(|c| c.letter() == *letter) {
                    if self.letter_answers {
                        return Pressed::Answered(self.choices[at].clone());
                    }
                    self.highlight = at;
                }
            }
            Key::Enter => return Pressed::Answered(self.choices[self.highlight].clone()),
            Key::Escape => return Pressed::Answered(self.choices[self.start].clone()),
            Key::CtrlC => return Pressed::Stopped,
            _ => {}
        }
        Pressed::Waiting
    }

    fn lines(&self, question: &str, width: usize, decision: Decision) -> Vec<String> {
        let muted = decision.style(style::MUTED);
        let hint = decision.style(style::HINT);
        let keys = display::wrap(self.keys, width)
            .into_iter()
            .map(|line| format!("{hint}{line}{hint:#}"));
        let context = self.context.iter().flat_map(|context| {
            display::wrap(context, width.saturating_sub(2))
                .into_iter()
                .map(|line| format!("  {muted}{line}{muted:#}"))
        });
        asked_lines(question, width, decision)
            .into_iter()
            .chain(context)
            .chain(self.rows(decision))
            .chain(keys)
            .collect()
    }

    fn label(choice: &C) -> String {
        choice.to_string()
    }
}

/// The question with its answer in cyan, wrapped at spaces; the answer never splits.
pub fn answered(question: &str, answer: &str, width: usize, decision: Decision) -> Vec<String> {
    let shown = decision.style(style::SELECTED);
    wrapped(
        asked(question, decision, Style::new()),
        [format!("{shown}{answer}{shown:#}")],
        width,
    )
}

/// The question after a cyan `?`, its words bold, wrapped at spaces with a hanging indent.
pub fn asked_lines(question: &str, width: usize, decision: Decision) -> Vec<String> {
    wrapped(asked(question, decision, style::STRONG), [], width)
}

/// `?` and each word of the question, styled one by one so they wrap like plain words.
fn asked(question: &str, decision: Decision, words: Style) -> Vec<String> {
    let mark = decision.style(style::QUESTION);
    let words = decision.style(words);
    iter::once(format!("{mark}?{mark:#}"))
        .chain(
            question
                .split(' ')
                .filter(|word| !word.is_empty())
                .map(|word| format!("{words}{word}{words:#}")),
        )
        .collect()
}

fn wrapped(
    asked: Vec<String>,
    after: impl IntoIterator<Item = String>,
    width: usize,
) -> Vec<String> {
    let units: Vec<String> = asked.into_iter().chain(after).collect();
    display::wrap_units(units.iter().map(String::as_str), width, 2)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prompt::Choice;
    use crate::test_support::STYLED;

    const REVIEW: &str = "What should happen to this worktree?";
    const LIST_KEYS: &str =
        "up/down to move, enter or a letter to choose, esc to keep, ctrl-c to stop";
    const MERGED: &str = "Remove 1 merged worktree (12.3 kB) and delete 1 branch?";
    const EVERY_CHOICE: [Choice; 6] = [
        Choice::Keep,
        Choice::KeepWithNext(2),
        Choice::OpenPullRequest,
        Choice::OpenBranch,
        Choice::OpenFolder,
        Choice::Delete,
    ];
    const KEEP_OPEN_DELETE: [Choice; 3] = [Choice::Keep, Choice::OpenFolder, Choice::Delete];

    fn bold_words(text: &str) -> String {
        let strong = style::STRONG;
        text.split(' ')
            .map(|word| format!("{strong}{word}{strong:#}"))
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn pressed<F: Field>(field: &mut F, keys: &[Key]) -> Vec<Pressed<F::Answer>> {
        keys.iter().map(|key| field.press(key)).collect()
    }

    fn after<F: Field>(mut field: F, keys: &[Key]) -> F {
        for key in keys {
            assert!(matches!(field.press(key), Pressed::Waiting), "{key:?}");
        }
        field
    }

    #[test]
    fn enter_at_an_empty_yes_no_answers_no() {
        assert_eq!(
            YesNo::default().press(&Key::Enter),
            Pressed::Answered(false)
        );
    }

    #[test]
    fn y_or_n_in_either_case_fills_the_field_and_enter_answers_it() {
        for (letter, yes) in [('y', true), ('Y', true), ('n', false), ('N', false)] {
            let mut field = after(YesNo::default(), &[Key::Char(letter)]);

            assert_eq!(field.press(&Key::Enter), Pressed::Answered(yes), "{letter}");
        }
    }

    #[test]
    fn the_last_letter_typed_wins_and_backspace_clears_the_field() {
        let mut changed = after(YesNo::default(), &[Key::Char('y'), Key::Char('n')]);
        let mut cleared = after(YesNo::default(), &[Key::Char('y'), Key::Backspace]);

        assert_eq!(changed.press(&Key::Enter), Pressed::Answered(false));
        assert_eq!(cleared.press(&Key::Enter), Pressed::Answered(false));
    }

    #[test]
    fn escape_answers_no_and_ctrl_c_stops_even_after_y() {
        let mut escaped = after(YesNo::default(), &[Key::Char('y')]);
        let mut stopped = after(YesNo::default(), &[Key::Char('y')]);

        assert_eq!(escaped.press(&Key::Escape), Pressed::Answered(false));
        assert_eq!(stopped.press(&Key::CtrlC), Pressed::Stopped);
    }

    #[test]
    fn other_keys_leave_the_yes_no_field_as_it_was() {
        let ignored = [
            Key::Char('x'),
            Key::Char('1'),
            Key::Char(' '),
            Key::ArrowUp,
            Key::ArrowDown,
            Key::Tab,
            Key::Del,
            Key::Unknown,
            Key::UnknownEscSeq(vec!['[']),
        ];
        let mut field = after(YesNo::default(), &[Key::Char('y')]);

        assert!(
            pressed(&mut field, &ignored)
                .iter()
                .all(|pressed| *pressed == Pressed::Waiting)
        );
        assert_eq!(field.press(&Key::Enter), Pressed::Answered(true));
    }

    #[test]
    fn a_yes_no_shows_its_field_after_the_default() {
        let empty = YesNo::default();
        let typed = after(YesNo::default(), &[Key::Char('Y')]);

        let (asked, muted) = (style::QUESTION, style::MUTED);
        let question = bold_words("Delete this worktree?");

        assert_eq!(
            empty.lines("Delete this worktree?", 80, STYLED),
            [format!(
                "{asked}?{asked:#} {question} {muted}(y/N){muted:#} "
            )]
        );
        assert_eq!(
            typed.lines("Delete this worktree?", 80, STYLED),
            [format!(
                "{asked}?{asked:#} {question} {muted}(y/N){muted:#} y"
            )]
        );
    }

    #[test]
    fn a_yes_no_wraps_at_spaces_and_keeps_the_default_and_field_on_its_last_line() {
        let typed = after(YesNo::default(), &[Key::Char('n')]);

        assert_eq!(
            typed.lines(MERGED, 48, Decision::PLAIN),
            [
                "? Remove 1 merged worktree (12.3 kB) and delete",
                "  1 branch? (y/N) n"
            ]
        );
        assert_eq!(
            YesNo::default().lines(MERGED, 54, Decision::PLAIN),
            [
                "? Remove 1 merged worktree (12.3 kB) and delete 1",
                "  branch? (y/N) "
            ]
        );
    }

    #[test]
    fn the_list_starts_on_keep_it() {
        let mut list = List::starting_on(&EVERY_CHOICE, 0, LIST_KEYS);

        assert_eq!(list.press(&Key::Enter), Pressed::Answered(Choice::Keep));
    }

    #[test]
    fn each_letter_answers_its_choice_at_once() {
        for (letter, choice) in [
            ('k', Choice::Keep),
            ('a', Choice::KeepWithNext(2)),
            ('p', Choice::OpenPullRequest),
            ('b', Choice::OpenBranch),
            ('f', Choice::OpenFolder),
            ('d', Choice::Delete),
        ] {
            let mut list = after(
                List::starting_on(&EVERY_CHOICE, 0, LIST_KEYS),
                &[Key::ArrowDown],
            );

            assert_eq!(
                list.press(&Key::Char(letter)),
                Pressed::Answered(choice),
                "{letter}"
            );
        }
    }

    #[test]
    fn with_letters_moving_a_letter_moves_the_highlight_and_enter_answers() {
        let mut list = after(
            List::starting_on(&KEEP_OPEN_DELETE, 0, LIST_KEYS).with_letters_moving(),
            &[Key::Char('d'), Key::Char('f')],
        );

        assert_eq!(
            list.press(&Key::Enter),
            Pressed::Answered(Choice::OpenFolder)
        );
    }

    #[test]
    fn a_letter_the_card_lacks_or_in_uppercase_leaves_the_highlight() {
        let ignored = ['p', 'b', 'a', 'K', 'A', 'B', 'D', 'F', 'x', 'y', 'n'].map(Key::Char);
        let mut list = after(
            List::starting_on(&KEEP_OPEN_DELETE, 0, LIST_KEYS),
            &[Key::ArrowDown],
        );

        assert!(
            pressed(&mut list, &ignored)
                .iter()
                .all(|pressed| *pressed == Pressed::Waiting)
        );
        assert_eq!(
            list.press(&Key::Enter),
            Pressed::Answered(Choice::OpenFolder)
        );
    }

    #[test]
    fn up_stops_at_the_first_choice_and_down_at_the_last() {
        let mut top = after(
            List::starting_on(&KEEP_OPEN_DELETE, 0, LIST_KEYS),
            &[Key::ArrowUp, Key::ArrowUp],
        );
        let mut bottom = after(
            List::starting_on(&KEEP_OPEN_DELETE, 0, LIST_KEYS),
            &[const { Key::ArrowDown }; 5],
        );
        let mut back = after(
            List::starting_on(&KEEP_OPEN_DELETE, 0, LIST_KEYS),
            &[Key::ArrowDown, Key::ArrowDown, Key::ArrowDown, Key::ArrowUp],
        );

        assert_eq!(top.press(&Key::Enter), Pressed::Answered(Choice::Keep));
        assert_eq!(bottom.press(&Key::Enter), Pressed::Answered(Choice::Delete));
        assert_eq!(
            back.press(&Key::Enter),
            Pressed::Answered(Choice::OpenFolder)
        );
    }

    #[test]
    fn a_list_starts_on_its_given_choice_and_escape_chooses_it_wherever_the_highlight_is() {
        let start_on_open = || List::starting_on(&KEEP_OPEN_DELETE, 1, LIST_KEYS);
        let mut moved = after(start_on_open(), &[Key::ArrowDown]);

        assert_eq!(
            start_on_open().press(&Key::Enter),
            Pressed::Answered(Choice::OpenFolder)
        );
        assert_eq!(
            moved.press(&Key::Escape),
            Pressed::Answered(Choice::OpenFolder)
        );
    }

    #[test]
    fn escape_keeps_wherever_the_highlight_is_and_ctrl_c_stops() {
        let mut escaped = after(
            List::starting_on(&EVERY_CHOICE, 0, LIST_KEYS),
            &[Key::ArrowDown],
        );
        let mut stopped = after(
            List::starting_on(&EVERY_CHOICE, 0, LIST_KEYS),
            &[Key::ArrowDown],
        );

        assert_eq!(escaped.press(&Key::Escape), Pressed::Answered(Choice::Keep));
        assert_eq!(stopped.press(&Key::CtrlC), Pressed::Stopped);
    }

    #[test]
    fn other_keys_leave_the_highlight() {
        let ignored = [
            Key::ArrowLeft,
            Key::ArrowRight,
            Key::Backspace,
            Key::Tab,
            Key::Home,
            Key::End,
            Key::Char(' '),
            Key::Char('['),
            Key::Unknown,
            Key::UnknownEscSeq(vec!['O']),
        ];
        let mut list = after(
            List::starting_on(&EVERY_CHOICE, 0, LIST_KEYS),
            &[const { Key::ArrowDown }; 3],
        );

        assert!(
            pressed(&mut list, &ignored)
                .iter()
                .all(|pressed| *pressed == Pressed::Waiting)
        );
        assert_eq!(
            list.press(&Key::Enter),
            Pressed::Answered(Choice::OpenBranch)
        );
    }

    #[test]
    fn a_list_puts_a_letter_before_each_choice_and_the_plain_hint_last() {
        assert_eq!(
            List::starting_on(&EVERY_CHOICE, 0, LIST_KEYS).lines(REVIEW, 80, Decision::PLAIN),
            [
                "? What should happen to this worktree?",
                "> k  Keep it",
                "  a  Keep it and the other 2",
                "  p  Open the pull request",
                "  b  Open the branch on GitHub",
                "  f  Open in Finder",
                "  d  Delete the worktree...",
                "up/down to move, enter or a letter to choose, esc to keep, ctrl-c to stop",
            ]
        );
    }

    #[test]
    fn the_highlighted_row_is_cyan_with_a_marker_and_the_hint_grey() {
        let list = after(
            List::starting_on(&KEEP_OPEN_DELETE, 0, LIST_KEYS),
            &[Key::ArrowDown],
        );

        let (asked, selected, hint) = (style::QUESTION, style::SELECTED, style::HINT);

        assert_eq!(
            list.lines(REVIEW, 48, STYLED),
            [
                format!("{asked}?{asked:#} {}", bold_words(REVIEW)),
                "  k  Keep it".to_owned(),
                format!("{selected}➤ f  Open in Finder{selected:#}"),
                "  d  Delete the worktree...".to_owned(),
                format!("{hint}up/down to move, enter or a letter to choose,{hint:#}"),
                format!("{hint}esc to keep, ctrl-c to stop{hint:#}"),
            ]
        );
    }

    #[test]
    fn a_list_wraps_its_question_with_a_hanging_indent() {
        let lines =
            List::starting_on(&KEEP_OPEN_DELETE, 0, LIST_KEYS).lines(REVIEW, 30, Decision::PLAIN);

        assert_eq!(
            lines[..3],
            [
                "? What should happen to this",
                "  worktree?",
                "> k  Keep it"
            ]
        );
    }

    #[test]
    fn an_answer_is_cyan_and_moves_whole_to_the_next_line() {
        assert_eq!(
            answered(MERGED, "yes", 48, STYLED),
            [
                format!(
                    "{asked}?{asked:#} Remove 1 merged worktree (12.3 kB) and delete",
                    asked = style::QUESTION
                ),
                format!(
                    "  1 branch? {answer}yes{answer:#}",
                    answer = style::SELECTED
                ),
            ]
        );
        assert_eq!(
            answered(REVIEW, "Keep it and the 2 after it", 48, Decision::PLAIN),
            [
                "? What should happen to this worktree?",
                "  Keep it and the 2 after it"
            ]
        );
        assert_eq!(
            answered("Delete this worktree?", "no", 80, Decision::PLAIN),
            ["? Delete this worktree? no"]
        );
    }

    #[test]
    fn a_yes_no_answer_reads_yes_or_no() {
        assert_eq!(YesNo::label(&true), "yes");
        assert_eq!(YesNo::label(&false), "no");
        assert_eq!(List::label(&Choice::Delete), "Delete the worktree...");
    }

    fn checklist() -> Checklist {
        Checklist::new(vec![
            ("~/code  2 repos".to_owned(), true),
            ("~/work  1 repo".to_owned(), false),
        ])
    }

    #[test]
    fn space_flips_the_highlighted_box_and_enter_answers_with_every_box() {
        let mut list = after(
            checklist(),
            &[Key::Char(' '), Key::ArrowDown, Key::Char(' ')],
        );

        assert_eq!(
            list.press(&Key::Enter),
            Pressed::Answered(Checked {
                marks: vec![Mark::Unchecked, Mark::Checked],
                action: None
            })
        );
    }

    #[test]
    fn enter_on_the_action_row_answers_with_the_action_and_space_there_checks_nothing() {
        let mut list = after(
            checklist().with_action("Add a folder..."),
            &[
                Key::ArrowDown,
                Key::ArrowDown,
                Key::ArrowDown,
                Key::Char(' '),
            ],
        );

        assert_eq!(
            list.press(&Key::Enter),
            Pressed::Answered(Checked {
                marks: vec![Mark::Checked, Mark::Unchecked],
                action: Some("Add a folder...")
            })
        );
    }

    #[test]
    fn a_checklist_shows_a_box_on_each_row_the_action_last_and_its_keys() {
        let list = after(
            checklist().with_action("Add a folder..."),
            &[Key::ArrowDown],
        );

        assert_eq!(
            list.lines("Which folders?", 80, Decision::PLAIN),
            [
                "? Which folders?",
                "  [x] ~/code  2 repos",
                "> [ ] ~/work  1 repo",
                "  +   Add a folder...",
                CHECKLIST_KEYS,
            ]
        );
    }

    #[test]
    fn with_colour_the_highlighted_row_is_cyan_and_each_box_has_the_colour_of_its_mark() {
        let row = |text: &str, mark| Row {
            text: text.to_owned(),
            mark,
            marks: &THREE_STATES,
            about: Vec::new(),
        };
        let list = Checklist::of(vec![
            row("~/a", Mark::Checked),
            row("~/b", Mark::Kept),
            row("~/c", Mark::Unchecked),
        ])
        .with_action("Add a folder...");
        let (asked, selected) = (style::QUESTION, style::SELECTED);
        let (done, kept, muted, hint) = (style::DONE, style::WARN, style::MUTED, style::HINT);

        assert_eq!(
            list.lines("Which folders?", 80, STYLED),
            [
                format!("{asked}?{asked:#} {}", bold_words("Which folders?")),
                format!("{selected}➤ {selected:#}{done}[x]{done:#}{selected} ~/a{selected:#}"),
                format!("  {kept}[~]{kept:#} ~/b"),
                format!("  {muted}[ ]{muted:#} ~/c"),
                format!("  {muted}+   Add a folder...{muted:#}"),
                format!("{hint}{CHECKLIST_KEYS}{hint:#}"),
            ]
        );
    }

    #[test]
    fn space_cycles_a_three_state_box_and_the_line_about_the_row_follows_its_mark() {
        let mut list = Checklist::of(vec![Row {
            text: "~/wt  depth 1 -> 2".to_owned(),
            mark: Mark::Checked,
            marks: &THREE_STATES,
            about: vec![
                (Mark::Checked, "Raised.".to_owned()),
                (Mark::Kept, "Kept.".to_owned()),
                (Mark::Unchecked, "Removed.".to_owned()),
            ],
        }]);
        let mut shown = Vec::new();
        for _ in 0..4 {
            let lines = list.lines("Which folders?", 80, Decision::PLAIN);
            shown.push((lines[1].clone(), lines[2].clone()));
            list.press(&Key::Char(' '));
        }

        assert_eq!(
            shown,
            [
                ("> [x] ~/wt  depth 1 -> 2".to_owned(), "Raised.".to_owned()),
                ("> [~] ~/wt  depth 1 -> 2".to_owned(), "Kept.".to_owned()),
                ("> [ ] ~/wt  depth 1 -> 2".to_owned(), "Removed.".to_owned()),
                ("> [x] ~/wt  depth 1 -> 2".to_owned(), "Raised.".to_owned()),
            ]
        );
    }

    #[test]
    fn a_checklist_answer_reads_how_many_boxes_are_checked_or_the_action() {
        let checked = |action| Checked {
            marks: vec![Mark::Checked, Mark::Unchecked, Mark::Kept],
            action,
        };

        assert_eq!(Checklist::label(&checked(None)), "2 of 3");
        assert_eq!(
            Checklist::label(&checked(Some("Add a folder..."))),
            "Add a folder..."
        );
    }

    #[test]
    fn q_and_escape_leave_a_settings_question_and_other_keys_reach_it() {
        for key in [Key::Char('q'), Key::Escape] {
            assert_eq!(Leaving(checklist()).press(&key), Pressed::Left, "{key:?}");
        }
        assert_eq!(
            Leaving(YesNo::default()).press(&Key::CtrlC),
            Pressed::Stopped
        );
        assert_eq!(
            Leaving(YesNo::default()).press(&Key::Enter),
            Pressed::Answered(false)
        );
    }

    #[test]
    fn a_yes_by_default_question_shows_it_and_enter_answers_yes() {
        let mut field = YesNo::yes_by_default();

        assert_eq!(
            field.lines("Fetch?", 80, Decision::PLAIN),
            ["? Fetch? (Y/n) "]
        );
        assert_eq!(field.press(&Key::Enter), Pressed::Answered(true));
        let mut typed = after(YesNo::yes_by_default(), &[Key::Char('n')]);
        assert_eq!(typed.press(&Key::Enter), Pressed::Answered(false));
    }

    #[test]
    fn a_typed_field_takes_every_letter_and_backspace_and_enter_submits_it() {
        let mut field = after(
            Typed::default(),
            &[
                Key::Char('~'),
                Key::Char('/'),
                Key::Char('q'),
                Key::Char('x'),
                Key::Backspace,
            ],
        );

        assert_eq!(
            field.lines("Folder:", 80, Decision::PLAIN),
            ["? Folder: ~/q"]
        );
        assert_eq!(
            field.press(&Key::Enter),
            Pressed::Answered(Some("~/q".to_owned()))
        );
    }

    #[test]
    fn escape_closes_a_typed_field_with_no_answer_and_ctrl_c_stops() {
        let mut escaped = after(Typed::default(), &[Key::Char('x')]);

        assert_eq!(escaped.press(&Key::Escape), Pressed::Answered(None));
        assert_eq!(Typed::default().press(&Key::CtrlC), Pressed::Stopped);
    }
}
