use std::io::{self, Write};
use std::mem;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anstyle::Style;
use console::{measure_text_width, truncate_str};

use crate::style;
use crate::term::Decision;

pub const CHECKING: &str = "Checking worktrees";
pub const FETCHING: &str = "Fetching latest changes";
pub const READING_LOSSES: &str = "Reading what deleting loses";
pub const READING_WORKTREE: &str = "Reading worktree";
pub const LOOKING_UP: &str = "Checking pull requests on GitHub";
pub const MEASURING: &str = "Measuring sizes";
pub const REMOVING: &str = "Removing worktrees";
pub const READING_TOOLS: &str = "Reading tool configs";
pub const SCANNING_HOME: &str = "Scanning home folder";

const FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
pub const TICK: Duration = Duration::from_millis(100);
/// How long the line goes without an event before it shows the seconds spent on its item.
const QUIET: Duration = Duration::from_secs(2);
const CLEAR: &str = "\r\x1b[K";

/// What planning tells the live line. Items are indexes into the current phase's items.
pub trait Progress: Sync {
    fn phase(&self, phase: Phase);
    fn phase_at(&self, phase: Phase, _began: Instant) {
        self.phase(phase);
    }
    fn started(&self, item: usize);
    fn finished(&self, item: usize);
    /// Ends the current phase with a row that stays in the scrollback.
    fn end(&self, end: End);
    fn end_at(&self, end: End, _ended: Instant) {
        self.end(end);
    }
}

/// Progress that goes nowhere: off a terminal, and in tests.
pub struct Silent;

impl Progress for Silent {
    fn phase(&self, _: Phase) {}
    fn started(&self, _: usize) {}
    fn finished(&self, _: usize) {}
    fn end(&self, _: End) {}
}

/// How a phase ended, with the row's text after its mark.
#[derive(Debug, PartialEq)]
pub enum End {
    Done(String),
    Skipped(String),
    Failed(String),
}

impl End {
    /// The row in fewer than `width` columns; a done row that took `took`, from 2 seconds on,
    /// ends with its seconds.
    fn row(&self, took: Option<Duration>, width: usize, decision: Decision) -> String {
        let (glyph, role, text) = match self {
            Self::Done(text) => (style::DONE_MARK, style::DONE, text),
            Self::Skipped(text) => (style::SKIPPED_CHECK_MARK, Style::new(), text),
            Self::Failed(text) => (style::FAIL_MARK, style::WARN, text),
        };
        let seconds = match (self, took) {
            (Self::Done(_), Some(took)) if took >= QUIET => format!(" · {}s", took.as_secs()),
            _ => String::new(),
        };
        let mark = decision.glyph(glyph);
        let text = fit(&format!("{mark} {text}{seconds}"), width.saturating_sub(1));
        let Some(text) = text.strip_prefix(mark) else {
            return text;
        };
        let role = decision.style(role);
        format!("{role}{mark}{role:#}{text}")
    }
}

pub enum Phase {
    /// Finding repositories under the scan folders, written as `~/` paths: no count.
    Discovery { scan_folders: Vec<String> },
    /// Counts the items finished.
    Counted {
        activity: &'static str,
        items: Vec<String>,
    },
    /// Removing the merged worktrees one at a time: counts the removals started, so the line
    /// names each removal before it starts, without waiting for the ticker.
    Removal { items: Vec<String> },
    /// Reading the known tools' configs one at a time, counted like a removal.
    ToolConfigs { tools: Vec<String> },
    /// Scanning one folder under the home folder, written as a `~/` path: no count.
    HomeScan { folder: String },
}

#[derive(Clone, Copy)]
enum Count {
    Finished,
    /// The items finished and the one after them, for items that run one at a time.
    InTurn,
}

/// A phase as the line shows it: the current item is the first one not finished, which is the
/// one that has waited longest, since every phase starts its items in order.
struct State {
    activity: String,
    items: Vec<String>,
    count: Option<Count>,
    started: Vec<Option<Instant>>,
    finished: Vec<bool>,
    done: usize,
    began: Instant,
    last_event: Instant,
    ended: bool,
}

impl State {
    fn new(phase: Phase, now: Instant) -> Self {
        let (activity, items, count) = match phase {
            Phase::Discovery { scan_folders } => (
                format!("Finding repositories in {}", scan_folders.join(", ")),
                Vec::new(),
                None,
            ),
            Phase::Counted { activity, items } => {
                (activity.to_owned(), items, Some(Count::Finished))
            }
            Phase::Removal { items } => (REMOVING.to_owned(), items, Some(Count::InTurn)),
            Phase::ToolConfigs { tools } => (READING_TOOLS.to_owned(), tools, Some(Count::InTurn)),
            Phase::HomeScan { folder } => (SCANNING_HOME.to_owned(), vec![folder], None),
        };
        Self {
            activity,
            started: vec![None; items.len()],
            finished: vec![false; items.len()],
            items,
            count,
            done: 0,
            began: now,
            last_event: now,
            ended: false,
        }
    }

    fn start(&mut self, item: usize, now: Instant) {
        if let Some(started) = self.started.get_mut(item) {
            started.get_or_insert(now);
            self.last_event = now;
        }
    }

    fn finish(&mut self, item: usize, now: Instant) {
        if let Some(finished) = self.finished.get_mut(item)
            && !*finished
        {
            *finished = true;
            self.done += 1;
            self.last_event = now;
        }
    }

    fn line(&self, now: Instant, frame: Option<&'static str>) -> Line<'_> {
        let current = self.finished.iter().position(|finished| !finished);
        let quiet_since = now.saturating_duration_since(self.last_event);
        let since = current
            .and_then(|item| self.started[item])
            .unwrap_or(self.last_event);
        Line {
            frame,
            activity: &self.activity,
            count: self.count.map(|count| {
                let counted = match count {
                    Count::Finished => self.done,
                    Count::InTurn => (self.done + 1).min(self.items.len()),
                };
                (counted, self.items.len())
            }),
            current: current.map(|item| self.items[item].as_str()),
            elapsed: (quiet_since >= QUIET).then(|| now.saturating_duration_since(since).as_secs()),
        }
    }
}

/// `<frame> <Verb> <noun>, <n> of <N>: <current> <(elapsed)>`.
#[derive(Debug, PartialEq)]
struct Line<'a> {
    frame: Option<&'static str>,
    activity: &'a str,
    count: Option<(usize, usize)>,
    current: Option<&'a str>,
    elapsed: Option<u64>,
}

impl Line<'_> {
    /// The line in fewer than `width` columns: the current item gives way first, then the
    /// activity, never the count.
    fn render(&self, width: usize, decision: Decision) -> String {
        let room = width.saturating_sub(1);
        let frame = self
            .frame
            .map(|frame| format!("{frame} "))
            .unwrap_or_default();
        let count = self
            .count
            .map(|(done, total)| format!(", {done} of {total}"))
            .unwrap_or_default();
        let elapsed = self.elapsed.map(|seconds| format!("({seconds} s)"));
        let elapsed_length = elapsed
            .as_ref()
            .map_or(0, |elapsed| measure_text_width(elapsed) + 1);
        let fixed = measure_text_width(&frame) + measure_text_width(&count) + elapsed_length;
        let current = self
            .current
            .map(|current| format!(": {current}"))
            .unwrap_or_default();
        let current = fit(
            &current,
            room.saturating_sub(fixed + measure_text_width(self.activity)),
        );
        let current = if measure_text_width(&current) > ": ".len() {
            current
        } else {
            String::new()
        };
        let activity = fit(
            self.activity,
            room.saturating_sub(fixed + measure_text_width(&current)),
        );
        let text = format!("{frame}{activity}{count}{current}");
        if measure_text_width(&text) + elapsed_length > room {
            return fit(&text, room);
        }
        match elapsed {
            Some(elapsed) => {
                let muted = decision.style(style::MUTED);
                format!("{text} {muted}{elapsed}{muted:#}")
            }
            None => text,
        }
    }
}

fn fit(text: &str, room: usize) -> String {
    truncate_str(text, room, "").trim_end().to_owned()
}

/// The live line on a terminal's stderr: drawn at start, redrawn by a ticker every 100 ms, and
/// cleared when dropped. Its events only change the state; the ticker draws it.
pub struct LiveLine {
    shared: Arc<Shared>,
    ticker: Option<JoinHandle<()>>,
}

struct Shared {
    drawing: Mutex<Drawing>,
    stop: Condvar,
}

struct Drawing {
    state: State,
    writer: Box<dyn Write + Send>,
    decision: Decision,
    width: Box<dyn Fn() -> usize + Send>,
    frame: usize,
    drawn: String,
    stopped: bool,
    leaves_rows: bool,
}

/// The spinner's frame at `tick`, none with ASCII glyphs.
fn spinner(tick: usize, decision: Decision) -> Option<&'static str> {
    decision.unicode.then(|| FRAMES[tick % FRAMES.len()])
}

/// One piece of work that reports nothing until it ends, such as a read in the plan view.
pub struct Reading {
    pub activity: &'static str,
    pub count: Option<(usize, usize)>,
    pub current: String,
}

impl Reading {
    /// The live line `elapsed` after the work began, in fewer than `width` columns: the
    /// spinner turns each `TICK`, and the seconds show from 2 on.
    pub fn line(&self, elapsed: Duration, width: usize, decision: Decision) -> String {
        let ticks = elapsed.as_millis() / TICK.as_millis();
        Line {
            frame: spinner(usize::try_from(ticks).unwrap_or_default(), decision),
            activity: self.activity,
            count: self.count,
            current: Some(&self.current),
            elapsed: (elapsed >= QUIET).then_some(elapsed.as_secs()),
        }
        .render(width, decision)
    }
}

impl Drawing {
    fn draw(&mut self) {
        if self.state.ended {
            return;
        }
        let frame = spinner(self.frame, self.decision);
        let text = self
            .state
            .line(Instant::now(), frame)
            .render((self.width)(), self.decision);
        if text != self.drawn {
            let _ = write!(self.writer, "\r{text}\x1b[K");
            let _ = self.writer.flush();
            self.drawn = text;
        }
    }
}

impl LiveLine {
    /// Draws the first frame of `phase` on `writer` at once, then starts the ticker. Each draw
    /// fits the columns `width` returns then.
    pub fn start(
        writer: Box<dyn Write + Send>,
        decision: Decision,
        width: impl Fn() -> usize + Send + 'static,
        phase: Phase,
    ) -> Self {
        let shared = Arc::new(Shared {
            drawing: Mutex::new(Drawing {
                state: State::new(phase, Instant::now()),
                writer,
                decision,
                width: Box::new(width),
                frame: 0,
                drawn: String::new(),
                stopped: false,
                leaves_rows: true,
            }),
            stop: Condvar::new(),
        });
        shared.lock().draw();
        let ticker = {
            let shared = Arc::clone(&shared);
            thread::Builder::new()
                .name("progress".to_owned())
                .spawn(move || shared.tick())
                .ok()
        };
        Self { shared, ticker }
    }
}

impl LiveLine {
    /// Keeps the line rewriting itself, as an unattended run's progress does: an ended phase
    /// leaves no row, and the next phase draws over it.
    pub fn leaving_no_rows(self) -> Self {
        self.shared.lock().leaves_rows = false;
        self
    }

    /// Clears the line, lets `write` put a permanent line where it was, then draws it again.
    pub fn above<T>(&self, write: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        let mut drawing = self.shared.lock();
        write!(drawing.writer, "{CLEAR}")?;
        drawing.writer.flush()?;
        let written = write();
        drawing.drawn.clear();
        drawing.draw();
        written
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Drawing> {
        self.drawing.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn tick(&self) {
        let mut drawing = self.lock();
        while !drawing.stopped {
            drawing = self
                .stop
                .wait_timeout(drawing, TICK)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
            if !drawing.stopped {
                drawing.frame += 1;
                drawing.draw();
            }
        }
    }
}

impl Progress for LiveLine {
    fn phase(&self, phase: Phase) {
        self.phase_at(phase, Instant::now());
    }

    fn phase_at(&self, phase: Phase, began: Instant) {
        self.shared.lock().state = State::new(phase, began);
    }

    fn started(&self, item: usize) {
        self.shared.lock().state.start(item, Instant::now());
    }

    fn finished(&self, item: usize) {
        self.shared.lock().state.finish(item, Instant::now());
    }

    fn end(&self, end: End) {
        self.end_at(end, Instant::now());
    }

    fn end_at(&self, end: End, ended: Instant) {
        let mut drawing = self.shared.lock();
        if !drawing.leaves_rows {
            return;
        }
        let took = ended.saturating_duration_since(drawing.state.began);
        let row = end.row(Some(took), (drawing.width)(), drawing.decision);
        let _ = writeln!(drawing.writer, "{CLEAR}{row}");
        let _ = drawing.writer.flush();
        drawing.state.ended = true;
        drawing.drawn.clear();
    }
}

/// Phases that run at once, delivered to `sink` in slot order: the slot whose turn it is
/// streams live, and each later slot keeps its events until its turn.
pub struct Ordered<'a> {
    sink: &'a dyn Progress,
    turns: Mutex<Turns>,
}

struct Turns {
    current: usize,
    waiting: Vec<Vec<Event>>,
    complete: Vec<bool>,
}

enum Event {
    Phase(Phase, Instant),
    Started(usize),
    Finished(usize),
    End(End, Instant),
}

impl<'a> Ordered<'a> {
    pub fn new(sink: &'a dyn Progress, slots: usize) -> Self {
        Self {
            sink,
            turns: Mutex::new(Turns {
                current: 0,
                waiting: (0..slots).map(|_| Vec::new()).collect(),
                complete: vec![false; slots],
            }),
        }
    }

    pub fn slot(&self, index: usize) -> Slot<'_, 'a> {
        Slot {
            ordered: self,
            index,
        }
    }

    /// Ends the slot's turn once it comes, replaying the waiting events of each slot after it.
    pub fn complete(&self, index: usize) {
        let mut turns = self.lock();
        turns.complete[index] = true;
        while turns.complete.get(turns.current) == Some(&true) {
            turns.current += 1;
            let current = turns.current;
            let Some(waiting) = turns.waiting.get_mut(current) else {
                break;
            };
            for event in mem::take(waiting) {
                self.replay(event);
            }
        }
    }

    fn lock(&self) -> MutexGuard<'_, Turns> {
        self.turns.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn deliver(&self, index: usize, event: Event) {
        let mut turns = self.lock();
        if index == turns.current {
            self.replay(event);
        } else {
            turns.waiting[index].push(event);
        }
    }

    fn replay(&self, event: Event) {
        match event {
            Event::Phase(phase, began) => self.sink.phase_at(phase, began),
            Event::Started(item) => self.sink.started(item),
            Event::Finished(item) => self.sink.finished(item),
            Event::End(end, ended) => self.sink.end_at(end, ended),
        }
    }
}

/// One slot's progress in an `Ordered`.
pub struct Slot<'o, 'a> {
    ordered: &'o Ordered<'a>,
    index: usize,
}

impl Progress for Slot<'_, '_> {
    fn phase(&self, phase: Phase) {
        self.ordered
            .deliver(self.index, Event::Phase(phase, Instant::now()));
    }

    fn started(&self, item: usize) {
        self.ordered.deliver(self.index, Event::Started(item));
    }

    fn finished(&self, item: usize) {
        self.ordered.deliver(self.index, Event::Finished(item));
    }

    fn end(&self, end: End) {
        self.ordered
            .deliver(self.index, Event::End(end, Instant::now()));
    }
}

impl Drop for LiveLine {
    fn drop(&mut self) {
        {
            let mut drawing = self.shared.lock();
            drawing.stopped = true;
            let _ = write!(drawing.writer, "{CLEAR}");
            let _ = drawing.writer.flush();
        }
        self.shared.stop.notify_all();
        if let Some(ticker) = self.ticker.take() {
            let _ = ticker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{STYLED, assert_snapshot, sgr_codes, strip};

    const NO_COLOR: Decision = Decision {
        colour: false,
        unicode: true,
    };
    const ASCII: Decision = Decision::PLAIN;
    const SPINNING: Option<&str> = Some("⠹");

    fn counted(activity: &'static str, items: &[&str]) -> State {
        let phase = Phase::Counted {
            activity,
            items: items.iter().map(|&item| item.to_owned()).collect(),
        };
        State::new(phase, Instant::now())
    }

    fn line<'a>(
        activity: &'a str,
        count: Option<(usize, usize)>,
        current: Option<&'a str>,
    ) -> Line<'a> {
        Line {
            frame: SPINNING,
            activity,
            count,
            current,
            elapsed: None,
        }
    }

    /// The SPEC section 10 screens 03 to 08, as the line text balai draws.
    fn screens() -> [(&'static str, Line<'static>); 7] {
        let slow = Line {
            elapsed: Some(24),
            ..line(FETCHING, Some((11, 12)), Some("legacy-api"))
        };
        [
            (
                "progress-03-discovery",
                line("Finding repositories in ~/projects, ~/work", None, None),
            ),
            (
                "progress-04-fetch",
                line(FETCHING, Some((3, 12)), Some("infra")),
            ),
            (
                "progress-05-fetch-slow",
                Line {
                    elapsed: Some(24),
                    ..line(FETCHING, Some((11, 12)), Some("legacy-api"))
                },
            ),
            (
                "progress-06-lookups",
                line(LOOKING_UP, Some((2, 3)), Some("webapp")),
            ),
            (
                "progress-07-sizes",
                line(MEASURING, Some((7, 10)), Some("webapp oscar/checkout-v2")),
            ),
            (
                "progress-12-removing",
                Line {
                    elapsed: Some(12),
                    ..line(
                        REMOVING,
                        Some((3, 4)),
                        Some("infra chore/bump-terraform-1.9"),
                    )
                },
            ),
            (
                "progress-08-ascii",
                Line {
                    frame: None,
                    ..slow
                },
            ),
        ]
    }

    #[test]
    fn each_progress_screen_renders_as_its_snapshot_without_colour() {
        for (name, line) in screens() {
            assert_snapshot(
                &format!("{name}.txt"),
                &format!("{}\n", line.render(80, NO_COLOR)),
            );
        }
    }

    #[test]
    fn colour_only_makes_the_elapsed_seconds_faint() {
        for (name, line) in screens() {
            let styled = line.render(80, STYLED);

            assert_eq!(strip(&styled), line.render(80, NO_COLOR), "{name}");
            let expected: &[&str] = if line.elapsed.is_some() {
                &["2", "0"]
            } else {
                &[]
            };
            assert_eq!(sgr_codes(&styled), expected, "{name}");
        }
        let slow = &screens()[2].1;
        assert_eq!(
            slow.render(80, STYLED),
            "⠹ Fetching latest changes, 11 of 12: legacy-api \x1b[2m(24 s)\x1b[0m"
        );
    }

    #[test]
    fn a_line_without_a_frame_starts_with_its_text() {
        let ascii = &screens()[6].1;

        assert_eq!(
            ascii.render(80, ASCII),
            "Fetching latest changes, 11 of 12: legacy-api (24 s)"
        );
    }

    #[test]
    fn a_long_line_cuts_the_current_item_first() {
        let line = line(FETCHING, Some((3, 12)), Some("a-very-long-repository-name"));

        assert_eq!(
            line.render(40, NO_COLOR),
            "⠹ Fetching latest changes, 3 of 12: a-v"
        );
        assert_eq!(measure_text_width(&line.render(40, NO_COLOR)), 39);
    }

    #[test]
    fn a_line_with_no_room_for_the_current_item_drops_it_then_cuts_the_activity() {
        let line = line(LOOKING_UP, Some((2, 3)), Some("webapp"));

        assert_eq!(
            line.render(44, NO_COLOR),
            "⠹ Checking pull requests on GitHub, 2 of 3"
        );
        assert_eq!(line.render(30, NO_COLOR), "⠹ Checking pull reque, 2 of 3");
    }

    #[test]
    fn a_line_keeps_its_count_and_elapsed_seconds_while_the_activity_has_room() {
        let line = Line {
            elapsed: Some(24),
            ..line(FETCHING, Some((11, 12)), Some("legacy-api"))
        };

        assert_eq!(line.render(30, NO_COLOR), "⠹ Fetching l, 11 of 12 (24 s)");
    }

    #[test]
    fn a_line_narrower_than_its_count_is_cut_so_it_never_wraps() {
        let line = line(FETCHING, Some((11, 12)), Some("legacy-api"));

        assert_eq!(line.render(8, NO_COLOR), "⠹ , 11");
        assert_eq!(line.render(0, NO_COLOR), "");
    }

    #[test]
    fn discovery_names_the_scan_folders_and_has_no_count() {
        let phase = Phase::Discovery {
            scan_folders: vec!["~/projects".to_owned(), "~/work".to_owned()],
        };
        let state = State::new(phase, Instant::now());

        assert_eq!(
            state.line(Instant::now(), SPINNING),
            line("Finding repositories in ~/projects, ~/work", None, None)
        );
    }

    #[test]
    fn reading_tool_configs_counts_the_tool_being_read() {
        let tools = ["T3 Code", "Orca", "ghq", "gwq", "VS Code", "Kiro"];
        let phase = Phase::ToolConfigs {
            tools: tools.iter().map(|&tool| tool.to_owned()).collect(),
        };
        let mut state = State::new(phase, Instant::now());
        for tool in 0..4 {
            state.start(tool, Instant::now());
            state.finish(tool, Instant::now());
        }
        state.start(4, Instant::now());

        assert_eq!(
            state.line(Instant::now(), SPINNING),
            line("Reading tool configs", Some((5, 6)), Some("VS Code"))
        );
    }

    #[test]
    fn scanning_the_home_folder_names_the_folder_and_its_seconds_after_2_quiet_ones() {
        let started = Instant::now();
        let phase = Phase::HomeScan {
            folder: "~/code".to_owned(),
        };
        let state = State::new(phase, started);

        assert_eq!(
            state.line(started + Duration::from_secs(12), SPINNING),
            Line {
                elapsed: Some(12),
                ..line("Scanning home folder", None, Some("~/code"))
            }
        );
    }

    #[test]
    fn a_counted_phase_shows_its_count_from_its_start() {
        let state = counted(CHECKING, &["api", "webapp"]);

        assert_eq!(
            state.line(Instant::now(), SPINNING),
            line(CHECKING, Some((0, 2)), Some("api"))
        );
    }

    #[test]
    fn the_current_item_is_the_first_one_not_finished() {
        let now = Instant::now();
        let mut state = counted(FETCHING, &["api", "infra", "webapp"]);

        for item in 0..3 {
            state.start(item, now);
        }
        state.finish(1, now);
        assert_eq!(state.line(now, None).current, Some("api"));
        state.finish(0, now);
        assert_eq!(state.line(now, None).current, Some("webapp"));
        assert_eq!(state.line(now, None).count, Some((2, 3)));
    }

    #[test]
    fn the_removal_phase_counts_and_names_the_removal_in_flight_from_its_start() {
        let now = Instant::now();
        let items = [
            "balai feat/a",
            "infra feat/b",
            "infra chore/c",
            "webapp fix/d",
        ];
        let mut state = State::new(
            Phase::Removal {
                items: items.iter().map(|&item| item.to_owned()).collect(),
            },
            now,
        );
        assert_eq!(
            state.line(now, SPINNING),
            line(REMOVING, Some((1, 4)), Some("balai feat/a"))
        );

        for item in 0..2 {
            state.start(item, now);
            state.finish(item, now);
        }
        assert_eq!(
            state.line(now, SPINNING),
            line(REMOVING, Some((3, 4)), Some("infra chore/c"))
        );
        for item in 2..4 {
            state.start(item, now);
            state.finish(item, now);
        }
        assert_eq!(state.line(now, None).count, Some((4, 4)));
    }

    #[test]
    fn a_finished_item_counts_once() {
        let now = Instant::now();
        let mut state = counted(MEASURING, &["app main"]);

        state.finish(0, now);
        state.finish(0, now);
        state.finish(7, now);

        assert_eq!(state.line(now, None).count, Some((1, 1)));
        assert_eq!(state.line(now, None).current, None);
    }

    #[test]
    fn elapsed_seconds_show_after_two_seconds_without_an_event() {
        let start = Instant::now();
        let mut state = counted(FETCHING, &["api"]);
        state.last_event = start;

        assert_eq!(
            state
                .line(start + Duration::from_millis(1999), None)
                .elapsed,
            None
        );
        assert_eq!(
            state.line(start + Duration::from_secs(2), None).elapsed,
            Some(2)
        );
        assert_eq!(
            state
                .line(start + Duration::from_millis(12_500), None)
                .elapsed,
            Some(12)
        );
    }

    #[test]
    fn elapsed_seconds_count_from_when_the_current_item_started() {
        let start = Instant::now();
        let mut state = counted(FETCHING, &["legacy-api", "infra"]);
        state.start(0, start);
        state.start(1, start + Duration::from_secs(1));
        state.finish(1, start + Duration::from_secs(20));

        let line = state.line(start + Duration::from_secs(24), None);

        assert_eq!(line.current, Some("legacy-api"));
        assert_eq!(line.elapsed, Some(24));
    }

    #[derive(Clone, Default)]
    struct Shared(Arc<Mutex<Vec<u8>>>);

    impl Shared {
        fn text(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }
    }

    impl Write for Shared {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn discovery() -> Phase {
        Phase::Discovery {
            scan_folders: vec!["~/projects".to_owned()],
        }
    }

    #[test]
    fn the_first_frame_is_drawn_at_start() {
        let written = Shared::default();
        let live = LiveLine::start(Box::new(written.clone()), NO_COLOR, || 80, discovery());

        assert!(
            written
                .text()
                .starts_with("\r⠋ Finding repositories in ~/projects\x1b[K"),
            "{:?}",
            written.text()
        );
        drop(live);
    }

    #[test]
    fn the_ticker_turns_the_frame_and_shows_new_events() {
        let written = Shared::default();
        let live = LiveLine::start(Box::new(written.clone()), NO_COLOR, || 80, discovery());

        live.phase(Phase::Counted {
            activity: CHECKING,
            items: vec!["api".to_owned()],
        });
        thread::sleep(Duration::from_millis(350));
        drop(live);

        let text = written.text();
        assert!(text.contains("\r⠙ "), "{text:?}");
        assert!(
            text.contains(" Checking worktrees, 0 of 1: api\x1b[K"),
            "{text:?}"
        );
    }

    #[test]
    fn without_a_spinner_the_line_is_drawn_again_only_when_it_changes() {
        let written = Shared::default();
        let live = LiveLine::start(Box::new(written.clone()), ASCII, || 80, discovery());

        thread::sleep(Duration::from_millis(350));
        drop(live);

        assert_eq!(
            written.text(),
            "\rFinding repositories in ~/projects\x1b[K\r\x1b[K"
        );
    }

    #[test]
    fn dropping_the_line_clears_it_and_stops_the_ticker() {
        let written = Shared::default();
        let live = LiveLine::start(Box::new(written.clone()), NO_COLOR, || 80, discovery());

        drop(live);
        let cleared = written.text();
        thread::sleep(Duration::from_millis(250));

        assert!(cleared.ends_with("\r\x1b[K"), "{cleared:?}");
        assert_eq!(written.text(), cleared);
    }

    #[test]
    fn a_line_written_above_the_live_line_clears_it_first_and_the_line_is_drawn_again() {
        let written = Shared::default();
        let live = LiveLine::start(Box::new(written.clone()), ASCII, || 80, discovery());
        let mut above = written.clone();

        live.above(|| writeln!(above, "  + removed  app  feature  1.2 kB"))
            .unwrap();
        let text = written.text();
        drop(live);

        assert_eq!(
            text,
            "\rFinding repositories in ~/projects\x1b[K\r\x1b[K  + removed  app  feature  1.2 kB\n\rFinding repositories in ~/projects\x1b[K"
        );
    }

    #[test]
    fn an_ended_phase_leaves_its_row_and_no_line_until_the_next_phase() {
        let written = Shared::default();
        let live = LiveLine::start(Box::new(written.clone()), ASCII, || 80, discovery());

        live.end(End::Done("Found 1 repository in 1 scan folder".to_owned()));
        thread::sleep(Duration::from_millis(250));
        let ended = written.text();
        live.phase(Phase::Counted {
            activity: CHECKING,
            items: vec!["api".to_owned()],
        });
        thread::sleep(Duration::from_millis(250));
        drop(live);

        assert_eq!(
            ended,
            "\rFinding repositories in ~/projects\x1b[K\r\x1b[K+ Found 1 repository in 1 scan folder\n"
        );
        assert!(
            written
                .text()
                .starts_with(&format!("{ended}\rChecking worktrees, 0 of 1: api\x1b[K")),
            "{:?}",
            written.text()
        );
    }

    #[test]
    fn a_row_marks_done_skipped_and_failed_with_their_glyphs_and_colours() {
        let done = End::Done("Checked 180 worktrees".to_owned());
        let skipped =
            End::Skipped("Containers · skipped, Docker and Podman aren't running".to_owned());
        let failed = End::Failed("mise prune · dry run failed".to_owned());

        assert_eq!(
            done.row(None, 80, STYLED),
            "\x1b[32m✓\x1b[0m Checked 180 worktrees"
        );
        assert_eq!(
            skipped.row(None, 80, STYLED),
            "◎ Containers · skipped, Docker and Podman aren't running"
        );
        assert_eq!(
            failed.row(None, 80, STYLED),
            "\x1b[33m✗\x1b[0m mise prune · dry run failed"
        );
        assert_eq!(done.row(None, 80, NO_COLOR), "✓ Checked 180 worktrees");
        assert_eq!(done.row(None, 80, ASCII), "+ Checked 180 worktrees");
        assert_eq!(
            skipped.row(None, 80, ASCII),
            "- Containers · skipped, Docker and Podman aren't running"
        );
        assert_eq!(failed.row(None, 80, ASCII), "x mise prune · dry run failed");
    }

    #[test]
    fn a_done_row_shows_its_seconds_after_2_and_a_row_is_cut_to_the_width() {
        let fetched = End::Done("Fetched 38 repositories".to_owned());

        assert_eq!(
            fetched.row(Some(Duration::from_millis(1999)), 80, NO_COLOR),
            "✓ Fetched 38 repositories"
        );
        assert_eq!(
            fetched.row(Some(Duration::from_millis(12_500)), 80, NO_COLOR),
            "✓ Fetched 38 repositories · 12s"
        );
        assert_eq!(
            fetched.row(Some(Duration::from_secs(12)), 20, NO_COLOR),
            "✓ Fetched 38 reposi"
        );
    }

    #[test]
    fn the_line_never_hides_the_cursor() {
        let written = Shared::default();
        let live = LiveLine::start(Box::new(written.clone()), STYLED, || 80, discovery());

        thread::sleep(Duration::from_millis(150));
        drop(live);

        assert!(!written.text().contains("\x1b[?25"), "{:?}", written.text());
    }

    fn counted_phase(activity: &'static str, item: &str) -> Phase {
        Phase::Counted {
            activity,
            items: vec![item.to_owned()],
        }
    }

    #[test]
    fn ordered_streams_the_front_slot_and_replays_later_slots_in_slot_order() {
        let recorder = crate::test_support::Recorder::default();
        let ordered = Ordered::new(&recorder, 3);

        ordered.slot(2).phase(counted_phase("Third", "c"));
        ordered.slot(2).finished(0);
        ordered.slot(2).end(End::Done("Third done".to_owned()));
        ordered.complete(2);
        assert!(recorder.events().is_empty());

        ordered.slot(0).phase(counted_phase("First", "a"));
        ordered.slot(0).end(End::Done("First done".to_owned()));
        ordered.slot(1).phase(counted_phase("Second", "b"));
        ordered.complete(0);
        assert_eq!(
            recorder.events(),
            [r#"First ["a"]"#, r#"Done("First done")"#, r#"Second ["b"]"#]
        );

        ordered.slot(1).finished(0);
        ordered.slot(1).end(End::Done("Second done".to_owned()));
        ordered.complete(1);
        assert_eq!(
            recorder.events(),
            [
                r#"First ["a"]"#,
                r#"Done("First done")"#,
                r#"Second ["b"]"#,
                "finished 0",
                r#"Done("Second done")"#,
                r#"Third ["c"]"#,
                "finished 0",
                r#"Done("Third done")"#,
            ]
        );
    }

    /// Records when each phase began and ended, as the sink was told.
    #[derive(Default)]
    struct Clock(Mutex<Vec<(&'static str, Instant)>>);

    impl Progress for Clock {
        fn phase(&self, phase: Phase) {
            self.phase_at(phase, Instant::now());
        }
        fn phase_at(&self, _: Phase, began: Instant) {
            self.0.lock().unwrap().push(("began", began));
        }
        fn started(&self, _: usize) {}
        fn finished(&self, _: usize) {}
        fn end(&self, end: End) {
            self.end_at(end, Instant::now());
        }
        fn end_at(&self, _: End, ended: Instant) {
            self.0.lock().unwrap().push(("ended", ended));
        }
    }

    #[test]
    fn a_replayed_slot_keeps_when_its_phase_began_and_ended() {
        let clock = Clock::default();
        let ordered = Ordered::new(&clock, 2);
        let before = Instant::now();
        ordered.slot(1).phase(counted_phase("Second", "b"));
        ordered.slot(1).end(End::Done("Second done".to_owned()));
        let after = Instant::now();
        thread::sleep(Duration::from_millis(20));

        ordered.complete(1);
        ordered.complete(0);

        let told = clock.0.lock().unwrap().clone();
        assert_eq!(told.len(), 2);
        for (event, at) in told {
            assert!(before <= at && at <= after, "{event} replayed late");
        }
    }
}
