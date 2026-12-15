use std::io::{self, Write};

use anstyle::Style;
use anyhow::Result;
use console::{Key, measure_text_width};
use rustix::termios::{self, QueueSelector};

use crate::display;
use crate::keys::{self, ERASE_FROM_THE_TOP, Event, Keys, Size};
use crate::plan_view::{self, BACK_KEY, Frame};
use crate::prompt::{Interrupted, Left};
use crate::question::{Checklist, Field, Lettered, List, Pressed, Typed};
use crate::style;
use crate::term::Decision;

const GAP: &str = "  ";

/// Settings on the alternate screen: the steps in a body that scrolls, and the current step's
/// question in the footer. Dropping it leaves the alternate screen and restores the terminal.
pub struct SettingsView {
    keys: Keys,
    decision: Decision,
    first_run: bool,
    /// The first body line in sight.
    top: usize,
    /// Keeps the row in focus in sight, until a key scrolls the body.
    follows_focus: bool,
}

/// The steps around the one asked: the answered ones, folded to their answers, the current
/// one with what it explains, and the later ones.
pub struct Page {
    pub answered: Vec<(&'static str, String)>,
    pub current: &'static str,
    /// Paragraphs under the current step, each in its role.
    pub explained: Vec<(&'static str, Style)>,
    pub later: Vec<String>,
    pub steps: usize,
}

impl Page {
    fn step(&self) -> usize {
        self.answered.len() + 1
    }

    /// The body at `width` columns with `rows` under the current step, and the line in focus:
    /// the highlighted row, or the step's own line.
    fn body(
        &self,
        width: usize,
        decision: Decision,
        rows: Vec<String>,
        at: usize,
    ) -> (Vec<String>, usize) {
        let done = decision.style(style::DONE);
        let muted = decision.style(style::MUTED);
        let marker = decision.style(style::SELECTED.bold());
        let mut lines: Vec<String> = Vec::new();
        for (name, answer) in &self.answered {
            let mark = decision.glyph(style::DONE_MARK);
            lines.extend(plan_view::rows(
                &format!("{done}{mark} {name}{GAP}{answer}{done:#}"),
                width,
            ));
        }
        let mut focus = lines.len();
        let glyph = decision.glyph(style::SELECTED_MARK);
        lines.push(format!("{marker}{glyph}{marker:#} {}", self.current));
        for (paragraph, role) in &self.explained {
            let role = decision.style(*role);
            lines.extend(
                display::wrap(paragraph, width.saturating_sub(GAP.len()))
                    .into_iter()
                    .map(|line| format!("{GAP}{role}{line}{role:#}")),
            );
        }
        if !rows.is_empty() {
            focus = lines.len() + at;
        }
        for row in rows {
            lines.extend(plan_view::rows(&format!("{GAP}{row}"), width));
        }
        for later in &self.later {
            let mark = decision.glyph(style::KEPT_MARK);
            lines.extend(plan_view::rows(
                &format!("{muted}{mark} {later}{muted:#}"),
                width,
            ));
        }
        (lines, focus)
    }
}

/// What the person did at a step's question.
pub enum Asked<T> {
    Answered(T),
    /// Backspace: back to the step before.
    Back,
}

/// A question the view asks: what it adds to the body and the footer, and its keys.
pub trait InView: Field {
    /// Rows under the current step, and which of them has the highlight.
    fn body(&self, _decision: Decision) -> (Vec<String>, usize) {
        (Vec::new(), 0)
    }

    /// The footer above the hint, from the question.
    fn footer(&self, question: &str, width: usize, decision: Decision) -> Vec<String>;

    /// The keys the hint names first.
    fn keys(&self, decision: Decision) -> Vec<String>;

    /// Whether every key types, so Backspace, `q` and Esc reach the field.
    fn types(&self) -> bool {
        false
    }
}

impl<C: Lettered> InView for List<'_, C> {
    fn footer(&self, question: &str, width: usize, decision: Decision) -> Vec<String> {
        let mut lines = plan_view::question_rows(question, width, decision);
        lines.extend(self.rows(decision));
        lines
    }

    fn keys(&self, decision: Decision) -> Vec<String> {
        vec![
            decision.glyph(style::MOVE_KEYS).to_owned(),
            "Enter".to_owned(),
        ]
    }
}

impl InView for Checklist {
    fn body(&self, decision: Decision) -> (Vec<String>, usize) {
        (self.rows(decision), self.highlighted_row())
    }

    fn footer(&self, question: &str, width: usize, decision: Decision) -> Vec<String> {
        let mut lines = plan_view::question_rows(question, width, decision);
        lines.extend(self.about(width));
        lines
    }

    fn keys(&self, decision: Decision) -> Vec<String> {
        vec![
            decision.glyph(style::MOVE_KEYS).to_owned(),
            "Space Check".to_owned(),
            "Enter Next".to_owned(),
        ]
    }
}

/// A line the person types in the footer, under why the last one was refused, with `rows` left
/// in the body.
pub struct Entry {
    typed: Typed,
    refused: Option<String>,
    rows: Vec<String>,
}

impl Entry {
    pub fn new(refused: Option<String>, rows: Vec<String>) -> Self {
        Self {
            typed: Typed::default(),
            refused,
            rows,
        }
    }
}

impl Field for Entry {
    type Answer = Option<String>;

    fn press(&mut self, key: &Key) -> Pressed<Option<String>> {
        self.typed.press(key)
    }

    fn lines(&self, question: &str, width: usize, decision: Decision) -> Vec<String> {
        self.typed.lines(question, width, decision)
    }

    fn label(typed: &Option<String>) -> String {
        Typed::label(typed)
    }
}

impl InView for Entry {
    fn body(&self, _decision: Decision) -> (Vec<String>, usize) {
        (self.rows.clone(), 0)
    }

    fn footer(&self, question: &str, width: usize, decision: Decision) -> Vec<String> {
        let warn = decision.style(style::WARN);
        let mut lines: Vec<String> = self
            .lines(question, width, decision)
            .iter()
            .flat_map(|line| plan_view::rows(line, width))
            .collect();
        lines.extend(
            self.refused
                .iter()
                .flat_map(|refused| display::wrap(refused, width))
                .map(|line| format!("{warn}{line}{warn:#}")),
        );
        lines
    }

    fn keys(&self, _decision: Decision) -> Vec<String> {
        vec!["Enter".to_owned(), "Esc Close".to_owned()]
    }

    fn types(&self) -> bool {
        true
    }
}

impl SettingsView {
    pub fn open(decision: Decision, first_run: bool) -> io::Result<Self> {
        let keys = Keys::open()?;
        termios::tcflush(io::stdin(), QueueSelector::IFlush)?;
        keys::enter_alternate_screen()?;
        Ok(Self {
            keys,
            decision,
            first_run,
            top: 0,
            follows_focus: true,
        })
    }

    /// Asks `question` with `field` under `page` until it is answered or Backspace goes back.
    /// `q`, Esc and Ctrl-C leave Settings with `Left` or `Interrupted`.
    pub fn ask<F: InView>(
        &mut self,
        page: &Page,
        question: &str,
        mut field: F,
    ) -> Result<Asked<F::Answer>> {
        self.top = 0;
        self.follows_focus = true;
        let mut size = Size::read();
        loop {
            let read = Size::read();
            if read != size {
                size = read;
                self.follows_focus = true;
            }
            let width = size.layout_width();
            let mut footer = field.footer(question, width, self.decision);
            footer.extend(self.hint(page, &field, width));
            let height = usize::from(size.rows).saturating_sub(3 + footer.len());
            let too_small = size.too_small(3 + footer.len() + 1);
            let drawn = match &too_small {
                Some(line) => line.clone(),
                None => self.frame(page, &field, footer, width, height),
            };
            let mut err = io::stderr();
            write!(err, "{ERASE_FROM_THE_TOP}{drawn}")?;
            err.flush()?;
            let Event::Key(key) = self.keys.next()? else {
                continue;
            };
            let types = field.types();
            match key {
                Key::CtrlC => return Err(Interrupted.into()),
                Key::Char('q') if !types => return Err(Left.into()),
                _ if too_small.is_some() => {}
                Key::Escape if !types => return Err(Left.into()),
                Key::Backspace if !types => {
                    if page.step() > 1 {
                        return Ok(Asked::Back);
                    }
                }
                Key::ArrowLeft
                | Key::ArrowRight
                | Key::PageUp
                | Key::PageDown
                | Key::Home
                | Key::End => {
                    self.top = plan_view::scrolled(self.top, &key, height);
                    self.follows_focus = false;
                }
                key => {
                    self.follows_focus = true;
                    match field.press(&key) {
                        Pressed::Waiting => {}
                        Pressed::Answered(answer) => return Ok(Asked::Answered(answer)),
                        Pressed::Stopped => return Err(Interrupted.into()),
                    }
                }
            }
        }
    }

    fn frame<F: InView>(
        &mut self,
        page: &Page,
        field: &F,
        footer: Vec<String>,
        width: usize,
        height: usize,
    ) -> String {
        let (rows, at) = field.body(self.decision);
        let (body, focus) = page.body(width, self.decision, rows, at);
        if self.follows_focus {
            self.top = self.top.min(focus).max((focus + 1).saturating_sub(height));
        }
        let frame = Frame {
            header: vec![self.header(page, width)],
            body,
            footer,
        };
        plan_view::framed(frame, &mut self.top, height, width, self.decision)
    }

    /// `Settings`, `first run` on a first run, and the step count on the right.
    fn header(&self, page: &Page, width: usize) -> String {
        let strong = self.decision.style(style::HEADING);
        let state = if self.first_run { "first run" } else { "" };
        let left = format!("{strong}Settings{strong:#}{GAP}{state}");
        let right = format!("step {} of {}", page.step(), page.steps);
        let padding = width.saturating_sub(measure_text_width(&left) + right.len());
        format!("{left}{:padding$}{right}", "")
    }

    fn hint<F: InView>(&self, page: &Page, field: &F, width: usize) -> Vec<String> {
        let mut keys = field.keys(self.decision);
        if !field.types() {
            if page.step() > 1 {
                keys.push(format!("{} Back", self.decision.glyph(BACK_KEY)));
            }
            keys.push("Q Quit".to_owned());
        }
        plan_view::hint_rows(keys, width, self.decision)
    }
}
