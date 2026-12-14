use std::fmt;
use std::io;
use std::process::{Command, ExitStatus};

use anyhow::Result;

use crate::progress::{Phase, Progress, Reading};
use crate::question::Lettered;
use crate::review::{self, DELETE_QUESTION};
use crate::screen::{Reflow, Render};
use crate::target::Target;

/// What the targets ask through, one question at a time.
pub trait Prompt {
    /// The terminal columns the questions and the review card wrap at.
    fn width(&self) -> usize;
    /// Starts a review: `card` shows under `heading` until the review is answered.
    fn review(&mut self, heading: &str, card: &dyn Reflow);
    /// Shows `value` with the next question, such as what deleting removes.
    fn note(&mut self, value: &dyn Reflow);
    fn confirm(&mut self, question: &str) -> Result<bool>;
    /// Asks whether to delete `worktrees` worktrees, which `deleting` identifies with their
    /// losses, so a yes given for other losses is never taken again.
    fn confirm_delete(&mut self, worktrees: usize, deleting: u64) -> Result<bool> {
        let _ = deleting;
        self.confirm(&review::delete_question(worktrees))
    }
    /// Takes a yes to `DELETE_QUESTION` about what `deleting` identifies, without asking it.
    fn delete_unasked(&mut self, deleting: u64) -> Result<()> {
        let _ = deleting;
        Ok(())
    }
    fn choose(&mut self, question: &str, choices: &[Choice]) -> Result<Choice>;
    /// Runs `read` to its end, showing `reading` while it runs where a screen shows it.
    fn read(&mut self, reading: &Reading, read: &mut (dyn FnMut() + Send)) -> Result<()> {
        let _ = reading;
        read();
        Ok(())
    }
}

/// What `read` returns, run through `prompt` with `reading` shown while it runs.
pub fn read<T: Send>(
    prompt: &mut dyn Prompt,
    reading: &Reading,
    read: impl FnOnce() -> T + Send,
) -> Result<T> {
    let mut read = Some(read);
    let mut value = None;
    prompt.read(reading, &mut || value = read.take().map(|read| read()))?;
    Ok(value.expect("the prompt ran the read"))
}

/// Where the removals write once every question is answered.
pub trait Applying {
    /// Writes a line to the record of the run, such as what was deleted, above any live line.
    fn report(&mut self, value: &dyn Render);
    /// Whether the record of the run goes to a terminal, which gets one outcome line per removal
    /// instead of a line before each.
    fn records_to_terminal(&self) -> bool;
    /// Whether each target ends with a row on the terminal that stands for its per-item lines.
    fn leaves_rows(&self) -> bool;
    /// Names the work under way on the live line, when there is one.
    fn start_progress(&mut self, phase: Phase);
    /// Where the work under way reports its items.
    fn progress(&self) -> &dyn Progress;
}

/// A question as the plan view asks it.
#[derive(Debug, Clone, Copy)]
pub enum Question<'a> {
    /// A target's yes or no question about what it removes or runs.
    Confirm(&'a str),
    /// What to do with the review under way.
    Choose(&'a str, &'a [Choice]),
    /// Whether to delete the review under way, and the given number of worktrees in all.
    ConfirmDelete(&'a str, usize),
}

impl Question<'_> {
    /// What Esc answers: no, or Keep it.
    pub fn safe_answer(&self) -> Answer {
        match self {
            Question::Confirm(_) | Question::ConfirmDelete(..) => Answer::Confirmed(false),
            Question::Choose(..) => Answer::Chosen(Choice::Keep),
        }
    }

    pub fn text(&self) -> &str {
        match self {
            Question::Confirm(text)
            | Question::Choose(text, _)
            | Question::ConfirmDelete(text, _) => text,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    Confirmed(bool),
    Chosen(Choice),
}

/// What the person did at a question.
#[derive(Debug)]
pub enum Reply {
    Answered(Answer),
    /// Backspace: back to the question before.
    Back,
    /// `q`: leave the view and remove nothing.
    Quit,
    /// Ctrl-C: leave the view, remove nothing, and exit with 130.
    Stop,
}

/// Asks one question at a time, as the plan view does with its keys.
pub trait Ask {
    fn width(&self) -> usize;
    /// The questions start over from the first, with the answers kept so far replayed.
    fn restart(&mut self);
    /// The next target's questions start.
    fn start_target(&mut self);
    fn review(&mut self, heading: &str, card: &dyn Reflow);
    fn note(&mut self, value: &dyn Reflow);
    /// Takes an answer without asking: one given before going back, or an unasked Delete.
    fn replay(&mut self, question: Question, answer: Answer);
    /// Asks `question` with `selected` highlighted, or the safe answer when `None`; Backspace
    /// goes back only when `can_go_back`.
    fn ask(
        &mut self,
        question: Question,
        selected: Option<Answer>,
        can_go_back: bool,
    ) -> Result<Reply>;
    /// Runs `read` to its end, as `Prompt::read` does.
    fn read(&mut self, reading: &Reading, read: &mut (dyn FnMut() + Send)) -> Result<()> {
        let _ = reading;
        read();
        Ok(())
    }
}

/// How asking every target's questions ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Asked {
    Answered,
    Quit,
    Stopped,
}

/// Asks every target's questions in order, removing nothing. Going back starts the questions
/// over and replays the answers kept, since an answer can change the questions after it.
pub fn ask_every(
    targets: &mut [Box<dyn Target + '_>],
    ask: &mut dyn Ask,
    launch: &mut dyn Launch,
) -> Result<Asked> {
    let mut conversation = Conversation {
        ask,
        given: Vec::new(),
        at: 0,
        selected: None,
        reviewing: None,
    };
    'questions: loop {
        conversation.at = 0;
        conversation.ask.restart();
        for target in targets.iter_mut() {
            conversation.ask.start_target();
            conversation.reviewing = None;
            match target.ask(&mut conversation, launch) {
                Ok(()) => {}
                Err(error) if error.is::<Back>() => continue 'questions,
                Err(error) if error.is::<Quit>() => return Ok(Asked::Quit),
                Err(error) if error.is::<Interrupted>() => return Ok(Asked::Stopped),
                Err(error) => return Err(error),
            }
        }
        return Ok(Asked::Answered);
    }
}

/// The answers given so far, which a pass over the questions replays up to `at`.
struct Conversation<'a> {
    ask: &'a mut dyn Ask,
    given: Vec<Given>,
    at: usize,
    /// The earlier answer to highlight at the question going back reached.
    selected: Option<Answer>,
    /// The heading of the review under way in this target.
    reviewing: Option<String>,
}

struct Given {
    answer: Answer,
    asked: Prompted,
}

/// Which question an answer was given to, so a pass replays it only at that question.
#[derive(PartialEq, Eq)]
struct Prompted {
    review: Option<String>,
    question: String,
    /// What a yes to `DELETE_QUESTION` deletes, as `Prompt::confirm_delete` identifies it.
    deleting: Option<u64>,
}

/// Backspace at a question with an answer before it.
#[derive(Debug)]
struct Back;

/// The person pressed `q` in the plan view.
#[derive(Debug)]
pub struct Quit;

impl Conversation<'_> {
    fn confirm_answer(&mut self, question: Question, deleting: Option<u64>) -> Result<bool> {
        match self.next(question, deleting, None)? {
            Answer::Confirmed(yes) => Ok(yes),
            Answer::Chosen(choice) => panic!("{choice:?} answers {question:?}"),
        }
    }

    /// The answer to `question`: replayed, `unasked` when given, or asked.
    fn next(
        &mut self,
        question: Question,
        deleting: Option<u64>,
        unasked: Option<Answer>,
    ) -> Result<Answer> {
        let confirms_delete = deleting.is_some();
        let asked = Prompted {
            review: self.reviewing.clone(),
            question: question.text().to_owned(),
            deleting,
        };
        if let Some(given) = self.given.get(self.at) {
            if given.asked == asked {
                self.at += 1;
                let answer = given.answer.clone();
                self.ask.replay(question, answer.clone());
                return Ok(answer);
            }
            if unasked.is_some() {
                // The replayed Delete was given for other losses, so its review is asked again.
                let delete = self.at - 1;
                self.selected = Some(self.given[delete].answer.clone());
                self.given.truncate(delete);
                return Err(Back.into());
            }
            self.given.truncate(self.at);
            self.selected = None;
        }
        loop {
            let reply = match &unasked {
                Some(answer) => {
                    self.ask.replay(question, answer.clone());
                    Reply::Answered(answer.clone())
                }
                None => self
                    .ask
                    .ask(question, self.selected.take(), !self.given.is_empty())?,
            };
            let answer = match reply {
                Reply::Answered(answer) => answer,
                Reply::Back if self.given.is_empty() => continue,
                Reply::Back => {
                    let back_to = if confirms_delete {
                        self.given.len() - 1
                    } else {
                        self.given
                            .iter()
                            .rposition(|given| given.asked.deleting.is_none())
                            .unwrap_or_default()
                    };
                    self.selected = Some(self.given[back_to].answer.clone());
                    self.given.truncate(back_to);
                    return Err(Back.into());
                }
                Reply::Quit => return Err(Quit.into()),
                Reply::Stop => return Err(Interrupted.into()),
            };
            match &answer {
                Answer::Chosen(
                    Choice::OpenPullRequest | Choice::OpenBranch | Choice::OpenFolder,
                ) => {}
                Answer::Confirmed(false) if confirms_delete => {
                    self.given.pop();
                    self.at -= 1;
                }
                _ => {
                    self.given.push(Given {
                        answer: answer.clone(),
                        asked,
                    });
                    self.at += 1;
                }
            }
            return Ok(answer);
        }
    }
}

impl Prompt for Conversation<'_> {
    fn width(&self) -> usize {
        self.ask.width()
    }

    fn review(&mut self, heading: &str, card: &dyn Reflow) {
        self.reviewing = Some(heading.to_owned());
        self.ask.review(heading, card);
    }

    fn note(&mut self, value: &dyn Reflow) {
        self.ask.note(value);
    }

    fn confirm(&mut self, question: &str) -> Result<bool> {
        self.confirm_answer(Question::Confirm(question), None)
    }

    fn confirm_delete(&mut self, worktrees: usize, deleting: u64) -> Result<bool> {
        let question = review::delete_question(worktrees);
        self.confirm_answer(
            Question::ConfirmDelete(&question, worktrees),
            Some(deleting),
        )
    }

    fn delete_unasked(&mut self, deleting: u64) -> Result<()> {
        let question = Question::ConfirmDelete(DELETE_QUESTION, 1);
        self.next(question, Some(deleting), Some(Answer::Confirmed(true)))?;
        Ok(())
    }

    fn choose(&mut self, question: &str, choices: &[Choice]) -> Result<Choice> {
        match self.next(Question::Choose(question, choices), None, None)? {
            Answer::Chosen(choice) => Ok(choice),
            Answer::Confirmed(yes) => panic!("{yes} answers {question:?}"),
        }
    }

    fn read(&mut self, reading: &Reading, read: &mut (dyn FnMut() + Send)) -> Result<()> {
        self.ask.read(reading, read)
    }
}

/// Answers yes to each target's question and keeps each review, reading no key.
pub struct Unattended;

impl Prompt for Unattended {
    fn width(&self) -> usize {
        80
    }

    fn review(&mut self, _: &str, _: &dyn Reflow) {}

    fn note(&mut self, _: &dyn Reflow) {}

    fn confirm(&mut self, _: &str) -> Result<bool> {
        Ok(true)
    }

    fn choose(&mut self, _: &str, _: &[Choice]) -> Result<Choice> {
        Ok(Choice::Keep)
    }
}

/// Answers no to each target's question and keeps each review, reading no key.
pub struct Declining;

impl Prompt for Declining {
    fn width(&self) -> usize {
        80
    }

    fn review(&mut self, _: &str, _: &dyn Reflow) {}

    fn note(&mut self, _: &dyn Reflow) {}

    fn confirm(&mut self, _: &str) -> Result<bool> {
        Ok(false)
    }

    fn choose(&mut self, _: &str, _: &[Choice]) -> Result<Choice> {
        Ok(Choice::Keep)
    }
}

pub trait Launch {
    /// Runs the tool to its end with stdin closed and its output captured, off the terminal.
    fn launch(&mut self, command: Command) -> Result<(), LaunchError>;
}

/// Why a launched tool did not do its job.
#[derive(Debug)]
pub enum LaunchError {
    CantRun {
        program: String,
        error: io::Error,
    },
    Failed {
        program: String,
        status: ExitStatus,
        stderr: Vec<u8>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Choice {
    Keep,
    /// Keeps this worktree and the given number of reviews after it, which stay unreviewed.
    KeepWithNext(usize),
    OpenPullRequest,
    OpenBranch,
    OpenFolder,
    Delete,
    /// Deletes this worktree and the given number of later reviews of its repository, named.
    DeleteRest {
        others: usize,
        repository: String,
    },
}

/// The person pressed Ctrl-C at a question.
#[derive(Debug)]
pub struct Interrupted;

/// The person pressed `q` or Esc to leave Settings.
#[derive(Debug)]
pub struct Left;

pub struct System;

impl Launch for System {
    fn launch(&mut self, mut command: Command) -> Result<(), LaunchError> {
        let program = command.get_program().to_string_lossy().into_owned();
        let output = match command.output() {
            Ok(output) => output,
            Err(error) => return Err(LaunchError::CantRun { program, error }),
        };
        if !output.status.success() {
            return Err(LaunchError::Failed {
                program,
                status: output.status,
                stderr: output.stderr,
            });
        }
        Ok(())
    }
}

impl Lettered for Choice {
    fn letter(&self) -> char {
        match self {
            Choice::Keep => 'k',
            Choice::KeepWithNext(_) => 'a',
            Choice::OpenPullRequest => 'p',
            Choice::OpenBranch => 'b',
            Choice::OpenFolder => 'f',
            Choice::Delete => 'd',
            Choice::DeleteRest { .. } => 'r',
        }
    }
}

impl fmt::Display for Choice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Choice::Keep => f.write_str("Keep it"),
            Choice::KeepWithNext(after) => write!(f, "Keep it and the other {after}"),
            Choice::OpenPullRequest => f.write_str("Open the pull request"),
            Choice::OpenBranch => f.write_str("Open the branch on GitHub"),
            Choice::OpenFolder => f.write_str("Open in Finder"),
            Choice::Delete => f.write_str("Delete the worktree..."),
            Choice::DeleteRest { others, repository } => {
                write!(f, "Delete it and the other {others} in {repository}...")
            }
        }
    }
}

impl fmt::Display for Interrupted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("interrupted")
    }
}

impl std::error::Error for Interrupted {}

impl fmt::Display for Left {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("left")
    }
}

impl std::error::Error for Left {}

impl fmt::Display for Quit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("quit")
    }
}

impl std::error::Error for Quit {}

impl fmt::Display for Back {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("back")
    }
}

impl std::error::Error for Back {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    use crate::plan::Failed;
    use crate::progress::Progress;
    use crate::run_record::LeftBehind;
    use crate::size::Size;
    use crate::target::{Section, View, entries};
    use crate::test_support::{Reply as Replied, answer_then_apply_all};

    const REMOVE: &str = "Remove 1 Codex temporary checkout (1.2 kB)?";
    const REVIEW: &str = "What should happen to this worktree?";
    const REVIEW_CHOICES: [Choice; 3] = [Choice::Keep, Choice::OpenFolder, Choice::Delete];

    /// A target that asks one yes/no question and then reviews one worktree, as the worktrees
    /// target does, and keeps the last answers it got.
    #[derive(Default)]
    struct Asking {
        answers: Vec<String>,
        applied: Arc<Mutex<Vec<String>>>,
        /// What deleting discards differs on each pass, as when a file appears.
        losses_change: bool,
        /// The worktree turns unreadable after the first pass, so its review is skipped.
        review_fails_again: bool,
        /// Delete takes its yes without asking, as with `confirm_delete = false`.
        delete_unasked: bool,
        passes: u64,
    }

    impl Target for Asking {
        fn name(&self) -> &str {
            "asking"
        }

        fn in_repositories(&self) -> bool {
            false
        }

        fn plan(&mut self, _: &dyn Progress) {}

        fn sections(&self, _: View) -> Vec<Section<'_>> {
            Vec::new()
        }

        fn planned_size(&self) -> Option<Size> {
            None
        }

        fn ask(&mut self, prompt: &mut dyn Prompt, _: &mut dyn Launch) -> Result<()> {
            self.answers.clear();
            self.passes += 1;
            let remove = prompt.confirm(REMOVE)?;
            self.answers.push(format!("remove {remove}"));
            if self.review_fails_again && self.passes > 1 {
                return Ok(());
            }
            prompt.review("~/worktree", &String::new());
            loop {
                match prompt.choose(REVIEW, &REVIEW_CHOICES)? {
                    Choice::Delete => {
                        let deleting = if self.losses_change { self.passes } else { 0 };
                        if self.delete_unasked {
                            prompt.delete_unasked(deleting)?;
                            self.answers.push("delete".to_owned());
                            return Ok(());
                        }
                        if prompt.confirm_delete(1, deleting)? {
                            self.answers.push("delete".to_owned());
                            return Ok(());
                        }
                    }
                    Choice::OpenFolder => prompt.note(&"  Opened ~/worktree\n".to_owned()),
                    choice => {
                        self.answers.push(format!("{choice}"));
                        return Ok(());
                    }
                }
            }
        }

        fn apply(&mut self, _: &mut dyn Applying) {
            *self.applied.lock().unwrap() = self.answers.clone();
        }

        fn result(&self, _: View) -> Box<dyn Render + '_> {
            Box::new(String::new())
        }

        fn failed(&self) -> Failed<'_> {
            entries::failed(&[], &[], Path::new("/Users/dev"))
        }

        fn freed(&self) -> Option<Size> {
            None
        }

        fn left_behind(&self) -> LeftBehind {
            LeftBehind::default()
        }
    }

    /// A question asked, with the answer highlighted when it was asked.
    type Shown = (String, Option<Answer>);

    /// The answers applied after `replies`, the questions asked, and how asking ended.
    fn after(replies: Vec<Replied>) -> (Vec<String>, Vec<Shown>, Asked) {
        let applied = Arc::default();
        let mut targets: Vec<Box<dyn Target>> = vec![Box::new(Asking {
            applied: Arc::clone(&applied),
            ..Asking::default()
        })];
        let (script, asked) = answer_then_apply_all(&mut targets, replies);
        assert!(script.is_done(), "replies left");
        let asked_with = script.questions.into_iter().zip(script.selected).collect();
        (
            std::mem::take(&mut applied.lock().unwrap()),
            asked_with,
            asked.unwrap(),
        )
    }

    fn question(text: &str, selected: Option<Answer>) -> Shown {
        (text.to_owned(), selected)
    }

    /// Answers yes and Delete, and keeps the kind of each question that reached it.
    #[derive(Default)]
    struct Deleting(Vec<&'static str>);

    impl Ask for Deleting {
        fn width(&self) -> usize {
            80
        }

        fn restart(&mut self) {}

        fn start_target(&mut self) {}

        fn review(&mut self, _: &str, _: &dyn Reflow) {}

        fn note(&mut self, _: &dyn Reflow) {}

        fn replay(&mut self, _: Question, _: Answer) {}

        fn ask(&mut self, question: Question, _: Option<Answer>, _: bool) -> Result<Reply> {
            let (kind, answer) = match question {
                Question::Confirm(_) => ("confirm", Answer::Confirmed(true)),
                Question::Choose(..) => ("choose", Answer::Chosen(Choice::Delete)),
                Question::ConfirmDelete(..) => ("confirm delete", Answer::Confirmed(true)),
            };
            self.0.push(kind);
            Ok(Reply::Answered(answer))
        }
    }

    #[test]
    fn a_reviews_delete_confirmation_reaches_the_view_apart_from_a_targets_yes_or_no() {
        let mut targets: Vec<Box<dyn Target>> = vec![Box::new(Asking::default())];
        let mut deleting = Deleting::default();

        let asked = ask_every(&mut targets, &mut deleting, &mut System).unwrap();

        assert_eq!(asked, Asked::Answered);
        assert_eq!(deleting.0, ["confirm", "choose", "confirm delete"]);
    }

    #[test]
    fn removal_applies_the_answers_given() {
        let (applied, _, asked) = after(vec![Replied::Yes, Replied::Pick(Choice::Keep)]);

        assert_eq!(asked, Asked::Answered);
        assert_eq!(applied, ["remove true", "Keep it"]);
    }

    #[test]
    fn back_asks_the_previous_question_again_with_its_answer_highlighted() {
        let (applied, questions, _) = after(vec![
            Replied::Yes,
            Replied::Back,
            Replied::No,
            Replied::Pick(Choice::Keep),
        ]);

        assert_eq!(
            questions,
            [
                question(REMOVE, None),
                question(REVIEW, None),
                question(REMOVE, Some(Answer::Confirmed(true))),
                question(REVIEW, None),
            ]
        );
        assert_eq!(applied, ["remove false", "Keep it"]);
    }

    #[test]
    fn back_at_the_first_question_does_nothing() {
        let (applied, questions, _) = after(vec![
            Replied::Back,
            Replied::Yes,
            Replied::Pick(Choice::Keep),
        ]);

        assert_eq!(
            questions[..2],
            [question(REMOVE, None), question(REMOVE, None)]
        );
        assert_eq!(applied, ["remove true", "Keep it"]);
    }

    #[test]
    fn back_at_delete_it_returns_to_the_choices_with_delete_highlighted() {
        let (applied, questions, _) = after(vec![
            Replied::Yes,
            Replied::Pick(Choice::Delete),
            Replied::Back,
            Replied::Pick(Choice::Keep),
        ]);

        assert_eq!(
            questions[1..],
            [
                question(REVIEW, None),
                question(DELETE_QUESTION, None),
                question(REVIEW, Some(Answer::Chosen(Choice::Delete))),
            ]
        );
        assert_eq!(applied, ["remove true", "Keep it"]);
    }

    #[test]
    fn back_after_a_deleted_review_returns_to_its_choices_not_to_delete_it() {
        let mut targets: Vec<Box<dyn Target>> =
            vec![Box::new(Asking::default()), Box::new(Asking::default())];
        let replies = vec![
            Replied::Yes,
            Replied::Pick(Choice::Delete),
            Replied::Yes,
            Replied::Back,
            Replied::Pick(Choice::Keep),
            Replied::No,
            Replied::Pick(Choice::Keep),
        ];

        let (script, asked) = answer_then_apply_all(&mut targets, replies);

        assert_eq!(asked.unwrap(), Asked::Answered);
        assert_eq!(script.questions[4], REVIEW);
        assert_eq!(script.selected[4], Some(Answer::Chosen(Choice::Delete)));
        assert!(script.is_done());
    }

    #[test]
    fn going_back_asks_delete_it_again_when_what_deleting_discards_changed() {
        let mut targets: Vec<Box<dyn Target>> = vec![
            Box::new(Asking {
                losses_change: true,
                ..Asking::default()
            }),
            Box::new(Asking::default()),
        ];
        let replies = vec![
            Replied::Yes,
            Replied::Pick(Choice::Delete),
            Replied::Yes,
            Replied::No,
            Replied::Back,
            Replied::Yes,
            Replied::No,
            Replied::Pick(Choice::Keep),
        ];

        let (script, asked) = answer_then_apply_all(&mut targets, replies);

        assert_eq!(asked.unwrap(), Asked::Answered);
        assert_eq!(
            script.questions[5..],
            [DELETE_QUESTION, REMOVE, REVIEW],
            "{:?}",
            script.questions
        );
        assert_eq!(script.selected[5], None);
        assert!(script.is_done());
    }

    #[test]
    fn going_back_past_an_unasked_delete_asks_its_review_again_when_its_losses_changed() {
        let applied = Arc::default();
        let mut targets: Vec<Box<dyn Target>> = vec![
            Box::new(Asking {
                losses_change: true,
                delete_unasked: true,
                applied: Arc::clone(&applied),
                ..Asking::default()
            }),
            Box::new(Asking::default()),
        ];
        let replies = vec![
            Replied::Yes,
            Replied::Pick(Choice::Delete),
            Replied::Yes,
            Replied::Back,
            Replied::Pick(Choice::Keep),
            Replied::Yes,
            Replied::Pick(Choice::Keep),
        ];

        let (script, asked) = answer_then_apply_all(&mut targets, replies);

        assert_eq!(asked.unwrap(), Asked::Answered);
        assert_eq!(
            script.questions[3..],
            [REVIEW, REVIEW, REMOVE, REVIEW],
            "{:?}",
            script.questions
        );
        assert_eq!(script.selected[4], Some(Answer::Chosen(Choice::Delete)));
        assert_eq!(*applied.lock().unwrap(), ["remove true", "Keep it"]);
        assert!(script.is_done());
    }

    #[test]
    fn going_back_past_a_review_that_failed_asks_the_question_that_took_its_place() {
        let mut targets: Vec<Box<dyn Target>> = vec![
            Box::new(Asking {
                review_fails_again: true,
                ..Asking::default()
            }),
            Box::new(Asking::default()),
        ];
        let replies = vec![
            Replied::Yes,
            Replied::Pick(Choice::Keep),
            Replied::Yes,
            Replied::Back,
            Replied::No,
            Replied::Pick(Choice::Keep),
        ];

        let (script, asked) = answer_then_apply_all(&mut targets, replies);

        assert_eq!(asked.unwrap(), Asked::Answered);
        assert_eq!(script.questions[3..], [REVIEW, REMOVE, REVIEW]);
        assert!(script.is_done());
    }

    #[test]
    fn no_at_delete_it_and_an_open_leave_nothing_to_go_back_to() {
        let (applied, questions, _) = after(vec![
            Replied::Yes,
            Replied::Pick(Choice::Delete),
            Replied::No,
            Replied::Pick(Choice::OpenFolder),
            Replied::Back,
            Replied::Yes,
            Replied::Pick(Choice::Keep),
        ]);

        assert_eq!(
            questions[5..],
            [
                question(REMOVE, Some(Answer::Confirmed(true))),
                question(REVIEW, None),
            ]
        );
        assert_eq!(applied, ["remove true", "Keep it"]);
    }

    #[test]
    fn escape_takes_no_and_keep_it() {
        let (applied, _, _) = after(vec![Replied::Escape, Replied::Escape]);

        assert_eq!(applied, ["remove false", "Keep it"]);
    }

    #[test]
    fn a_quit_or_ctrl_c_applies_no_answer() {
        for (reply, ended) in [
            (Replied::Quit, Asked::Quit),
            (Replied::Interrupt, Asked::Stopped),
        ] {
            let (applied, _, asked) = after(vec![Replied::Yes, reply]);

            assert_eq!(asked, ended);
            assert!(applied.is_empty(), "{applied:?}");
        }
    }

    fn launch(script: &str) -> Result<(), LaunchError> {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        System.launch(command)
    }

    #[test]
    fn a_failed_launch_carries_what_the_tool_wrote_to_stderr_but_not_stdout() {
        let failed = launch("echo 'Opening the page'; echo 'not logged in' >&2; exit 1");

        let Err(LaunchError::Failed {
            program,
            status,
            stderr,
        }) = failed
        else {
            panic!("{failed:?}");
        };
        assert_eq!(program, "sh");
        assert_eq!(status.code(), Some(1));
        assert_eq!(stderr, b"not logged in\n");
    }

    #[test]
    fn a_tool_that_cannot_start_is_named() {
        let failed = System.launch(Command::new("balai-no-such-tool"));

        let Err(LaunchError::CantRun { program, error }) = failed else {
            panic!("{failed:?}");
        };
        assert_eq!(program, "balai-no-such-tool");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn keeping_the_rest_names_how_many_follow() {
        assert_eq!(
            Choice::KeepWithNext(28).to_string(),
            "Keep it and the other 28"
        );
        assert_eq!(
            Choice::KeepWithNext(1).to_string(),
            "Keep it and the other 1"
        );
    }
}
