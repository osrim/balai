use std::io::{self, Write};

use anyhow::Result;
use console::{Key, measure_text_width, strip_ansi_codes, truncate_str};
use rustix::termios::{self, QueueSelector};

use crate::display;
use crate::keys::{self, Event, Keys};
use crate::prompt::{Answer, Ask, Choice, Question, Reply};
use crate::question::{self, Field, List, Pressed};
use crate::review::DELETE_QUESTION;
use crate::screen::{Render, Styled};
use crate::style::{self, Glyph};
use crate::term::Decision;

/// The plan view draws every line within this many columns, the narrowest it opens in.
pub const WIDTH: usize = 80;

const TO_THE_TOP: &str = "\x1b[H";
const ERASE_BELOW: &str = "\x1b[J";
const GAP: &str = "  ";
const REVIEW_VERB: &str = "Review";

const MARKER: Glyph = Glyph {
    unicode: "➤",
    ascii: ">",
};
const KEPT_MARK: Glyph = Glyph {
    unicode: "·",
    ascii: "-",
};
const RULE: Glyph = Glyph {
    unicode: "─",
    ascii: "-",
};
const HIDDEN_ABOVE: Glyph = Glyph {
    unicode: "↑",
    ascii: "^",
};
const HIDDEN_BELOW: Glyph = Glyph {
    unicode: "↓",
    ascii: "v",
};
const MOVE_KEYS: Glyph = Glyph {
    unicode: "↑↓",
    ascii: "up/down",
};
const SCROLL_KEYS: Glyph = Glyph {
    unicode: "←→",
    ascii: "left/right",
};
const ELLIPSIS: Glyph = Glyph {
    unicode: "…",
    ascii: "...",
};
const BACK_KEY: Glyph = Glyph {
    unicode: "⌫",
    ascii: "Bksp",
};

/// The plan on the alternate screen, which asks every question with the plan, or a review's
/// card, above the question. Dropping it leaves the alternate screen and restores the terminal.
pub struct PlanView {
    keys: Keys,
    decision: Decision,
    /// The left of the header outside a review, such as `Clean  2.6 GB in 8 targets`.
    title: String,
    questions: usize,
    /// Each target's plan, cut into its sections.
    targets: Vec<Vec<Section>>,
    pass: Pass,
    /// The first body line in sight.
    top: usize,
}

/// A run of plan lines between blank lines.
struct Section {
    lines: Vec<String>,
    /// Set when the section lists what a question asks about.
    heading: Option<Heading>,
    state: State,
}

/// What a section's first line says, as in `✓ Remove 4 landed worktrees  44.9 MB · deletes 4
/// branches`.
struct Heading {
    verb: String,
    object: String,
    size: Option<String>,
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
    /// How many of the current target's sections were asked about.
    asked_in_target: usize,
    current: Option<(usize, usize)>,
    answered: usize,
    deleting: usize,
    /// The review's header and card, which replace the plan.
    review: Option<(String, Vec<String>)>,
    notes: Vec<String>,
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
    /// The folded lines above the current section, or the section itself without them.
    focus_from: usize,
    current_from: usize,
    focus_to: usize,
}

impl PlanView {
    /// Opens the view on the alternate screen over each target's plan, as `plans` render it at
    /// `WIDTH` columns.
    pub fn open(
        decision: Decision,
        title: String,
        questions: usize,
        plans: &[Box<dyn Render + '_>],
    ) -> io::Result<Self> {
        let keys = Keys::open()?;
        termios::tcflush(io::stdin(), QueueSelector::IFlush)?;
        keys::enter_alternate_screen()?;
        let targets = plans
            .iter()
            .map(|plan| sections(&Styled::new(&**plan, decision).to_string(), decision))
            .collect();
        Ok(Self {
            keys,
            decision,
            title,
            questions,
            targets,
            pass: Pass::default(),
            top: 0,
        })
    }

    /// Marks the section `question` asks about; a review's later questions stay on its section.
    fn arrive(&mut self, question: Question) {
        let in_review = self
            .current_heading()
            .is_some_and(|heading| heading.verb == REVIEW_VERB);
        let confirms_delete = matches!(question, Question::Confirm(DELETE_QUESTION));
        if confirms_delete || (in_review && matches!(question, Question::Choose(..))) {
            return;
        }
        self.finish_reviews();
        let Some(target) = self.pass.target else {
            return;
        };
        let next = self.targets[target]
            .iter()
            .enumerate()
            .filter(|(_, section)| section.heading.is_some())
            .nth(self.pass.asked_in_target)
            .map(|(index, _)| index);
        if let Some(section) = next {
            self.pass.asked_in_target += 1;
            self.pass.current = Some((target, section));
            self.targets[target][section].state = State::Asked;
        }
    }

    fn current_heading(&self) -> Option<&Heading> {
        let (target, section) = self.pass.current?;
        self.targets[target][section].heading.as_ref()
    }

    /// Takes `answer`: folds a yes or no question's section, and counts what was answered.
    fn settle(&mut self, question: Question, answer: Answer) {
        self.pass.notes.clear();
        let confirms_delete = matches!(question, Question::Confirm(DELETE_QUESTION));
        match answer {
            Answer::Confirmed(yes) if confirms_delete => {
                if yes {
                    self.pass.deleting += 1;
                    self.pass.answered += 1;
                }
            }
            Answer::Confirmed(yes) => {
                if let Some((target, section)) = self.pass.current {
                    self.targets[target][section].state = State::Answered(yes);
                }
                self.pass.answered += 1;
            }
            Answer::Chosen(Choice::Keep) => self.pass.answered += 1,
            Answer::Chosen(Choice::KeepWithNext(after)) => self.pass.answered += 1 + after,
            Answer::Chosen(_) => {}
        }
    }

    /// Folds the reviews once the questions move past them, and shows the plan again.
    fn finish_reviews(&mut self) {
        let Some((target, section)) = self.pass.current else {
            return;
        };
        let section = &mut self.targets[target][section];
        let is_review = section
            .heading
            .as_ref()
            .is_some_and(|heading| heading.verb == REVIEW_VERB);
        if is_review && section.state == State::Asked {
            self.pass.review = None;
            section.state = State::Reviewed {
                deleting: self.pass.deleting,
            };
        }
    }

    /// The review's card, or the plan with each answered section folded.
    fn body(&self) -> Body {
        if let Some((_, card)) = &self.pass.review {
            let lines: Vec<String> = [String::new()].into_iter().chain(card.clone()).collect();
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
        let mut folded_from: Option<usize> = None;
        let sections = self
            .targets
            .iter()
            .enumerate()
            .flat_map(|(target, sections)| {
                sections
                    .iter()
                    .enumerate()
                    .map(move |(index, section)| ((target, index), section))
            });
        for (at, section) in sections {
            let separate = body.lines.len() > 1;
            if let Some(line) = section.folded(self.decision) {
                if folded_from.is_none() {
                    if separate {
                        body.lines.push(String::new());
                    }
                    folded_from = Some(body.lines.len() - 1);
                }
                body.lines.push(line);
                continue;
            }
            if separate {
                body.lines.push(String::new());
            }
            let start = body.lines.len() - 1;
            if self.pass.current == Some(at) {
                body.lines.extend(section.marked(self.decision));
                body.current_from = start;
                body.focus_from = folded_from.unwrap_or(start);
                body.focus_to = body.lines.len();
            } else {
                body.lines.extend(section.lines.iter().cloned());
            }
            folded_from = None;
        }
        body
    }

    /// Brings the current section into sight, with the folded lines above it when they fit, or
    /// the question when it scrolls with the body.
    fn focus(&mut self, footer: &Footer) {
        let body = self.body();
        let height = self.body_height(footer);
        self.top = if !footer.scrolled.is_empty() {
            body.lines.len() + 1
        } else if body.focus_to - body.focus_from <= height {
            body.focus_from
        } else {
            body.current_from
        };
    }

    /// The rows between the header's rule and the rule above the footer.
    fn body_height(&self, footer: &Footer) -> usize {
        usize::from(keys::size().1).saturating_sub(3 + footer.fixed.len())
    }

    fn footer(&self, question: &str, choices: &List<Answer>) -> Footer {
        let mut asked = self.pass.notes.clone();
        asked.extend(question_rows(question));
        let mut fixed = choices.rows(self.decision);
        fixed.push(self.hint());
        let fits_with_a_body_row = 3 + asked.len() + fixed.len() < usize::from(keys::size().1);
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

    /// The header on one line: a worktree too long to fit is cut, as the card names it in full.
    fn header(&self) -> String {
        let strong = self.decision.style(style::HEADING);
        let number = (self.pass.answered + 1).min(self.questions);
        let right = format!("{number} / {}", self.questions);
        let left = match &self.pass.review {
            Some((heading, _)) => {
                let (review, worktree) = heading.split_once(GAP).unwrap_or((heading, ""));
                let room = WIDTH.saturating_sub(
                    measure_text_width(review) + 2 * GAP.len() + measure_text_width(&right),
                );
                let worktree = truncate_str(worktree, room, self.decision.glyph(ELLIPSIS));
                format!("{strong}{review}{strong:#}{GAP}{worktree}")
            }
            None => {
                let (clean, rest) = self.title.split_once(GAP).unwrap_or((&self.title, ""));
                format!("{strong}{clean}{strong:#}{GAP}{rest}")
            }
        };
        let padding = WIDTH.saturating_sub(measure_text_width(&left) + right.len());
        format!("{left}{:padding$}{right}", "")
    }

    fn rule(&self, hidden: usize, glyph: Glyph) -> String {
        let hint = self.decision.style(style::HINT);
        let count = if hidden > 0 {
            format!(" {} {hidden} more", self.decision.glyph(glyph))
        } else {
            String::new()
        };
        let length = WIDTH - measure_text_width(&count);
        let rule = self.decision.glyph(RULE).repeat(length);
        format!("{hint}{rule}{count}{hint:#}")
    }

    fn hint(&self) -> String {
        let decision = self.decision;
        let hint = decision.style(style::HINT);
        format!(
            "{hint}{}  |  Enter  |  {} Scroll  |  {} Back  |  Q Quit{hint:#}",
            decision.glyph(MOVE_KEYS),
            decision.glyph(SCROLL_KEYS),
            decision.glyph(BACK_KEY),
        )
    }

    /// The whole frame, at most as many lines as the terminal has rows.
    fn frame(&mut self, question: &str, choices: &List<Answer>) -> String {
        let footer = self.footer(question, choices);
        let height = self.body_height(&footer);
        let mut body = self.body().lines;
        if !footer.scrolled.is_empty() {
            body.push(String::new());
            body.extend(footer.scrolled);
        }
        self.top = self.top.min(body.len().saturating_sub(height));
        let below = body.len().saturating_sub(self.top + height);
        let mut lines = vec![self.header(), self.rule(self.top, HIDDEN_ABOVE)];
        lines.extend(body.into_iter().skip(self.top).take(height));
        lines.resize(2 + height, String::new());
        lines.push(self.rule(below, HIDDEN_BELOW));
        lines.extend(footer.fixed);
        lines.join("\n")
    }

    fn scroll(&mut self, key: &Key, footer: &Footer) {
        let page = self.body_height(footer).max(1);
        self.top = match key {
            Key::ArrowLeft | Key::PageUp => self.top.saturating_sub(page),
            Key::ArrowRight | Key::PageDown => self.top + page,
            Key::Home => 0,
            _ => usize::MAX,
        };
    }

    fn draw(&mut self, drawn: &str) -> io::Result<()> {
        let mut err = io::stderr();
        write!(err, "{TO_THE_TOP}{ERASE_BELOW}{drawn}")?;
        err.flush()
    }
}

impl Ask for PlanView {
    fn width(&self) -> usize {
        WIDTH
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
        self.pass.asked_in_target = 0;
    }

    fn review(&mut self, heading: &str, card: &dyn Render) {
        let card = Styled::new(card, self.decision).to_string();
        let lines = rows(&card).collect();
        self.pass.review = Some((heading.to_owned(), lines));
    }

    fn note(&mut self, value: &dyn Render) {
        let note = Styled::new(value, self.decision).to_string();
        self.pass
            .notes
            .extend(rows(&note).filter(|line| !line.is_empty()));
    }

    fn replay(&mut self, question: Question, answer: Answer) {
        self.arrive(question);
        self.settle(question, answer);
    }

    fn ask(
        &mut self,
        question: Question,
        selected: Option<Answer>,
        can_go_back: bool,
    ) -> Result<Reply> {
        self.arrive(question);
        let options: Vec<Answer> = match question {
            Question::Confirm(_) => vec![Answer::Confirmed(true), Answer::Confirmed(false)],
            Question::Choose(_, choices) => choices.iter().copied().map(Answer::Chosen).collect(),
        };
        let safe = question.safe_answer();
        let at = |answer| options.iter().position(|option| *option == answer);
        let mut choices = List::starting_on(&options, at(safe).unwrap_or_default(), "");
        if let Some(index) = selected.and_then(at) {
            choices = choices.highlighting(index);
        }
        let text = question.text().to_owned();
        self.focus(&self.footer(&text, &choices));
        let reply = loop {
            let too_small = keys::too_small();
            let drawn = match &too_small {
                Some(line) => line.clone(),
                None => self.frame(&text, &choices),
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
                Key::ArrowLeft
                | Key::ArrowRight
                | Key::PageUp
                | Key::PageDown
                | Key::Home
                | Key::End => self.scroll(&key, &self.footer(&text, &choices)),
                key => {
                    if let Pressed::Answered(answer) = choices.press(&key) {
                        break Reply::Answered(answer);
                    }
                }
            }
        };
        if let Reply::Answered(answer) = reply {
            self.settle(question, answer);
        }
        Ok(reply)
    }
}

impl Section {
    /// The one line an answered section folds to, `None` while it shows in full.
    fn folded(&self, decision: Decision) -> Option<String> {
        let heading = self.heading.as_ref()?;
        let done = decision.style(style::DONE);
        let muted = decision.style(style::MUTED);
        let done_mark = decision.glyph(style::DONE_MARK);
        let size = heading
            .size
            .as_ref()
            .map(|size| format!("{GAP}{size}"))
            .unwrap_or_default();
        match self.state {
            State::Unasked | State::Asked => None,
            State::Answered(true) => Some(format!(
                "{done}{done_mark} {} {}{size}{done:#}",
                gerund(&heading.verb),
                heading.object
            )),
            State::Answered(false) => Some(format!(
                "{muted}{} Keeping {}{muted:#}",
                decision.glyph(KEPT_MARK),
                heading.object
            )),
            State::Reviewed { deleting } => {
                let worktrees = heading
                    .object
                    .split(' ')
                    .next()
                    .and_then(|number| number.parse::<usize>().ok())
                    .unwrap_or_default();
                Some(format!(
                    "{done}{done_mark} Reviewed {}: deleting {deleting}, keeping {}{done:#}",
                    heading.object,
                    worktrees.saturating_sub(deleting)
                ))
            }
        }
    }

    /// The section with the marker in place of its sigil.
    fn marked(&self, decision: Decision) -> Vec<String> {
        let marker = decision.style(style::SELECTED.bold());
        let mut lines = self.lines.clone();
        if let Some(first) = lines.first_mut()
            && let Some(after_sigil) = first.find(' ')
        {
            *first = format!(
                "{marker}{}{marker:#}{}",
                decision.glyph(MARKER),
                &first[after_sigil..]
            );
        }
        lines
    }
}

/// A target's plan cut at blank lines; a section whose first line starts with the done or
/// question sigil lists what a question asks about.
fn sections(plan: &str, decision: Decision) -> Vec<Section> {
    let sigils = [
        decision.glyph(style::DONE_MARK),
        decision.glyph(style::QUESTION_MARK),
    ];
    plan.split("\n\n")
        .map(|text| text.trim_matches('\n'))
        .filter(|text| !text.is_empty())
        .map(|text| {
            let lines: Vec<String> = rows(text).collect();
            let plain = |at: usize| {
                lines
                    .get(at)
                    .map(|line| strip_ansi_codes(line).into_owned())
            };
            let first = plain(0).unwrap_or_default();
            let heading = sigils
                .iter()
                .find_map(|sigil| first.strip_prefix(sigil)?.strip_prefix(' '))
                .map(|text| heading(text, plain(1).as_deref()));
            Section {
                lines,
                heading,
                state: State::Unasked,
            }
        })
        .collect()
}

/// The lines of `text` as the frame's rows: a line wider than the view loses its styling to
/// break where the terminal would wrap it.
fn rows(text: &str) -> impl Iterator<Item = String> + '_ {
    text.lines().flat_map(|line| {
        if measure_text_width(line) <= WIDTH {
            vec![line.to_owned()]
        } else {
            display::split_to_width(&strip_ansi_codes(line), WIDTH)
        }
    })
}

/// The question's lines as the frame's rows, with a word wider than the view broken.
fn question_rows(question: &str) -> Vec<String> {
    question::asked_lines(question, WIDTH)
        .iter()
        .flat_map(|line| rows(line))
        .collect()
}

/// The heading in `text`, with its details on `next`, the section's second line, when they
/// don't fit beside it.
fn heading(text: &str, next: Option<&str>) -> Heading {
    let (title, details) = text
        .split_once(GAP)
        .unwrap_or_else(|| (text, next.map_or("", str::trim_start)));
    let (verb, object) = title.split_once(' ').unwrap_or((title, ""));
    let size = details.split(" · ").next().filter(|size| !size.is_empty());
    Heading {
        verb: verb.to_owned(),
        object: object.to_owned(),
        size: size.map(str::to_owned),
    }
}

fn gerund(verb: &str) -> String {
    match verb {
        "Run" => "Running".to_owned(),
        verb => match verb.strip_suffix('e') {
            Some(stem) => format!("{stem}ing"),
            None => format!("{verb}ing"),
        },
    }
}

/// The header's left for a plan of `size` over `targets` targets with a question.
pub fn title(size: Option<crate::size::Size>, targets: usize) -> String {
    let targets = display::count(targets, "target");
    match size {
        Some(size) => format!("Clean{GAP}{size} in {targets}"),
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
