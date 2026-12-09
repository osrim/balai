use std::io::Write;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use console::{measure_text_width, truncate_str};

use crate::style;
use crate::term::Decision;

pub const CHECKING: &str = "Checking repositories";
pub const FETCHING: &str = "Fetching repositories";
pub const LOOKING_UP: &str = "Looking up pull requests";
pub const MEASURING: &str = "Measuring sizes";

const FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const TICK: Duration = Duration::from_millis(100);
/// How long the line goes without an event before it shows the seconds spent on its item.
const QUIET: Duration = Duration::from_secs(2);
const CLEAR: &str = "\r\x1b[K";

/// What planning tells the live line. Items are indexes into the current phase's items.
pub trait Progress: Sync {
    fn phase(&self, phase: Phase);
    fn started(&self, item: usize);
    fn finished(&self, item: usize);
}

/// Progress that goes nowhere: off a terminal, and in tests.
pub struct Silent;

impl Progress for Silent {
    fn phase(&self, _: Phase) {}
    fn started(&self, _: usize) {}
    fn finished(&self, _: usize) {}
}

pub enum Phase {
    /// Finding repositories under the roots, written as `~/` paths: no count.
    Discovery { roots: Vec<String> },
    Counted {
        activity: &'static str,
        items: Vec<String>,
    },
}

/// A phase as the line shows it: the current item is the first one not finished, which is the
/// one that has waited longest, since every phase starts its items in order.
struct State {
    activity: String,
    items: Vec<String>,
    counted: bool,
    started: Vec<Option<Instant>>,
    finished: Vec<bool>,
    done: usize,
    last_event: Instant,
}

impl State {
    fn new(phase: Phase, now: Instant) -> Self {
        let (activity, items, counted) = match phase {
            Phase::Discovery { roots } => (
                format!("Finding repositories under {}", roots.join(", ")),
                Vec::new(),
                false,
            ),
            Phase::Counted { activity, items } => (activity.to_owned(), items, true),
        };
        Self {
            activity,
            started: vec![None; items.len()],
            finished: vec![false; items.len()],
            items,
            counted,
            done: 0,
            last_event: now,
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
            count: self.counted.then_some((self.done, self.items.len())),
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
    width: usize,
    frame: usize,
    drawn: String,
    stopped: bool,
}

impl Drawing {
    fn draw(&mut self) {
        let frame = self
            .decision
            .unicode
            .then(|| FRAMES[self.frame % FRAMES.len()]);
        let text = self
            .state
            .line(Instant::now(), frame)
            .render(self.width, self.decision);
        if text != self.drawn {
            let _ = write!(self.writer, "\r{text}\x1b[K");
            let _ = self.writer.flush();
            self.drawn = text;
        }
    }
}

impl LiveLine {
    /// Draws the first frame of `phase` on `writer` at once, then starts the ticker.
    pub fn start(
        writer: Box<dyn Write + Send>,
        decision: Decision,
        width: usize,
        phase: Phase,
    ) -> Self {
        let shared = Arc::new(Shared {
            drawing: Mutex::new(Drawing {
                state: State::new(phase, Instant::now()),
                writer,
                decision,
                width,
                frame: 0,
                drawn: String::new(),
                stopped: false,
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
        self.shared.lock().state = State::new(phase, Instant::now());
    }

    fn started(&self, item: usize) {
        self.shared.lock().state.start(item, Instant::now());
    }

    fn finished(&self, item: usize) {
        self.shared.lock().state.finish(item, Instant::now());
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
    fn screens() -> [(&'static str, Line<'static>); 6] {
        let slow = Line {
            elapsed: Some(24),
            ..line(FETCHING, Some((11, 12)), Some("legacy-api"))
        };
        [
            (
                "progress-03-discovery",
                line("Finding repositories under ~/projects, ~/work", None, None),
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
            "⠹ Fetching repositories, 11 of 12: legacy-api \x1b[2m(24 s)\x1b[0m"
        );
    }

    #[test]
    fn a_line_without_a_frame_starts_with_its_text() {
        let ascii = &screens()[5].1;

        assert_eq!(
            ascii.render(80, ASCII),
            "Fetching repositories, 11 of 12: legacy-api (24 s)"
        );
    }

    #[test]
    fn a_long_line_cuts_the_current_item_first() {
        let line = line(FETCHING, Some((3, 12)), Some("a-very-long-repository-name"));

        assert_eq!(
            line.render(40, NO_COLOR),
            "⠹ Fetching repositories, 3 of 12: a-ver"
        );
        assert_eq!(measure_text_width(&line.render(40, NO_COLOR)), 39);
    }

    #[test]
    fn a_line_with_no_room_for_the_current_item_drops_it_then_cuts_the_activity() {
        let line = line(LOOKING_UP, Some((2, 3)), Some("webapp"));

        assert_eq!(
            line.render(36, NO_COLOR),
            "⠹ Looking up pull requests, 2 of 3"
        );
        assert_eq!(line.render(30, NO_COLOR), "⠹ Looking up pull req, 2 of 3");
    }

    #[test]
    fn a_line_keeps_its_count_and_elapsed_seconds_while_the_activity_has_room() {
        let line = Line {
            elapsed: Some(24),
            ..line(FETCHING, Some((11, 12)), Some("legacy-api"))
        };

        assert_eq!(line.render(30, NO_COLOR), "⠹ Fetching r, 11 of 12 (24 s)");
    }

    #[test]
    fn a_line_narrower_than_its_count_is_cut_so_it_never_wraps() {
        let line = line(FETCHING, Some((11, 12)), Some("legacy-api"));

        assert_eq!(line.render(8, NO_COLOR), "⠹ , 11");
        assert_eq!(line.render(0, NO_COLOR), "");
    }

    #[test]
    fn discovery_names_the_roots_and_has_no_count() {
        let phase = Phase::Discovery {
            roots: vec!["~/projects".to_owned(), "~/work".to_owned()],
        };
        let state = State::new(phase, Instant::now());

        assert_eq!(
            state.line(Instant::now(), SPINNING),
            line("Finding repositories under ~/projects, ~/work", None, None)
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
            roots: vec!["~/projects".to_owned()],
        }
    }

    #[test]
    fn the_first_frame_is_drawn_at_start() {
        let written = Shared::default();
        let live = LiveLine::start(Box::new(written.clone()), NO_COLOR, 80, discovery());

        assert!(
            written
                .text()
                .starts_with("\r⠋ Finding repositories under ~/projects\x1b[K"),
            "{:?}",
            written.text()
        );
        drop(live);
    }

    #[test]
    fn the_ticker_turns_the_frame_and_shows_new_events() {
        let written = Shared::default();
        let live = LiveLine::start(Box::new(written.clone()), NO_COLOR, 80, discovery());

        live.phase(Phase::Counted {
            activity: CHECKING,
            items: vec!["api".to_owned()],
        });
        thread::sleep(Duration::from_millis(350));
        drop(live);

        let text = written.text();
        assert!(text.contains("\r⠙ "), "{text:?}");
        assert!(
            text.contains(" Checking repositories, 0 of 1: api\x1b[K"),
            "{text:?}"
        );
    }

    #[test]
    fn without_a_spinner_the_line_is_drawn_again_only_when_it_changes() {
        let written = Shared::default();
        let live = LiveLine::start(Box::new(written.clone()), ASCII, 80, discovery());

        thread::sleep(Duration::from_millis(350));
        drop(live);

        assert_eq!(
            written.text(),
            "\rFinding repositories under ~/projects\x1b[K\r\x1b[K"
        );
    }

    #[test]
    fn dropping_the_line_clears_it_and_stops_the_ticker() {
        let written = Shared::default();
        let live = LiveLine::start(Box::new(written.clone()), NO_COLOR, 80, discovery());

        drop(live);
        let cleared = written.text();
        thread::sleep(Duration::from_millis(250));

        assert!(cleared.ends_with("\r\x1b[K"), "{cleared:?}");
        assert_eq!(written.text(), cleared);
    }

    #[test]
    fn the_line_never_hides_the_cursor() {
        let written = Shared::default();
        let live = LiveLine::start(Box::new(written.clone()), STYLED, 80, discovery());

        thread::sleep(Duration::from_millis(150));
        drop(live);

        assert!(!written.text().contains("\x1b[?25"), "{:?}", written.text());
    }
}
