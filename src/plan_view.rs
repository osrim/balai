use std::io::{self, Write};

use anyhow::Result;
use console::{Key, measure_text_width, strip_ansi_codes, truncate_str};
use rustix::termios::{self, QueueSelector};

use crate::display;
use crate::keys::{self, Event, Keys, NARROWEST, WIDEST};
use crate::prompt::{Answer, Ask, Choice, Question, Reply};
use crate::question::{self, Field, List, Pressed};
use crate::review::DELETE_QUESTION;
use crate::screen::{Reflow, Render, Styled};
use crate::style::{self, Glyph};
use crate::target::Detail;
use crate::term::Decision;

/// The rows the view needed before it laid out at the terminal's width: it still shows a
/// question taller than its body by scrolling it.
const TALLEST_NEEDED: usize = 24;
/// The shortest a review's worktree is cut to before the header takes a second row.
const SHORTEST_WORKTREE: usize = 12;

const TO_THE_TOP: &str = "\x1b[H";
const ERASE_BELOW: &str = "\x1b[J";
const GAP: &str = "  ";
const REVIEW_VERB: &str = "Decide";

const MARKER: Glyph = Glyph {
    unicode: "➤",
    ascii: ">",
};
const KEPT_MARK: Glyph = Glyph {
    unicode: "·",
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
    /// Shows the current section's details, until the next question.
    expanded: bool,
    /// The first body line in sight.
    top: usize,
    /// The columns the last frame laid out at.
    width: usize,
    /// The terminal's size at the last frame, which a resize changes.
    size: (u16, u16),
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

/// A run of the short plan's lines between blank lines.
struct Section {
    lines: Reflowed,
    /// The section's listing in the verbose plan, set when the section has a heading.
    details: Option<Reflowed>,
    /// Set when the section lists what a question asks about, as the verbose plan words it.
    heading: Option<Heading>,
    state: State,
}

/// What a section's first line says, as in `✓ Remove 4 merged worktrees  44.9 MB · deletes 4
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
    /// The folded lines above the current section, or the section itself without them.
    focus_from: usize,
    current_from: usize,
    focus_to: usize,
}

impl PlanView {
    /// Opens the view on the alternate screen over each target's plan, as `plans` render them
    /// at each width the view can take, short and verbose.
    pub fn open<'a>(
        decision: Decision,
        title: String,
        questions: usize,
        plans: impl Fn(usize, Detail) -> Vec<Box<dyn Render + 'a>>,
    ) -> io::Result<Self> {
        let keys = Keys::open()?;
        termios::tcflush(io::stdin(), QueueSelector::IFlush)?;
        keys::enter_alternate_screen()?;
        let texts = |detail| -> Vec<Vec<String>> {
            (NARROWEST..=WIDEST)
                .map(|width| {
                    plans(width, detail)
                        .iter()
                        .map(|plan| Styled::new(&**plan, decision).to_string())
                        .collect()
                })
                .collect()
        };
        let (short, verbose) = (texts(Detail::Short), texts(Detail::Verbose));
        let targets = (0..short[0].len())
            .map(|target| {
                sections(
                    |width| &short[width - NARROWEST][target],
                    |width| &verbose[width - NARROWEST][target],
                    decision,
                )
            })
            .collect();
        Ok(Self {
            keys,
            decision,
            title,
            questions,
            targets,
            pass: Pass::default(),
            expanded: false,
            top: 0,
            width: keys::layout_width(),
            size: keys::size(),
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

    /// The review's card, or the plan with each answered section folded, at `width` columns.
    fn body(&self, width: usize) -> Body {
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
        let mut one_line_from: Option<usize> = None;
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
            let current = self.pass.current == Some(at);
            let lines = match (section.folded(self.decision), &section.details) {
                (Some(line), _) => rows(&line, width).collect(),
                (None, Some(details)) if current && self.expanded => details.at(width).to_vec(),
                (None, _) => section.lines.at(width).to_vec(),
            };
            let one_line = section.heading.is_some() && !(current && self.expanded);
            let separate = body.lines.len() > 1;
            if !one_line || one_line_from.is_none() {
                if separate {
                    body.lines.push(String::new());
                }
                one_line_from = one_line.then_some(body.lines.len() - 1);
            }
            let start = body.lines.len() - 1;
            if current {
                body.lines.extend(marked(lines, self.decision));
                body.current_from = start;
                body.focus_from = one_line_from.unwrap_or(start);
                body.focus_to = body.lines.len();
            } else {
                body.lines.extend(lines);
            }
        }
        body
    }

    /// Brings the current section into sight, with the folded lines above it when they fit, or
    /// the question when it scrolls with the body.
    fn focus(&mut self, footer: &Footer) {
        let body = self.body(self.width);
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
        usize::from(keys::size().1).saturating_sub(self.header().len() + 2 + footer.fixed.len())
    }

    /// The rows the view needs to show the whole question with its choices: the header, the
    /// rules, the question, the choices and the hint, and one body row, up to `TALLEST_NEEDED`.
    fn rows_needed(&self, question: &str, choices: &List<Answer>) -> usize {
        let footer = question_rows(question, self.width, self.decision).len()
            + choices.rows(self.decision).len()
            + self.hint().len();
        (self.header().len() + 2 + footer + 1).min(TALLEST_NEEDED)
    }

    fn footer(&self, question: &str, choices: &List<Answer>) -> Footer {
        let mut asked: Vec<String> = self
            .pass
            .notes
            .iter()
            .flat_map(|note| note.at(self.width).iter().cloned())
            .collect();
        asked.extend(question_rows(question, self.width, self.decision));
        let mut fixed = choices.rows(self.decision);
        fixed.extend(self.hint());
        let around = self.header().len() + 2;
        let fits_with_a_body_row = around + asked.len() + fixed.len() < usize::from(keys::size().1);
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
        let number = (self.pass.answered + 1).min(self.questions);
        let right = format!("question {number} of {}", self.questions);
        let (name, rest) = match &self.pass.review {
            Some((heading, _)) => heading.split_once(GAP).unwrap_or((heading, "")),
            None => self.title.split_once(GAP).unwrap_or((&self.title, "")),
        };
        let beside = self
            .width
            .saturating_sub(measure_text_width(name) + 2 * GAP.len() + measure_text_width(&right));
        let cut_to_fit = self.pass.review.is_some() && beside >= SHORTEST_WORKTREE;
        let one_row = measure_text_width(rest) <= beside || cut_to_fit;
        let room = if one_row {
            beside
        } else {
            self.width
                .saturating_sub(measure_text_width(name) + GAP.len())
        };
        let rest = truncate_str(rest, room, self.decision.glyph(ELLIPSIS));
        let left = format!("{strong}{name}{strong:#}{GAP}{rest}");
        if !one_row {
            return vec![left, right];
        }
        let padding = self
            .width
            .saturating_sub(measure_text_width(&left) + right.len());
        vec![format!("{left}{:padding$}{right}", "")]
    }

    fn rule(&self, hidden: usize, glyph: Glyph) -> String {
        let hint = self.decision.style(style::HINT);
        let count = if hidden > 0 {
            format!(" {} {hidden} more", self.decision.glyph(glyph))
        } else {
            String::new()
        };
        let length = self.width.saturating_sub(measure_text_width(&count));
        let rule = self.decision.glyph(style::RULE).repeat(length);
        format!("{hint}{rule}{count}{hint:#}")
    }

    /// The keys, on as many rows as the width needs.
    fn hint(&self) -> Vec<String> {
        let decision = self.decision;
        let hint = decision.style(style::HINT);
        let details = self.pass.review.is_none().then(|| "V Details".to_owned());
        let keys = [decision.glyph(MOVE_KEYS).to_owned(), "Enter".to_owned()]
            .into_iter()
            .chain(details)
            .chain([
                format!("{} Scroll", decision.glyph(SCROLL_KEYS)),
                format!("{} Back", decision.glyph(BACK_KEY)),
                "Q Quit".to_owned(),
            ]);
        let mut rows: Vec<String> = Vec::new();
        for key in keys {
            match rows.last_mut() {
                Some(row)
                    if measure_text_width(row) + 5 + measure_text_width(&key) <= self.width =>
                {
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

    /// The whole frame, at most as many lines as the terminal has rows.
    fn frame(&mut self, question: &str, choices: &List<Answer>) -> String {
        let footer = self.footer(question, choices);
        let height = self.body_height(&footer);
        let mut body = self.body(self.width).lines;
        if !footer.scrolled.is_empty() {
            body.push(String::new());
            body.extend(footer.scrolled);
        }
        self.top = self.top.min(body.len().saturating_sub(height));
        let below = body.len().saturating_sub(self.top + height);
        let mut lines = self.header();
        lines.push(self.rule(self.top, HIDDEN_ABOVE));
        let above = lines.len();
        lines.extend(body.into_iter().skip(self.top).take(height));
        lines.resize(above + height, String::new());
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
        keys::layout_width()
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
        self.expanded = false;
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
        self.width = keys::layout_width();
        self.size = keys::size();
        self.focus(&self.footer(&text, &choices));
        let reply = loop {
            if keys::size() != self.size {
                self.size = keys::size();
                self.width = keys::layout_width();
                self.focus(&self.footer(&text, &choices));
            }
            let too_small = keys::too_small(self.rows_needed(&text, &choices));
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
                Key::Char('v') if self.pass.review.is_none() => {
                    self.expanded = !self.expanded;
                    self.focus(&self.footer(&text, &choices));
                }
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
                "{done}{done_mark} Will {} {}{size}{done:#}",
                heading.verb.to_lowercase(),
                heading.object
            )),
            State::Answered(false) => {
                let declined = match heading.verb.as_str() {
                    "Remove" => "Will keep".to_owned(),
                    verb => format!("Won't {}", verb.to_lowercase()),
                };
                Some(format!(
                    "{muted}{} {declined} {}{muted:#}",
                    decision.glyph(KEPT_MARK),
                    heading.object
                ))
            }
            State::Reviewed { deleting } => {
                let worktrees = heading
                    .object
                    .split(' ')
                    .find_map(|word| word.parse::<usize>().ok())
                    .unwrap_or_default();
                Some(format!(
                    "{done}{done_mark} Decided {}: deleting {deleting}, keeping {}{done:#}",
                    heading.object,
                    worktrees.saturating_sub(deleting)
                ))
            }
        }
    }
}

/// A section's `lines`, with the marker in place of its sigil.
fn marked(mut lines: Vec<String>, decision: Decision) -> Vec<String> {
    let marker = decision.style(style::SELECTED.bold());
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

/// A target's short plan, as `short_at` renders it at a width, cut at blank lines; a section
/// whose first line starts with the done or question sigil lists what a question asks about, and
/// takes its details and heading from the verbose plan's section in the same place among those.
fn sections<'a>(
    short_at: impl Fn(usize) -> &'a str,
    verbose_at: impl Fn(usize) -> &'a str,
    decision: Decision,
) -> Vec<Section> {
    let sigils = [
        decision.glyph(style::DONE_MARK),
        decision.glyph(style::QUESTION_MARK),
    ];
    let plain = |section: &[String], at: usize| {
        section
            .get(at)
            .map(|line| strip_ansi_codes(line).into_owned())
    };
    let heading_of = |section: &[String]| {
        let first = plain(section, 0).unwrap_or_default();
        sigils
            .iter()
            .find_map(|sigil| first.strip_prefix(sigil)?.strip_prefix(' '))
            .map(|text| heading(text, plain(section, 1).as_deref()))
    };
    let short = cut(short_at);
    let verbose = cut(verbose_at);
    let mut verbose_headed = verbose[WIDEST - NARROWEST]
        .iter()
        .enumerate()
        .filter_map(|(index, section)| Some((index, heading_of(section)?)));
    short[WIDEST - NARROWEST]
        .iter()
        .enumerate()
        .map(|(index, section)| {
            let at_each_width = |by_width: &[Vec<Vec<String>>], index: usize| {
                Reflowed::new(|width| {
                    by_width[width - NARROWEST]
                        .get(index)
                        .cloned()
                        .unwrap_or_default()
                })
            };
            let (details, heading) = match heading_of(section).and_then(|_| verbose_headed.next()) {
                Some((index, heading)) => (Some(at_each_width(&verbose, index)), Some(heading)),
                None => (None, None),
            };
            Section {
                lines: at_each_width(&short, index),
                details,
                heading,
                state: State::Unasked,
            }
        })
        .collect()
}

/// The sections of the plan `plan_at` renders at each width, cut at blank lines into rows.
fn cut<'a>(plan_at: impl Fn(usize) -> &'a str) -> Vec<Vec<Vec<String>>> {
    (NARROWEST..=WIDEST)
        .map(|width| {
            plan_at(width)
                .split("\n\n")
                .map(|text| text.trim_matches('\n'))
                .filter(|text| !text.is_empty())
                .map(|text| rows(text, width).collect())
                .collect()
        })
        .collect()
}

/// The lines of `text` as the frame's rows at `width` columns: a line wider than that loses its
/// styling to break where the terminal would wrap it.
fn rows(text: &str, width: usize) -> impl Iterator<Item = String> + '_ {
    text.lines().flat_map(move |line| {
        if measure_text_width(line) <= width {
            vec![line.to_owned()]
        } else {
            display::split_to_width(&strip_ansi_codes(line), width)
        }
    })
}

/// The question's lines as the frame's rows at `width` columns, with a wider word broken.
fn question_rows(question: &str, width: usize, decision: Decision) -> Vec<String> {
    question::asked_lines(question, width, decision)
        .iter()
        .flat_map(|line| rows(line, width))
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
