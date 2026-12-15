use std::io::{self, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::thread;
use std::time::Instant;

use anyhow::Result;
use console::{Key, measure_text_width, strip_ansi_codes, truncate_str};
use rustix::termios::{self, QueueSelector};

use crate::display;
use crate::keys::{self, ERASE_FROM_THE_TOP, Event, Keys, NARROWEST, Size, WIDEST};
use crate::progress::{Reading, TICK};
use crate::prompt::{Answer, Ask, Choice, Question, Reply};
use crate::question::{self, Field, List, Pressed};
use crate::screen::{Reflow, Styled};
use crate::style::{self, Glyph};
use crate::target::{Detail, Heading, INDENT, Section, Title, View};
use crate::term::Decision;

/// The rows the view needed before it laid out at the terminal's width: it still shows a
/// question taller than its body by scrolling it.
const TALLEST_NEEDED: usize = 24;
/// The shortest a review's worktree is cut to before the header takes a second row.
const SHORTEST_WORKTREE: usize = 12;

const GAP: &str = "  ";

pub const HIDDEN_ABOVE: Glyph = Glyph {
    unicode: "↑",
    ascii: "^",
};
pub const HIDDEN_BELOW: Glyph = Glyph {
    unicode: "↓",
    ascii: "v",
};
const SCROLL_KEYS: Glyph = Glyph {
    unicode: "←→",
    ascii: "left/right",
};
const ELLIPSIS: Glyph = Glyph {
    unicode: "…",
    ascii: "...",
};
pub const BACK_KEY: Glyph = Glyph {
    unicode: "⌫",
    ascii: "Bksp",
};

/// The plan on the alternate screen, which asks every question with the plan, or a review's
/// card, above the question. Dropping it leaves the alternate screen and restores the terminal.
pub struct PlanView {
    keys: Keys,
    layout: Layout,
}

/// What the plan view shows at a terminal size: the header, the plan or a review's card in a
/// body that scrolls, and the question. It reads no key and draws nothing.
struct Layout {
    decision: Decision,
    /// The left of the header outside a review, such as `Clean  2.6 GB in 8 targets`.
    title: String,
    questions: usize,
    outline: Outline,
    /// Shows the current section's details, until the next question.
    expanded: bool,
    /// The first body line in sight.
    top: usize,
    /// The terminal's size at the last frame, which a resize changes.
    size: Size,
}

/// Lines laid out at each width the view can take, from `NARROWEST` to `WIDEST` columns.
#[derive(Default)]
struct Reflowed(Vec<Vec<String>>);

impl Reflowed {
    fn new(lines_at: impl Fn(usize) -> Vec<String>) -> Self {
        Self((NARROWEST..=WIDEST).map(lines_at).collect())
    }

    fn at(&self, width: usize) -> &[String] {
        self.0
            .get(width.clamp(NARROWEST, WIDEST) - NARROWEST)
            .map_or(&[], Vec::as_slice)
    }
}

/// The plan's sections as the view lays them out, and what the questions did to each. It reads
/// no key and draws nothing.
struct Outline {
    decision: Decision,
    /// Each target's heading, laid out at each width; `None` for the sections of no target.
    titles: Vec<Option<Reflowed>>,
    /// Each target's sections in the order the targets ask, then the sections of no target.
    targets: Vec<Vec<Listed>>,
    pass: Pass,
}

/// A target's heading and its plan's sections, or the sections of no target without a heading.
pub type Grouped<'a> = (Option<Title>, Vec<Section<'a>>);

/// A section of the short plan.
struct Listed {
    heading: Heading,
    lines: Reflowed,
    /// Set when a question asks about the section.
    marked: Option<Marked>,
    state: State,
}

/// A section while its question is asked: the marker stands in place of its heading's sigil.
struct Marked {
    lines: Reflowed,
    /// The section's listing in the verbose plan.
    details: Reflowed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Unasked,
    Asked,
    Answered(bool),
    Reviewed { deleting: usize },
}

/// What one pass over the questions has reached.
#[derive(Default)]
struct Pass {
    target: Option<usize>,
    current: Option<(usize, usize)>,
    answered: usize,
    deleting: usize,
    /// The review's header and card, which replace the plan.
    review: Option<(String, Reflowed)>,
    notes: Vec<Reflowed>,
}

/// The rows under the body. On a terminal too short for every row, the notes and the question
/// scroll at the end of the body, under the plan, and only the choices and the hint stay fixed.
struct Footer {
    scrolled: Vec<String>,
    fixed: Vec<String>,
}

/// The body's lines, and which of them to bring into sight when a question starts.
struct Body {
    lines: Vec<String>,
    /// The current section's group from its heading, which stays in sight when it fits.
    focus_from: usize,
    /// The current section, under its group's heading when it is the group's first section.
    current_from: usize,
    focus_to: usize,
}

impl Outline {
    /// Lays out each target's heading and sections, as `sections_at` gives them for a view, at
    /// each width the view can take, short and verbose. The sections lay out under the heading.
    fn new<'a>(
        decision: Decision,
        view: View,
        sections_at: impl Fn(View) -> Vec<Grouped<'a>>,
    ) -> Self {
        let at_each_width = |detail| -> Vec<(View, Vec<Vec<Section<'a>>>)> {
            (NARROWEST..=WIDEST)
                .map(|width| {
                    let view = View {
                        width,
                        detail,
                        ..view
                    }
                    .inner();
                    let sections = sections_at(view).into_iter().map(|(_, sections)| sections);
                    (view, sections.collect())
                })
                .collect()
        };
        let titles = sections_at(view)
            .into_iter()
            .map(|(title, _)| {
                title.map(|title| {
                    Reflowed::new(|width| {
                        let line = Styled::new(&title.line(width), decision).to_string();
                        rows(&line, width).collect()
                    })
                })
            })
            .collect();
        let (short, verbose) = (at_each_width(Detail::Short), at_each_width(Detail::Verbose));
        let listed = |target: usize, index: usize, section: &Section| {
            let heading = section.heading.clone();
            let lines_at = |width: usize, marked: bool| {
                let (view, targets) = &short[width - NARROWEST];
                targets[target]
                    .get(index)
                    .map(|section| section_rows(section, *view, marked, decision))
                    .unwrap_or_default()
            };
            let details_at = |width: usize| {
                let (view, targets) = &verbose[width - NARROWEST];
                targets[target]
                    .iter()
                    .find(|section| section.heading == heading)
                    .map(|section| section_rows(section, *view, true, decision))
                    .unwrap_or_default()
            };
            let asked = matches!(heading, Heading::Action(_) | Heading::Reviews { .. });
            let marked = asked.then(|| Marked {
                lines: Reflowed::new(|width| lines_at(width, true)),
                details: Reflowed::new(details_at),
            });
            Listed {
                lines: Reflowed::new(|width| lines_at(width, false)),
                marked,
                heading,
                state: State::Unasked,
            }
        };
        let targets = short[0]
            .1
            .iter()
            .enumerate()
            .map(|(target, sections)| {
                sections
                    .iter()
                    .enumerate()
                    .map(|(index, section)| listed(target, index, section))
                    .collect()
            })
            .collect();
        Self {
            decision,
            titles,
            targets,
            pass: Pass::default(),
        }
    }

    fn restart(&mut self) {
        self.pass = Pass::default();
        for section in self.targets.iter_mut().flatten() {
            section.state = State::Unasked;
        }
    }

    fn start_target(&mut self) {
        self.finish_reviews();
        self.pass.target = Some(self.pass.target.map_or(0, |target| target + 1));
    }

    /// Marks the section of the current target that `question` asks about; a review's later
    /// questions stay on the reviews.
    fn arrive(&mut self, question: Question) {
        let asked_about = self.pass.target.and_then(|target| {
            let section = self.targets[target]
                .iter()
                .position(|section| section.heading.is_asked_by(question))?;
            Some((target, section))
        });
        if asked_about.is_some() && asked_about == self.pass.current {
            return;
        }
        self.finish_reviews();
        if let Some((target, section)) = asked_about {
            self.pass.current = asked_about;
            self.targets[target][section].state = State::Asked;
        }
    }

    /// Takes `answer`: folds a yes or no question's section, and counts what was answered.
    fn settle(&mut self, question: Question, answer: Answer) {
        self.pass.notes.clear();
        match (question, answer) {
            (Question::ConfirmDelete(_, worktrees), Answer::Confirmed(yes)) => {
                if yes {
                    self.pass.deleting += worktrees;
                    self.pass.answered += worktrees;
                }
            }
            (_, Answer::Confirmed(yes)) => {
                if let Some((target, section)) = self.pass.current {
                    self.targets[target][section].state = State::Answered(yes);
                }
                self.pass.answered += 1;
            }
            (_, Answer::Chosen(Choice::Keep)) => self.pass.answered += 1,
            (_, Answer::Chosen(Choice::KeepWithNext(after))) => self.pass.answered += 1 + after,
            (_, Answer::Chosen(_)) => {}
        }
    }

    /// Takes an answer given before going back, without asking.
    fn replay(&mut self, question: Question, answer: Answer) {
        self.arrive(question);
        self.settle(question, answer);
    }

    /// Folds the reviews once the questions move past them, and shows the plan again.
    fn finish_reviews(&mut self) {
        let Some((target, section)) = self.pass.current else {
            return;
        };
        let section = &mut self.targets[target][section];
        if matches!(section.heading, Heading::Reviews { .. }) && section.state == State::Asked {
            self.pass.review = None;
            section.state = State::Reviewed {
                deleting: self.pass.deleting,
            };
        }
    }

    fn review(&mut self, heading: &str, card: &dyn Reflow) {
        let lines = Reflowed::new(|width| {
            let card = Styled::new(&*card.at(width), self.decision).to_string();
            rows(&card, width).collect()
        });
        self.pass.review = Some((heading.to_owned(), lines));
    }

    fn note(&mut self, value: &dyn Reflow) {
        let lines = Reflowed::new(|width| {
            let note = Styled::new(&*value.at(width), self.decision).to_string();
            rows(&note, width).filter(|line| !line.is_empty()).collect()
        });
        self.pass.notes.push(lines);
    }

    /// The review's card, or the plan with each answered section folded, at `width` columns;
    /// `expanded` shows the current section's details.
    fn body(&self, width: usize, expanded: bool) -> Body {
        if let Some((_, card)) = &self.pass.review {
            let lines: Vec<String> = [String::new()]
                .into_iter()
                .chain(card.at(width).iter().cloned())
                .collect();
            return Body {
                lines,
                focus_from: 0,
                current_from: 0,
                focus_to: 0,
            };
        }
        let mut body = Body {
            lines: vec![String::new()],
            focus_from: 0,
            current_from: 0,
            focus_to: 0,
        };
        let inner = width.saturating_sub(INDENT.len());
        for (target, sections) in self.targets.iter().enumerate() {
            let title = self.titles[target].as_ref();
            let indent = if title.is_some() { INDENT } else { "" };
            let row_width = if title.is_some() { inner } else { width };
            if sections.is_empty() {
                continue;
            }
            if body.lines.len() > 1 {
                body.lines.push(String::new());
            }
            let group_from = body.lines.len() - 1;
            body.lines.extend(
                title
                    .map(|title| title.at(width).to_vec())
                    .unwrap_or_default(),
            );
            for (index, section) in sections.iter().enumerate() {
                let current = self.pass.current == Some((target, index));
                let lines = match (section.folded(self.decision), &section.marked) {
                    (Some(line), _) => rows(&line, row_width).collect(),
                    (None, Some(marked)) if current && expanded => {
                        marked.details.at(width).to_vec()
                    }
                    (None, Some(marked)) if current => marked.lines.at(width).to_vec(),
                    (None, _) => section.lines.at(width).to_vec(),
                };
                let start = body.lines.len();
                body.lines
                    .extend(lines.into_iter().map(|line| match line.is_empty() {
                        true => line,
                        false => format!("{indent}{line}"),
                    }));
                if current {
                    body.current_from = if index == 0 { group_from } else { start };
                    body.focus_from = group_from;
                    body.focus_to = body.lines.len();
                }
            }
        }
        body
    }
}

impl PlanView {
    /// Opens the view on the alternate screen over each target's sections, as `sections_at`
    /// gives them for `view` at another width or detail.
    pub fn open<'a>(
        decision: Decision,
        title: String,
        questions: usize,
        view: View,
        sections_at: impl Fn(View) -> Vec<Grouped<'a>>,
    ) -> io::Result<Self> {
        let keys = Keys::open()?;
        termios::tcflush(io::stdin(), QueueSelector::IFlush)?;
        keys::enter_alternate_screen()?;
        Ok(Self {
            keys,
            layout: Layout {
                decision,
                title,
                questions,
                outline: Outline::new(decision, view, sections_at),
                expanded: false,
                top: 0,
                size: Size::read(),
            },
        })
    }

    fn draw(&mut self, drawn: &str) -> io::Result<()> {
        let mut err = io::stderr();
        write!(err, "{ERASE_FROM_THE_TOP}{drawn}")?;
        err.flush()
    }
}

impl Layout {
    fn width(&self) -> usize {
        self.size.layout_width()
    }

    /// Lays out at `size` and brings the asked section back into sight.
    fn fit(&mut self, size: Size, question: &str, choices: &List<Answer>) {
        self.size = size;
        self.focus(&self.footer(question, choices));
    }

    /// Brings the current section into sight under as many lines above it as fit, or the question
    /// when it scrolls with the body.
    fn focus(&mut self, footer: &Footer) {
        let body = self.outline.body(self.width(), self.expanded);
        let height = self.body_height(footer);
        self.top = if !footer.scrolled.is_empty() {
            body.lines.len() + 1
        } else if body.focus_to - body.focus_from <= height {
            body.focus_to.saturating_sub(height).min(body.focus_from)
        } else {
            body.current_from
        };
    }

    /// The rows between the header's rule and the rule above the footer.
    fn body_height(&self, footer: &Footer) -> usize {
        usize::from(self.size.rows).saturating_sub(self.header().len() + 2 + footer.fixed.len())
    }

    /// The rows the view needs to show the whole question with its choices: the header, the
    /// rules, the question, the choices and the hint, and one body row, up to `TALLEST_NEEDED`.
    fn rows_needed(&self, question: &str, choices: &List<Answer>) -> usize {
        let footer = question_rows(question, self.width(), self.decision).len()
            + choices.rows(self.decision).len()
            + self.hint().len();
        (self.header().len() + 2 + footer + 1).min(TALLEST_NEEDED)
    }

    fn footer(&self, question: &str, choices: &List<Answer>) -> Footer {
        let mut asked: Vec<String> = self
            .outline
            .pass
            .notes
            .iter()
            .flat_map(|note| note.at(self.width()).iter().cloned())
            .collect();
        asked.extend(question_rows(question, self.width(), self.decision));
        let mut fixed = choices.rows(self.decision);
        fixed.extend(self.hint());
        let around = self.header().len() + 2;
        let fits_with_a_body_row = around + asked.len() + fixed.len() < usize::from(self.size.rows);
        if fits_with_a_body_row {
            asked.extend(fixed);
            return Footer {
                scrolled: Vec::new(),
                fixed: asked,
            };
        }
        Footer {
            scrolled: asked,
            fixed,
        }
    }

    /// The header with the question count on its right, or under it when the title doesn't fit
    /// beside it. A review's worktree is cut to fit, as the card names it in full.
    fn header(&self) -> Vec<String> {
        let strong = self.decision.style(style::HEADING);
        let number = (self.outline.pass.answered + 1).min(self.questions);
        let right = format!("question {number} of {}", self.questions);
        let review = &self.outline.pass.review;
        let (name, rest) = match review {
            Some((heading, _)) => heading.split_once(GAP).unwrap_or((heading, "")),
            None => self.title.split_once(GAP).unwrap_or((&self.title, "")),
        };
        let beside = self
            .width()
            .saturating_sub(measure_text_width(name) + 2 * GAP.len() + measure_text_width(&right));
        let cut_to_fit = review.is_some() && beside >= SHORTEST_WORKTREE;
        let one_row = measure_text_width(rest) <= beside || cut_to_fit;
        let room = if one_row {
            beside
        } else {
            self.width()
                .saturating_sub(measure_text_width(name) + GAP.len())
        };
        let rest = truncate_str(rest, room, self.decision.glyph(ELLIPSIS));
        let left = format!("{strong}{name}{strong:#}{GAP}{rest}");
        if !one_row {
            return vec![left, right];
        }
        let padding = self
            .width()
            .saturating_sub(measure_text_width(&left) + right.len());
        vec![format!("{left}{:padding$}{right}", "")]
    }

    /// The keys, on as many rows as the width needs.
    fn hint(&self) -> Vec<String> {
        let decision = self.decision;
        let in_review = self.outline.pass.review.is_some();
        let details = (!in_review).then(|| "V Details".to_owned());
        let keys = [
            decision.glyph(style::MOVE_KEYS).to_owned(),
            "Enter".to_owned(),
        ]
        .into_iter()
        .chain(details)
        .chain([
            format!("{} Scroll", decision.glyph(SCROLL_KEYS)),
            format!("{} Back", decision.glyph(BACK_KEY)),
            "Q Quit".to_owned(),
        ]);
        hint_rows(keys, self.width(), decision)
    }

    /// The whole frame, at most as many lines as the terminal has rows.
    fn frame(&mut self, question: &str, choices: &List<Answer>) -> String {
        let footer = self.footer(question, choices);
        self.frame_over(footer)
    }

    /// The rows the view needs while a live line stands in place of the question.
    fn rows_needed_reading(&self) -> usize {
        self.header().len() + 2 + 1 + 1
    }

    /// The frame with `line`, a live line, in place of the question, its choices and the hint.
    fn reading_frame(&mut self, line: String) -> String {
        self.frame_over(Footer {
            scrolled: Vec::new(),
            fixed: vec![line],
        })
    }

    fn frame_over(&mut self, footer: Footer) -> String {
        let height = self.body_height(&footer);
        let mut body = self.outline.body(self.width(), self.expanded).lines;
        if !footer.scrolled.is_empty() {
            body.push(String::new());
            body.extend(footer.scrolled);
        }
        let width = self.width();
        let header = self.header();
        framed(
            Frame {
                header,
                body,
                footer: footer.fixed,
            },
            &mut self.top,
            height,
            width,
            self.decision,
        )
    }

    fn scroll(&mut self, key: &Key, footer: &Footer) {
        self.top = scrolled(self.top, key, self.body_height(footer));
    }
}

/// A screen's lines: the header, a body that scrolls between two rules, and the footer.
pub struct Frame {
    pub header: Vec<String>,
    pub body: Vec<String>,
    pub footer: Vec<String>,
}

/// `frame` with `height` body rows from `top`, which it brings back within the body, and the
/// rules counting the lines out of sight.
pub fn framed(
    frame: Frame,
    top: &mut usize,
    height: usize,
    width: usize,
    decision: Decision,
) -> String {
    let Frame {
        header,
        body,
        footer,
    } = frame;
    *top = (*top).min(body.len().saturating_sub(height));
    let below = body.len().saturating_sub(*top + height);
    let mut lines = header;
    lines.push(rule(width, decision, *top, HIDDEN_ABOVE));
    let above = lines.len();
    lines.extend(body.into_iter().skip(*top).take(height));
    lines.resize(above + height, String::new());
    lines.push(rule(width, decision, below, HIDDEN_BELOW));
    lines.extend(footer);
    lines.join("\n")
}

/// The first body line in sight after `key` scrolls a body of `height` rows by a page.
pub fn scrolled(top: usize, key: &Key, height: usize) -> usize {
    let page = height.max(1);
    match key {
        Key::ArrowLeft | Key::PageUp => top.saturating_sub(page),
        Key::ArrowRight | Key::PageDown => top + page,
        Key::Home => 0,
        _ => usize::MAX,
    }
}

/// A rule `width` columns wide, ending with the count of lines it hides, if any.
fn rule(width: usize, decision: Decision, hidden: usize, glyph: Glyph) -> String {
    let hint = decision.style(style::HINT);
    let count = if hidden > 0 {
        format!(" {} {hidden} more", decision.glyph(glyph))
    } else {
        String::new()
    };
    let length = width.saturating_sub(measure_text_width(&count));
    let rule = decision.glyph(style::RULE).repeat(length);
    format!("{hint}{rule}{count}{hint:#}")
}

/// `keys` separated by bars, on as many grey rows of `width` columns as they need.
pub fn hint_rows(
    keys: impl IntoIterator<Item = String>,
    width: usize,
    decision: Decision,
) -> Vec<String> {
    let hint = decision.style(style::HINT);
    let mut rows: Vec<String> = Vec::new();
    for key in keys {
        match rows.last_mut() {
            Some(row) if measure_text_width(row) + 5 + measure_text_width(&key) <= width => {
                row.push_str("  |  ");
                row.push_str(&key);
            }
            _ => rows.push(key),
        }
    }
    rows.into_iter()
        .map(|row| format!("{hint}{row}{hint:#}"))
        .collect()
}

impl Ask for PlanView {
    fn width(&self) -> usize {
        Size::read().layout_width()
    }

    fn restart(&mut self) {
        self.layout.outline.restart();
    }

    fn start_target(&mut self) {
        self.layout.outline.start_target();
    }

    fn review(&mut self, heading: &str, card: &dyn Reflow) {
        self.layout.outline.review(heading, card);
    }

    fn note(&mut self, value: &dyn Reflow) {
        self.layout.outline.note(value);
    }

    fn replay(&mut self, question: Question, answer: Answer) {
        self.layout.outline.replay(question, answer);
    }

    fn ask(
        &mut self,
        question: Question,
        selected: Option<Answer>,
        can_go_back: bool,
    ) -> Result<Reply> {
        self.layout.outline.arrive(question);
        self.layout.expanded = false;
        let options: Vec<Answer> = match question {
            Question::Confirm(_) | Question::ConfirmDelete(..) => {
                vec![Answer::Confirmed(true), Answer::Confirmed(false)]
            }
            Question::Choose(_, choices) => choices.iter().cloned().map(Answer::Chosen).collect(),
        };
        let safe = question.safe_answer();
        let at = |answer| options.iter().position(|option| *option == answer);
        let mut choices = List::starting_on(&options, at(safe).unwrap_or_default(), "");
        if let Some(index) = selected.and_then(at) {
            choices = choices.highlighting(index);
        }
        let text = question.text().to_owned();
        self.layout.fit(Size::read(), &text, &choices);
        let reply = loop {
            let size = Size::read();
            if size != self.layout.size {
                self.layout.fit(size, &text, &choices);
            }
            let rows_needed = self.layout.rows_needed(&text, &choices);
            let too_small = self.layout.size.too_small(rows_needed);
            let drawn = match &too_small {
                Some(line) => line.clone(),
                None => self.layout.frame(&text, &choices),
            };
            self.draw(&drawn)?;
            let Event::Key(key) = self.keys.next()? else {
                continue;
            };
            match key {
                Key::Char('q') => break Reply::Quit,
                Key::CtrlC => break Reply::Stop,
                _ if too_small.is_some() => {}
                Key::Backspace if can_go_back => break Reply::Back,
                Key::Char('v') if self.layout.outline.pass.review.is_none() => {
                    self.layout.expanded = !self.layout.expanded;
                    self.layout.focus(&self.layout.footer(&text, &choices));
                }
                Key::ArrowLeft
                | Key::ArrowRight
                | Key::PageUp
                | Key::PageDown
                | Key::Home
                | Key::End => self
                    .layout
                    .scroll(&key, &self.layout.footer(&text, &choices)),
                key => {
                    if let Pressed::Answered(answer) = choices.press(&key) {
                        break Reply::Answered(answer);
                    }
                }
            }
        };
        if let Reply::Answered(answer) = &reply {
            self.layout.outline.settle(question, answer.clone());
        }
        Ok(reply)
    }

    /// Runs `read` on another thread and shows `reading` in the footer until it ends. Keys
    /// do nothing then, except Ctrl-C, which ends the running `git` calls and balai.
    fn read(&mut self, reading: &Reading, read: &mut (dyn FnMut() + Send)) -> Result<()> {
        let began = Instant::now();
        let (woken, wakes) = UnixStream::pair()?;
        thread::scope(|scope| {
            let worker = scope.spawn(move || {
                read();
                drop(wakes);
            });
            loop {
                self.layout.size = Size::read();
                let too_small = self
                    .layout
                    .size
                    .too_small(self.layout.rows_needed_reading());
                let drawn = match too_small {
                    Some(line) => line,
                    None => {
                        let width = self.layout.width();
                        let line = reading.line(began.elapsed(), width, self.layout.decision);
                        self.layout.reading_frame(line)
                    }
                };
                self.draw(&drawn)?;
                match self.keys.next_within(woken.as_fd(), TICK)? {
                    Some(Event::Key(Key::CtrlC)) => {
                        keys::interrupt()?;
                        loop {
                            thread::park();
                        }
                    }
                    None if worker.is_finished() => return Ok(()),
                    _ => {}
                }
            }
        })
    }
}

impl Listed {
    /// The one line an answered section folds to, `None` while it shows in full.
    fn folded(&self, decision: Decision) -> Option<String> {
        let done = decision.style(style::DONE);
        let muted = decision.style(style::MUTED);
        let done_mark = decision.glyph(style::DONE_MARK);
        match (&self.heading, self.state) {
            (Heading::Action(action), State::Answered(true)) => {
                let size = action
                    .size
                    .as_ref()
                    .map(|size| format!("{GAP}{size}"))
                    .unwrap_or_default();
                Some(format!(
                    "{done}{done_mark} {}{size}{done:#}",
                    action.accepted()
                ))
            }
            (Heading::Action(action), State::Answered(false)) => Some(format!(
                "{muted}{} {}{muted:#}",
                decision.glyph(style::KEPT_MARK),
                action.declined()
            )),
            (Heading::Reviews { count, .. }, State::Reviewed { deleting }) => Some(format!(
                "{done}{done_mark} Decided on {count}: deleting {deleting}, keeping {}{done:#}",
                count.saturating_sub(deleting)
            )),
            _ => None,
        }
    }
}

/// The rows of `section` at `view`, with the marker in place of its heading's sigil when
/// `marked`.
fn section_rows(section: &Section, view: View, marked: bool, decision: Decision) -> Vec<String> {
    let mark = marked.then_some((style::SELECTED_MARK, style::SELECTED.bold()));
    let text = Styled::new(&section.lines(view, mark), decision).to_string();
    let mut rows: Vec<String> = rows(&text, view.width).collect();
    let glyph = decision.glyph(style::SELECTED_MARK);
    // A row cut to the width lost its styles, the marker's too.
    if marked
        && let Some(first) = rows.first_mut()
        && let Some(rest) = first.strip_prefix(glyph)
    {
        let marker = decision.style(style::SELECTED.bold());
        *first = format!("{marker}{glyph}{marker:#}{rest}");
    }
    rows
}

/// The lines of `text` as the frame's rows at `width` columns: a line wider than that loses its
/// styling to break where the terminal would wrap it.
pub fn rows(text: &str, width: usize) -> impl Iterator<Item = String> + '_ {
    text.lines().flat_map(move |line| {
        if measure_text_width(line) <= width {
            vec![line.to_owned()]
        } else {
            display::split_to_width(&strip_ansi_codes(line), width)
        }
    })
}

/// The question's lines as the frame's rows at `width` columns, with a wider word broken.
pub fn question_rows(question: &str, width: usize, decision: Decision) -> Vec<String> {
    question::asked_lines(question, width, decision)
        .iter()
        .flat_map(|line| rows(line, width))
        .collect()
}

/// The header's left for a plan of `size` over `targets` targets with a question.
pub fn title(size: Option<crate::size::Size>, targets: usize) -> String {
    let targets = display::count(targets, "cleanup");
    match size {
        Some(size) => format!("Clean{GAP}{size} to free in {targets}"),
        None => format!("Clean{GAP}{targets}"),
    }
}

impl question::Lettered for Answer {
    fn letter(&self) -> char {
        match self {
            Answer::Confirmed(true) => 'y',
            Answer::Confirmed(false) => 'n',
            Answer::Chosen(choice) => choice.letter(),
        }
    }
}

impl std::fmt::Display for Answer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Answer::Confirmed(true) => f.write_str("Yes"),
            Answer::Confirmed(false) => f.write_str("No"),
            Answer::Chosen(choice) => choice.fmt(f),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::size::Size;
    use crate::target::{Action, Verb};

    const VIEW: View = View {
        width: 80,
        dry_run: false,
        detail: Detail::Short,
        plan_view: true,
    };
    const REMOVE: Question = Question::Confirm("Remove 4 merged worktrees?");
    const RUN: Question = Question::Confirm("Run brew autoremove?");

    fn merged() -> Heading {
        Heading::Action(Action {
            verb: Verb::Remove,
            object: "4 merged worktrees".to_owned(),
            size: Some("44.9 MB".to_owned()),
            more: vec!["and their 4 branches".to_owned()],
        })
    }

    fn reviews() -> Heading {
        Heading::Reviews {
            count: 5,
            size: Size {
                bytes: 2_000,
                is_lower_bound: false,
            },
        }
    }

    fn stale() -> Heading {
        Heading::Action(Action {
            verb: Verb::CleanUp,
            object: "git's records of deleted worktrees in 2 repositories".to_owned(),
            size: None,
            more: Vec::new(),
        })
    }

    fn brew() -> Heading {
        run("brew autoremove")
    }

    fn run(title: &str) -> Heading {
        Heading::Action(Action {
            verb: Verb::Run,
            object: title.to_owned(),
            size: Some("size unknown until it runs".to_owned()),
            more: Vec::new(),
        })
    }

    /// A section that lists one row under its heading past the short plan.
    fn listing(heading: Heading, view: View) -> Section<'static> {
        Section::new(heading, move |f, _| match view.detail {
            Detail::Short => Ok(()),
            Detail::Items | Detail::Verbose => writeln!(f, "  listed at {} columns", view.width),
        })
    }

    fn plain(line: &'static str) -> Section<'static> {
        Section::new(Heading::Plain, move |f, _| writeln!(f, "{line}"))
    }

    /// A target's heading over its sections.
    fn group<'a>(name: &str, sections: Vec<Section<'a>>) -> Grouped<'a> {
        let title = Title {
            name: name.to_owned(),
            detail: None,
        };
        (Some(title), sections)
    }

    /// The worktrees target with its merged question, five reviews and its recent worktrees,
    /// then brew autoremove.
    fn outline() -> Outline {
        Outline::new(Decision::PLAIN, VIEW, |view| {
            vec![
                group(
                    "Worktrees",
                    vec![
                        listing(merged(), view),
                        listing(reviews(), view),
                        plain("- Keep 2 used in the last 3 days"),
                    ],
                ),
                group("Homebrew", vec![listing(brew(), view)]),
            ]
        })
    }

    fn plan(outline: &Outline) -> Vec<String> {
        outline.body(80, false).lines
    }

    #[test]
    fn a_question_marks_the_section_of_its_target_that_it_asks_about() {
        let mut outline = outline();

        outline.start_target();
        outline.arrive(REMOVE);

        assert_eq!(
            plan(&outline),
            [
                "",
                "Worktrees",
                "  > Remove 4 merged worktrees  44.9 MB · and their 4 branches",
                "  ? 5 need your decision  2.0 kB",
                "  - Keep 2 used in the last 3 days",
                "",
                "Homebrew",
                "  + Run brew autoremove  size unknown until it runs",
            ]
        );
    }

    #[test]
    fn a_question_finds_its_section_by_what_it_asks_about_not_by_its_place() {
        let mut outline = Outline::new(Decision::PLAIN, VIEW, |view| {
            vec![group(
                "Worktrees",
                vec![listing(reviews(), view), listing(merged(), view)],
            )]
        });

        outline.start_target();
        outline.arrive(REMOVE);

        assert_eq!(
            plan(&outline),
            [
                "",
                "Worktrees",
                "  ? 5 need your decision  2.0 kB",
                "  > Remove 4 merged worktrees  44.9 MB · and their 4 branches",
            ]
        );
    }

    #[test]
    fn a_yes_folds_the_section_to_what_will_happen_with_its_size() {
        let mut outline = outline();

        outline.start_target();
        outline.replay(REMOVE, Answer::Confirmed(true));

        assert_eq!(
            plan(&outline)[2],
            "  + Will remove 4 merged worktrees  44.9 MB"
        );
    }

    #[test]
    fn a_no_folds_a_removal_to_what_is_kept_and_a_command_to_what_wont_run() {
        let mut outline = outline();

        outline.start_target();
        outline.replay(REMOVE, Answer::Confirmed(false));
        outline.start_target();
        outline.replay(RUN, Answer::Confirmed(false));

        assert_eq!(
            plan(&outline),
            [
                "",
                "Worktrees",
                "  - Will keep 4 merged worktrees",
                "  ? 5 need your decision  2.0 kB",
                "  - Keep 2 used in the last 3 days",
                "",
                "Homebrew",
                "  - Won't run brew autoremove",
            ]
        );
    }

    #[test]
    fn a_yes_without_a_size_folds_to_what_will_happen_alone() {
        let mut outline = Outline::new(Decision::PLAIN, VIEW, |view| {
            vec![group("Worktrees", vec![listing(stale(), view)])]
        });

        outline.start_target();
        outline.replay(REMOVE, Answer::Confirmed(true));

        assert_eq!(
            plan(&outline),
            [
                "",
                "Worktrees",
                "  + Will clean up git's records of deleted worktrees in 2 repositories"
            ]
        );
    }

    #[test]
    fn a_no_to_a_title_with_two_spaces_folds_to_the_whole_title() {
        let mut outline = Outline::new(Decision::PLAIN, VIEW, |view| {
            vec![group("sweep", vec![listing(run("sweep  caches"), view)])]
        });

        outline.start_target();
        outline.replay(RUN, Answer::Confirmed(false));

        assert_eq!(plan(&outline), ["", "sweep", "  - Won't run sweep  caches"]);
    }

    #[test]
    fn a_fold_wider_than_the_view_breaks_at_its_width_with_its_title_whole() {
        let title =
            "sweep the caches of every simulator, runtime and device support folder on this Mac";
        let mut outline = Outline::new(Decision::PLAIN, VIEW, |view| {
            vec![group("sweep", vec![listing(run(title), view)])]
        });

        outline.start_target();
        outline.replay(RUN, Answer::Confirmed(true));

        assert_eq!(
            plan(&outline),
            [
                "",
                "sweep",
                "  + Will run sweep the caches of every simulator, runtime and device support fol",
                "  der on this Mac  size unknown until it runs",
            ]
        );
    }

    const REVIEW: Question = Question::Choose(
        "What should happen to this worktree?",
        &[Choice::Keep, Choice::KeepWithNext(3), Choice::Delete],
    );
    const DELETE: Question = Question::ConfirmDelete("Delete this worktree?", 1);

    #[test]
    fn the_reviews_fold_to_how_many_are_deleted_and_kept_once_the_questions_move_on() {
        let mut outline = outline();

        outline.start_target();
        outline.replay(REMOVE, Answer::Confirmed(true));
        outline.replay(REVIEW, Answer::Chosen(Choice::Delete));
        outline.replay(DELETE, Answer::Confirmed(true));
        outline.replay(REVIEW, Answer::Chosen(Choice::KeepWithNext(3)));
        outline.start_target();
        outline.arrive(RUN);

        assert_eq!(
            plan(&outline),
            [
                "",
                "Worktrees",
                "  + Will remove 4 merged worktrees  44.9 MB",
                "  + Decided on 5: deleting 1, keeping 4",
                "  - Keep 2 used in the last 3 days",
                "",
                "Homebrew",
                "  > Run brew autoremove  size unknown until it runs",
            ]
        );
    }

    #[test]
    fn a_review_keeps_the_reviews_marked_until_another_section_is_asked_about() {
        let mut outline = outline();

        outline.start_target();
        outline.replay(REMOVE, Answer::Confirmed(false));
        outline.replay(REVIEW, Answer::Chosen(Choice::Delete));
        outline.replay(DELETE, Answer::Confirmed(false));
        outline.arrive(REVIEW);

        assert_eq!(
            plan(&outline)[2..4],
            [
                "  - Will keep 4 merged worktrees",
                "  > 5 need your decision  2.0 kB",
            ]
        );
    }

    #[test]
    fn the_answered_count_takes_each_yes_or_no_each_review_decided_and_the_reviews_kept_with_one() {
        let mut outline = outline();
        let mut answered = Vec::new();
        let mut replay = |outline: &mut Outline, question, answer| {
            outline.replay(question, answer);
            answered.push(outline.pass.answered);
        };

        outline.start_target();
        replay(&mut outline, REMOVE, Answer::Confirmed(false));
        replay(&mut outline, REVIEW, Answer::Chosen(Choice::Delete));
        replay(&mut outline, DELETE, Answer::Confirmed(false));
        replay(&mut outline, REVIEW, Answer::Chosen(Choice::Delete));
        replay(&mut outline, DELETE, Answer::Confirmed(true));
        replay(
            &mut outline,
            REVIEW,
            Answer::Chosen(Choice::KeepWithNext(3)),
        );
        outline.start_target();
        replay(&mut outline, RUN, Answer::Confirmed(true));

        assert_eq!(answered, [1, 1, 1, 1, 2, 6, 7]);
    }

    #[test]
    fn the_details_show_the_marked_sections_verbose_listing_apart_from_the_sections_around_it() {
        let mut outline = outline();

        outline.start_target();
        outline.arrive(REMOVE);

        assert_eq!(
            outline.body(60, true).lines,
            [
                "",
                "Worktrees",
                "  > Remove 4 merged worktrees",
                "    44.9 MB · and their 4 branches",
                "    listed at 58 columns",
                "  ? 5 need your decision  2.0 kB",
                "  - Keep 2 used in the last 3 days",
                "",
                "Homebrew",
                "  + Run brew autoremove  size unknown until it runs",
            ]
        );
    }

    #[test]
    fn going_back_shows_every_section_in_full_again() {
        let mut outline = outline();
        let unanswered = plan(&outline);

        outline.start_target();
        outline.replay(REMOVE, Answer::Confirmed(true));
        outline.replay(REVIEW, Answer::Chosen(Choice::Keep));
        outline.restart();

        assert_eq!(plan(&outline), unanswered);
        assert_eq!(outline.pass.answered, 0);
    }

    #[test]
    fn a_marked_heading_wider_than_the_view_keeps_the_marker_in_colour() {
        let colour = Decision {
            colour: true,
            unicode: false,
        };
        let mut outline = Outline::new(colour, VIEW, |view| {
            vec![group("Worktrees", vec![listing(stale(), view)])]
        });

        outline.start_target();
        outline.arrive(REMOVE);

        assert_eq!(
            outline.body(80, false).lines[2..],
            [
                "  \x1b[1m\x1b[36m>\x1b[0m Clean up git's records of deleted worktrees in 2 repositories"
            ]
        );
        assert_eq!(
            outline.body(40, false).lines[2..],
            [
                "  \x1b[1m\x1b[36m>\x1b[0m Clean up git's records of deleted wo",
                "  rktrees in 2 repositories",
            ]
        );
    }

    const YES_OR_NO: [Answer; 2] = [Answer::Confirmed(true), Answer::Confirmed(false)];
    const REVIEW_CHOICES: [Answer; 3] = [
        Answer::Chosen(Choice::Keep),
        Answer::Chosen(Choice::KeepWithNext(3)),
        Answer::Chosen(Choice::Delete),
    ];

    fn layout(outline: Outline, columns: u16, rows: u16) -> Layout {
        Layout {
            decision: Decision::PLAIN,
            title: "Clean  2.6 GB to free in 2 cleanups".to_owned(),
            questions: 7,
            outline,
            expanded: false,
            top: 0,
            size: keys::Size { columns, rows },
        }
    }

    /// The plan with the merged question asked.
    fn asking_to_remove() -> Outline {
        let mut outline = outline();
        outline.start_target();
        outline.arrive(REMOVE);
        outline
    }

    /// A review's card in place of the plan, with the review's question asked.
    fn reviewing() -> Outline {
        let mut outline = outline();
        outline.start_target();
        outline.replay(REMOVE, Answer::Confirmed(true));
        let card: String = (1..=12).map(|row| format!("card row {row}\n")).collect();
        outline.review("app  feat/a-branch-with-a-long-name-to-cut", &card);
        outline.arrive(REVIEW);
        outline
    }

    fn frame(layout: &mut Layout, question: Question, choices: &[Answer]) -> Vec<String> {
        let choices = List::starting_on(choices, 0, "");
        let frame = layout.frame(question.text(), &choices);
        frame.lines().map(str::to_owned).collect()
    }

    #[test]
    fn a_frame_has_as_many_rows_as_the_terminal_and_none_wider_than_the_layout() {
        let fits_at_every_size = |outline: Outline, question: Question, answers: &[Answer]| {
            let choices = List::starting_on(answers, 0, "");
            let mut layout = layout(outline, 40, 30);
            for columns in 40..=100 {
                layout.size.columns = columns;
                let rows_needed = layout.rows_needed(question.text(), &choices);
                for rows in rows_needed..=30 {
                    let rows = u16::try_from(rows).unwrap();
                    layout.fit(keys::Size { columns, rows }, question.text(), &choices);

                    let frame = frame(&mut layout, question, answers);

                    assert_eq!(frame.len(), usize::from(rows), "at {columns}x{rows}");
                    let widest = frame.iter().map(|row| measure_text_width(row)).max();
                    assert!(
                        widest <= Some(usize::from(columns).min(80)),
                        "at {columns}x{rows}: {frame:#?}"
                    );
                }
            }
        };

        fits_at_every_size(asking_to_remove(), REMOVE, &YES_OR_NO);
        fits_at_every_size(reviewing(), REVIEW, &REVIEW_CHOICES);
    }

    #[test]
    fn the_rules_count_the_body_lines_out_of_sight_above_and_below() {
        let rules = |outline: Outline, question: Question| {
            let mut layout = layout(outline, 80, 10);
            let choices = List::starting_on(&YES_OR_NO, 0, "");
            layout.fit(layout.size, question.text(), &choices);
            frame(&mut layout, question, &YES_OR_NO)[1..6].to_vec()
        };
        let mut asking_to_run = outline();
        asking_to_run.start_target();
        asking_to_run.replay(REMOVE, Answer::Confirmed(true));
        asking_to_run.start_target();
        asking_to_run.arrive(RUN);

        assert_eq!(plan(&asking_to_remove()).len(), 8);
        assert_eq!(
            rules(asking_to_remove(), REMOVE),
            [
                "--------------------------------------------------------------------------------",
                "",
                "Worktrees",
                "  > Remove 4 merged worktrees  44.9 MB · and their 4 branches",
                "----------------------------------------------------------------------- v 5 more",
            ]
        );
        assert_eq!(
            rules(asking_to_run, RUN),
            [
                "----------------------------------------------------------------------- ^ 5 more",
                "",
                "Homebrew",
                "  > Run brew autoremove  size unknown until it runs",
                "--------------------------------------------------------------------------------",
            ]
        );
    }

    #[test]
    fn scrolling_moves_by_a_page_and_stops_at_either_end() {
        let mut layout = layout(reviewing(), 80, 12);
        let choices = List::starting_on(&REVIEW_CHOICES, 0, "");
        let mut top_after = |key: Key| {
            let footer = layout.footer(REVIEW.text(), &choices);
            layout.scroll(&key, &footer);
            let frame = frame(&mut layout, REVIEW, &REVIEW_CHOICES);
            frame[2..6].join(", ")
        };

        let first_page = ", card row 1, card row 2, card row 3";
        let last_page = "card row 9, card row 10, card row 11, card row 12";
        assert_eq!(
            top_after(Key::ArrowRight),
            "card row 4, card row 5, card row 6, card row 7"
        );
        assert_eq!(
            top_after(Key::PageDown),
            "card row 8, card row 9, card row 10, card row 11"
        );
        assert_eq!(top_after(Key::ArrowRight), last_page);
        assert_eq!(top_after(Key::ArrowRight), last_page);
        assert_eq!(
            top_after(Key::ArrowLeft),
            "card row 5, card row 6, card row 7, card row 8"
        );
        assert_eq!(
            top_after(Key::PageUp),
            "card row 1, card row 2, card row 3, card row 4"
        );
        assert_eq!(top_after(Key::ArrowLeft), first_page);
        assert_eq!(top_after(Key::ArrowLeft), first_page);
        assert_eq!(top_after(Key::End), last_page);
        assert_eq!(top_after(Key::Home), first_page);
    }

    #[test]
    fn a_terminal_too_short_for_the_whole_question_scrolls_it_under_the_plan_and_keeps_the_choices()
    {
        let mut outline = reviewing();
        outline.note(&"The worktree has changes you haven't committed".to_owned());
        let mut layout = layout(outline, 80, 9);
        let choices = List::starting_on(&REVIEW_CHOICES, 0, "");
        assert_eq!(
            layout
                .size
                .too_small(layout.rows_needed(REVIEW.text(), &choices)),
            None
        );
        layout.fit(layout.size, REVIEW.text(), &choices);

        let frame = frame(&mut layout, REVIEW, &REVIEW_CHOICES);

        assert_eq!(
            frame,
            [
                "app  feat/a-branch-with-a-long-name-to-cut                       question 2 of 7",
                "---------------------------------------------------------------------- ^ 14 more",
                "The worktree has changes you haven't committed",
                "? What should happen to this worktree?",
                "--------------------------------------------------------------------------------",
                "> k  Keep it",
                "  a  Keep it and the other 3",
                "  d  Delete the worktree...",
                "up/down  |  Enter  |  left/right Scroll  |  Bksp Back  |  Q Quit",
            ]
        );
    }

    #[test]
    fn the_view_needs_its_header_rules_question_choices_hint_and_one_body_row_up_to_24() {
        let yes_or_no = List::starting_on(&YES_OR_NO, 0, "");
        let review = List::starting_on(&REVIEW_CHOICES, 0, "");
        let long = "word ".repeat(200);

        let wide = layout(asking_to_remove(), 80, 24);
        let narrow = layout(asking_to_remove(), 40, 24);
        let reviewing = layout(reviewing(), 80, 24);

        assert_eq!(
            wide.rows_needed(REMOVE.text(), &yes_or_no),
            1 + 2 + 1 + 2 + 1 + 1
        );
        assert_eq!(
            narrow.rows_needed(REMOVE.text(), &yes_or_no),
            2 + 2 + 1 + 2 + 3 + 1
        );
        assert_eq!(
            reviewing.rows_needed(REVIEW.text(), &review),
            1 + 2 + 1 + 3 + 1 + 1
        );
        assert_eq!(narrow.rows_needed(&long, &yes_or_no), 24);
    }

    #[test]
    fn expanded_details_keep_the_answers_above_them_in_sight_when_they_fit() {
        let mut outline = Outline::new(Decision::PLAIN, VIEW, |view| {
            vec![
                group("Worktrees", vec![listing(merged(), view)]),
                group("Homebrew", vec![listing(brew(), view)]),
                group("mise", vec![listing(run("mise prune"), view)]),
            ]
        });
        outline.start_target();
        outline.replay(REMOVE, Answer::Confirmed(true));
        outline.start_target();
        outline.arrive(RUN);
        let mut layout = layout(outline, 80, 12);
        layout.expanded = true;
        let choices = List::starting_on(&YES_OR_NO, 0, "");
        layout.fit(layout.size, RUN.text(), &choices);

        let frame = frame(&mut layout, RUN, &YES_OR_NO);

        assert_eq!(
            frame[2..7],
            [
                "  + Will remove 4 merged worktrees  44.9 MB",
                "",
                "Homebrew",
                "  > Run brew autoremove  size unknown until it runs",
                "    listed at 78 columns",
            ]
        );
    }

    #[test]
    fn a_new_size_brings_the_asked_section_back_into_sight() {
        let asked = "  > Remove 4 merged worktrees  44.9 MB · and their 4 branches".to_owned();
        let choices = List::starting_on(&YES_OR_NO, 0, "");
        let mut layout = layout(asking_to_remove(), 80, 9);
        let footer = layout.footer(REMOVE.text(), &choices);
        layout.scroll(&Key::Home, &footer);
        assert!(!frame(&mut layout, REMOVE, &YES_OR_NO).contains(&asked));

        let taller = keys::Size {
            columns: 80,
            rows: 10,
        };
        layout.fit(taller, REMOVE.text(), &choices);

        assert!(frame(&mut layout, REMOVE, &YES_OR_NO).contains(&asked));
    }
}
