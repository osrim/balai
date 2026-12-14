mod fixture;
mod pty;

use std::fs::File;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use fixture::{Fixture, age_worktree, commit, days_ago, git, run, trash_entry};
use pty::{Ended, Pty, QUIT_HINT, Session, assert_snapshot};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;

const DAY: u64 = 24 * 60 * 60;
const FIFTEEN_DAYS: Duration = Duration::from_secs(15 * DAY);
const UTF8: (&str, &str) = ("LANG", "en_US.UTF-8");
const ASCII: (&str, &str) = ("LANG", "C");
const ENTER: &str = "\r";
const ESCAPE: &str = "\x1b";
const BACKSPACE: &str = "\x7f";
const CTRL_C: &str = "\x03";
const UP: &str = "\x1b[A";
const DOWN: &str = "\x1b[B";
const RIGHT: &str = "\x1b[C";
const LEFT: &str = "\x1b[D";
const ALTERNATE_SCREEN: &str = "\x1b[?1049h";

/// A merged worktree, a worktree to review and a Codex temporary checkout: three questions.
struct Plan {
    fixture: Fixture,
    merged: PathBuf,
    review: PathBuf,
    path: PathBuf,
}

impl Plan {
    fn new() -> Self {
        let fixture = Fixture::new();
        let (_, repo) = fixture.cloned_repo("app", "main");
        let merged = fixture.idle_worktree(&repo, "merged");
        let review = fixture.worktree(&repo, "work");
        commit(&review, "work.txt");
        age_worktree(&review);
        let path = fixture.home_file(".codex/.tmp/git-old/HEAD", FIFTEEN_DAYS);
        Self {
            fixture,
            merged,
            review,
            path,
        }
    }

    fn clean_on(&self, pty: &Pty, env: &[(&str, &str)]) -> Command {
        let mut command = self.fixture.command(&["clean"]);
        command
            .env("TERM", "xterm-256color")
            .env_remove("NO_COLOR")
            .env_remove("CLICOLOR")
            .env_remove("CLICOLOR_FORCE")
            .env_remove("LC_ALL")
            .env_remove("LC_CTYPE")
            .env(UTF8.0, UTF8.1)
            .envs(env.iter().copied())
            .stdin(pty.stdio())
            .stdout(pty.stdio())
            .stderr(pty.stdio());
        command
    }

    /// Starts `balai clean` on an 80x24 pty and waits for the plan view's first question.
    fn open(&self, env: &[(&str, &str)]) -> Session {
        let pty = Pty::open();
        let command = self.clean_on(&pty, env);
        let session = pty.spawn(command);
        session.wait_for_frame(QUIT_HINT);
        session
    }
}

/// The screen as text, with each size, commit hash and date replaced.
fn frame(session: &Session) -> String {
    normalized(&(session.screen().lines().join("\n") + "\n"))
}

fn normalized(text: &str) -> String {
    let is_hash = |word: &str| word.len() == 7 && word.chars().all(|c| c.is_ascii_hexdigit());
    let is_date = |word: &str| {
        let date = word.trim_start_matches('(').trim_end_matches(')');
        date.len() == 10 && date.chars().all(|c| c.is_ascii_digit() || c == '-')
    };
    let lines: Vec<String> = without_sizes(text)
        .split('\n')
        .map(|line| {
            let row = line.trim_start();
            if let Some((hash, subject)) = row.split_once("  ")
                && is_hash(hash)
            {
                let indent = &line[..line.len() - row.len()];
                return format!("{indent}<hash>  {subject}");
            }
            line.split(' ')
                .map(|word| {
                    if is_date(word) {
                        "(<date>)".to_owned()
                    } else {
                        word.to_owned()
                    }
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    lines.join("\n")
}

#[test]
fn the_snapshot_replaces_a_commit_hash_made_entirely_of_letters() {
    assert_eq!(
        normalized("                   adfbaef  work.txt"),
        "                   <hash>  work.txt"
    );
}

fn without_sizes(text: &str) -> String {
    let units = ["B", "kB", "MB", "GB"];
    let words: Vec<&str> = text.split(' ').collect();
    let mut kept = Vec::new();
    let mut index = 0;
    while index < words.len() {
        let word = words[index];
        let number = word.trim_start_matches('(');
        let is_number =
            !number.is_empty() && number.chars().all(|c| c.is_ascii_digit() || c == '.');
        let unit = words.get(index + 1).and_then(|next| {
            units
                .iter()
                .find_map(|unit| next.strip_prefix(unit))
                .filter(|rest| rest.is_empty() || rest.starts_with([')', '?', '.', ',', '\n']))
        });
        match unit {
            Some(rest) if is_number => {
                let open = &word[..word.len() - number.len()];
                kept.push(format!("{open}<size>{rest}"));
                index += 2;
            }
            _ => {
                kept.push(word.to_owned());
                index += 1;
            }
        }
    }
    kept.join(" ")
}

/// Sends `keys`, which close the view, and waits for balai to exit.
fn ending_with(mut session: Session, keys: &str) -> Ended {
    session.send(keys);
    session.finish()
}

/// What stays on the normal screen and in its scrollback after the planning rows, which
/// `tests/progress.rs` covers.
fn scrollback(ended: &Ended) -> String {
    let lines: Vec<String> = ended
        .screen
        .lines()
        .into_iter()
        .skip_while(|line| line.starts_with(['✓', '◎', '✗']))
        .collect();
    normalized(&(lines.join("\n") + "\n"))
}

#[test]
fn the_first_question_shows_the_plan_with_the_asked_section_marked() {
    let plan = Plan::new();
    let session = plan.open(&[]);

    assert_snapshot("plan-view-01-merged.txt", &frame(&session));
    let ended = ending_with(session, "q");
    assert_eq!(ended.status.code(), Some(0));
}

#[test]
fn v_expands_the_asked_section_to_its_verbose_listing_and_folds_it_again() {
    let plan = Plan::new();
    let mut session = plan.open(&[]);
    let folded = frame(&session);

    session.press("v");
    assert_snapshot("plan-view-06-details.txt", &frame(&session));
    session.press("v");

    assert_eq!(frame(&session), folded);
    ending_with(session, "q");
}

#[test]
fn the_next_question_and_backspace_show_each_section_folded() {
    let plan = Plan::new();
    let mut session = plan.open(&[]);
    let folded = frame(&session);

    session.press("v");
    session.press("y");
    session.press("k");
    let next = frame(&session);
    session.press(BACKSPACE);
    session.press(BACKSPACE);

    let body = |frame: &str| frame.lines().take(20).collect::<Vec<_>>().join("\n");
    assert!(
        next.contains("\nCodex temporary checkouts\n  ➤ Remove 1  <size>\n\n"),
        "{next}"
    );
    assert_eq!(body(&frame(&session)), body(&folded));
    ending_with(session, "q");
}

#[test]
fn ascii_glyphs_draw_the_same_frame() {
    let plan = Plan::new();
    let session = plan.open(&[ASCII]);

    assert_snapshot("plan-view-01-merged.ascii.txt", &frame(&session));
    ending_with(session, "q");
}

#[test]
fn answering_folds_each_section_and_shows_each_review_on_its_card() {
    let plan = Plan::new();
    let mut session = plan.open(&[]);

    session.press("y");
    assert_snapshot("plan-view-02-review.txt", &frame(&session));
    session.press("d");
    assert_snapshot("plan-view-03-delete-it.txt", &frame(&session));
    plan.fixture.trace_git("log", "0.4");
    session.press(BACKSPACE);
    let back = frame(&session);
    assert!(back.contains("➤ d  Delete the worktree..."), "{back}");
    session.press("k");
    assert_snapshot("plan-view-04-folded.txt", &frame(&session));
    let ended = ending_with(session, ENTER);

    assert_eq!(ended.status.code(), Some(0), "{}", scrollback(&ended));
    assert_snapshot("plan-view-05-summary.txt", &scrollback(&ended));
    assert!(!plan.merged.exists());
    assert!(plan.review.exists());
    assert!(plan.path.exists());
}

fn seconds_ago(seconds: u64) -> u64 {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("after 1970");
    now.as_secs() - seconds
}

#[test]
fn the_review_card_dates_edits_newer_than_the_last_commit() {
    let fixture = Fixture::new();
    let (_, repo) = fixture.cloned_repo("app", "main");
    let review = fixture.worktree(&repo, "work");
    std::fs::write(review.join("work.txt"), "work\n").expect("work file");
    run(&mut git(&review, &["add", "."]));
    let committed = format!("@{} +0000", seconds_ago(30 * DAY));
    run(git(&review, &["commit", "-q", "-m", "work.txt"])
        .env("GIT_AUTHOR_DATE", &committed)
        .env("GIT_COMMITTER_DATE", &committed));
    age_worktree(&review);
    std::fs::write(review.join("work.txt"), "edited\n").expect("edit");
    File::open(review.join("work.txt"))
        .expect("open to age")
        .set_modified(SystemTime::now() - Duration::from_secs(5 * DAY))
        .expect("set modified");
    let session = only(fixture).open(&[]);

    let screen = session.screen().lines().join("\n");
    assert!(
        screen.contains(&format!(
            "  Last commit    work.txt ({})\n  Last change    5 days ago (",
            days_ago(30)
        )),
        "{screen}"
    );
    assert_snapshot("plan-view-07-last-change.txt", &frame(&session));
    ending_with(session, "q");
}

#[test]
fn a_review_card_whose_checkout_changed_still_dates_the_last_change_the_plan_saw() {
    let plan = Plan::new();
    let mut session = plan.open(&[]);
    run(&mut git(&plan.review, &["switch", "-q", "-c", "other"]));

    session.press("y");

    let card = frame(&session);
    assert!(
        card.contains("  Why it's here  not merged\n  Last change    10 days ago (<date>)\n"),
        "{card}"
    );
    assert!(!card.contains("Last commit"), "{card}");
    ending_with(session, "q");
}

impl Plan {
    /// Turns the second "Delete this worktree?" question off, and leaves the review with the
    /// uncommitted `files` its card lists.
    fn deleting_unasked(files: &[&str]) -> Self {
        let plan = Self::new();
        plan.fixture.write_config(&format!(
            "scan_folders = [{:?}]\n\n[targets.worktrees]\nidle_days = 3\nconfirm_delete = false\n",
            plan.fixture.projects()
        ));
        for file in files {
            std::fs::write(plan.review.join(file), "unsaved\n").expect("an uncommitted file");
        }
        age_worktree(&plan.review);
        plan
    }

    /// Answers the merged question, then Delete at the review.
    fn delete_the_review(&self) -> Session {
        let mut session = self.open(&[]);
        session.press("y");
        session.press("d");
        session
    }
}

#[test]
fn with_confirm_delete_off_delete_asks_nothing_when_the_card_showed_every_loss() {
    let plan = Plan::deleting_unasked(&["draft.txt"]);
    let mut session = plan.delete_the_review();

    assert_snapshot("plan-view-08-deleted-unasked.txt", &frame(&session));
    session.press(BACKSPACE);
    let back = frame(&session);
    assert!(back.contains("➤ d  Delete the worktree..."), "{back}");
    session.press(ENTER);
    let next = frame(&session);
    assert!(next.contains("question 3 of 3"), "{next}");
    let ended = ending_with(session, ENTER);

    assert_eq!(ended.status.code(), Some(0), "{}", scrollback(&ended));
    assert!(!plan.review.exists());
    assert!(plan.path.exists());
}

#[test]
fn with_confirm_delete_off_delete_asks_when_a_file_isnt_on_the_card() {
    let plan = Plan::deleting_unasked(&["draft.txt"]);
    let mut session = plan.open(&[]);
    session.press("y");
    std::fs::write(plan.review.join("new.txt"), "new\n").expect("a file the card didn't list");
    session.press("d");

    assert_snapshot("plan-view-09-delete-asks.txt", &frame(&session));
    session.press(BACKSPACE);
    let back = frame(&session);
    assert!(
        back.contains("? What should happen to this worktree?"),
        "{back}"
    );
    assert!(back.contains("➤ d  Delete the worktree..."), "{back}");
    ending_with(session, "q");
    assert!(plan.review.exists());
}

#[test]
fn with_confirm_delete_off_delete_asks_when_a_listed_file_changed_state() {
    let plan = Plan::deleting_unasked(&["draft.txt"]);
    let mut session = plan.open(&[]);
    session.press("y");
    run(&mut git(&plan.review, &["add", "draft.txt"]));
    session.press("d");

    let asked = frame(&session);
    assert!(asked.contains("? Delete this worktree?"), "{asked}");
    ending_with(session, "q");
}

#[test]
fn with_confirm_delete_off_delete_asks_when_a_listed_file_changed_contents() {
    let plan = Plan::deleting_unasked(&["draft.txt"]);
    let mut session = plan.open(&[]);
    session.press("y");
    std::fs::write(plan.review.join("draft.txt"), "edited\n").expect("an edit after the card");
    session.press("d");

    let asked = frame(&session);
    assert!(asked.contains("? Delete this worktree?"), "{asked}");
    ending_with(session, "q");
}

#[test]
fn with_confirm_delete_off_delete_asks_when_the_card_lists_only_some_files() {
    let plan = Plan::deleting_unasked(&["a.txt", "b.txt", "c.txt", "d.txt", "e.txt", "f.txt"]);
    let session = plan.delete_the_review();

    let asked = frame(&session);
    assert!(asked.contains("? Delete this worktree?"), "{asked}");
    assert!(
        asked.contains("  Also lost:\n    untracked  f.txt\n"),
        "{asked}"
    );
    ending_with(session, "q");
}

#[test]
fn a_worktree_whose_files_changed_after_an_unasked_delete_is_kept() {
    let plan = Plan::deleting_unasked(&["draft.txt"]);
    let session = plan.delete_the_review();
    std::fs::write(plan.review.join("draft.txt"), "edited\n").expect("an edit after Delete");
    let ended = ending_with(session, ENTER);

    assert_eq!(ended.status.code(), Some(1), "{}", scrollback(&ended));
    assert!(
        scrollback(&ended).contains("its files changed after you confirmed, so it was kept"),
        "{}",
        scrollback(&ended)
    );
    assert!(plan.review.exists());
}

/// A merged worktree, then four reviews sorted by risk: `app one` and `lib other` with
/// uncommitted files, then `app second` and `app third`, not merged. `confirm_delete` is off.
struct Repository {
    fixture: Fixture,
    merged: PathBuf,
    one: PathBuf,
    second: PathBuf,
    third: PathBuf,
    other: PathBuf,
}

impl Repository {
    fn new() -> Self {
        let fixture = Fixture::new();
        fixture.write_config(&format!(
            "scan_folders = [{:?}]\n\n[targets.worktrees]\nidle_days = 3\nconfirm_delete = false\n",
            fixture.projects()
        ));
        let (_, app) = fixture.cloned_repo("app", "main");
        let (_, lib) = fixture.cloned_repo("lib", "main");
        let merged = fixture.idle_worktree(&app, "merged");
        let reviewed = |repo: &Path, name: &str, uncommitted: bool| {
            let worktree = fixture.worktree(repo, name);
            commit(&worktree, &format!("{name}.txt"));
            if uncommitted {
                std::fs::write(worktree.join("draft.txt"), "unsaved\n").expect("a draft");
            }
            age_worktree(&worktree);
            worktree
        };
        let one = reviewed(&app, "one", true);
        let other = reviewed(&lib, "other", true);
        let second = reviewed(&app, "second", false);
        let third = reviewed(&app, "third", false);
        Self {
            fixture,
            merged,
            one,
            second,
            third,
            other,
        }
    }

    /// Starts `balai clean` on an 80x24 pty and waits for the merged question.
    fn open(&self) -> Session {
        let pty = Pty::open();
        let mut command = self.fixture.command(&["clean"]);
        command
            .env("TERM", "xterm-256color")
            .env_remove("NO_COLOR")
            .env_remove("CLICOLOR")
            .env_remove("CLICOLOR_FORCE")
            .env_remove("LC_ALL")
            .env_remove("LC_CTYPE")
            .env(UTF8.0, UTF8.1)
            .stdin(pty.stdio())
            .stdout(pty.stdio())
            .stderr(pty.stdio());
        let session = pty.spawn(command);
        session.wait_for_frame(QUIT_HINT);
        session
    }
}

#[test]
fn delete_the_rest_deletes_every_review_of_the_repository_after_one_question() {
    let repository = Repository::new();
    let mut session = repository.open();
    session.press("y");

    assert_snapshot("plan-view-10-delete-the-rest.txt", &frame(&session));
    session.press("r");
    assert_snapshot("plan-view-11-delete-the-rest-asks.txt", &frame(&session));
    session.press(ESCAPE);
    let declined = frame(&session);
    assert!(
        declined.contains("? What should happen to this worktree?"),
        "{declined}"
    );
    session.press("r");
    session.press("y");
    assert_snapshot("plan-view-12-delete-the-rest-skips.txt", &frame(&session));
    session.press(BACKSPACE);
    let back = frame(&session);
    assert!(back.contains("Worktree 1 of 4  app one"), "{back}");
    assert!(back.contains("question 2 of 5"), "{back}");
    assert!(
        back.contains("➤ r  Delete it and the other 2 in app..."),
        "{back}"
    );
    session.press("r");
    session.press("y");
    let ended = ending_with(session, "k");

    assert_eq!(ended.status.code(), Some(0), "{}", scrollback(&ended));
    assert!(!repository.merged.exists());
    assert!(!repository.one.exists());
    assert!(!repository.second.exists());
    assert!(!repository.third.exists());
    assert!(repository.other.exists());
}

#[test]
fn delete_the_rest_leaves_out_a_review_whose_checkout_changed_and_asks_about_it() {
    let repository = Repository::new();
    let mut session = repository.open();
    commit(&repository.third, "late.txt");
    session.press("y");

    let choices = frame(&session);
    assert!(
        choices.contains("r  Delete it and the other 1 in app..."),
        "{choices}"
    );
    session.press("r");
    let asked = frame(&session);
    assert!(asked.contains("? Delete these 2 worktrees?"), "{asked}");
    assert!(!asked.contains("worktrees/third"), "{asked}");
    session.press("y");
    session.press("k");
    let third = frame(&session);
    assert!(third.contains("Worktree 4 of 4  app third"), "{third}");
    let ended = ending_with(session, "k");

    assert_eq!(ended.status.code(), Some(0), "{}", scrollback(&ended));
    assert!(!repository.second.exists());
    assert!(repository.third.exists());
}

#[test]
fn delete_the_rest_leaves_out_a_review_whose_checkout_changed_after_its_choice_showed() {
    let repository = Repository::new();
    let mut session = repository.open();
    session.press("y");
    let choices = frame(&session);
    assert!(
        choices.contains("r  Delete it and the other 2 in app..."),
        "{choices}"
    );
    commit(&repository.third, "late.txt");

    session.press("r");
    let asked = frame(&session);
    assert!(asked.contains("? Delete these 2 worktrees?"), "{asked}");
    assert!(!asked.contains("worktrees/third"), "{asked}");
    session.press("y");
    session.press("k");
    let third = frame(&session);
    assert!(third.contains("Worktree 4 of 4  app third"), "{third}");
    ending_with(session, "q");
}

#[test]
fn delete_the_rest_keeps_a_worktree_whose_files_changed_after_the_question() {
    let repository = Repository::new();
    let mut session = repository.open();
    session.press("y");
    session.press("r");
    session.press("y");
    std::fs::write(repository.second.join("late.txt"), "late\n").expect("an edit after yes");
    let ended = ending_with(session, "k");

    assert_eq!(ended.status.code(), Some(1), "{}", scrollback(&ended));
    assert!(
        scrollback(&ended).contains("✗ app second: git failed"),
        "{}",
        scrollback(&ended)
    );
    assert!(repository.second.exists());
    assert!(!repository.one.exists());
    assert!(!repository.third.exists());
}

#[test]
fn delete_the_rest_shows_only_while_a_later_review_of_the_repository_is_unanswered() {
    let repository = Repository::new();
    let mut session = repository.open();
    session.press("y");
    session.press("k");

    let other = frame(&session);
    assert!(other.contains("Worktree 2 of 4  lib other"), "{other}");
    assert!(!other.contains("Delete it and the other"), "{other}");
    session.press("k");
    let second = frame(&session);
    assert!(
        second.contains("r  Delete it and the other 1 in app..."),
        "{second}"
    );
    session.press("k");
    let third = frame(&session);
    assert!(third.contains("Worktree 4 of 4  app third"), "{third}");
    assert!(!third.contains("Delete it and the other"), "{third}");
    ending_with(session, "q");
}

#[test]
fn q_leaves_the_view_removes_nothing_and_exits_0() {
    let plan = Plan::new();
    let mut session = plan.open(&[]);
    session.press("y");

    let ended = ending_with(session, "q");

    assert_eq!(ended.status.code(), Some(0));
    assert_eq!(scrollback(&ended), "\nNothing removed.\n");
    assert!(!ended.screen.alternate);
    assert!(ended.screen.cursor_visible);
    assert!(plan.merged.exists());
    assert!(!plan.fixture.run_record().exists());
}

#[test]
fn ctrl_c_leaves_the_view_removes_nothing_and_exits_130() {
    let plan = Plan::new();
    let mut session = plan.open(&[]);
    session.press("y");

    let ended = ending_with(session, CTRL_C);

    assert_eq!(ended.status.code(), Some(130));
    assert_eq!(scrollback(&ended), "\nNothing removed.\nStopped.\n");
    assert!(plan.merged.exists());
    assert!(!plan.fixture.run_record().exists());
}

#[test]
fn esc_chooses_no_and_keep_it() {
    let plan = Plan::new();
    let mut session = plan.open(&[]);

    session.press(ESCAPE);
    session.press(ESCAPE);
    let ended = ending_with(session, ESCAPE);

    assert_eq!(ended.status.code(), Some(0));
    assert!(plan.merged.exists());
    assert!(plan.review.exists());
    assert!(plan.path.exists());
}

#[test]
fn a_letter_answers_at_once_and_backspace_returns_with_it_selected() {
    let plan = Plan::new();
    let mut session = plan.open(&[]);

    session.press("y");
    let review = frame(&session);
    session.press("d");
    let confirm = frame(&session);
    session.press(BACKSPACE);
    let back = frame(&session);
    session.press("k");
    let ended = ending_with(session, "n");

    assert!(review.contains("Worktree 1 of 1"), "{review}");
    assert!(confirm.contains("Delete this worktree?"), "{confirm}");
    assert!(back.contains("➤ d  Delete the worktree..."), "{back}");
    assert_eq!(ended.status.code(), Some(0), "{}", scrollback(&ended));
    assert!(!plan.merged.exists());
    assert!(plan.review.exists());
    assert!(plan.path.exists());
}

#[test]
fn a_heading_with_its_details_on_the_next_line_folds_with_its_size() {
    let plan = Plan::new();
    let repo = plan.fixture.projects().join("app");
    let gone = plan.fixture.idle_worktree(&repo, "gone");
    std::fs::remove_dir_all(&gone).expect("remove the worktree folder");
    let mut session = plan.open(&[]);
    let first = frame(&session);

    session.press("y");
    session.press(ESCAPE);
    let folded = frame(&session);

    assert!(
        first.contains("\n  ➤ Remove 1 merged\n    <size> · and its branch"),
        "{first}"
    );
    assert!(
        folded.contains("\n  ✓ Will remove 1 merged  <size>\n"),
        "{folded}"
    );
    ending_with(session, "q");
}

const TOO_SMALL: &str = "Make the window at least 80x9 (now 80x6).  Q Quit";

#[test]
fn a_resize_repaints_the_view_and_does_not_stop_the_run() {
    let plan = Plan::new();
    let mut session = plan.open(&[]);
    session.press("y");
    let before = frame(&session);

    session.set_size(80, 30);
    session.wait_for_frame(QUIT_HINT);
    let taller = frame(&session);
    session.set_size(80, 24);
    session.wait_for_frame(QUIT_HINT);

    assert_eq!(frame(&session), before);
    assert!(taller.lines().count() == 30, "{taller}");
    assert!(taller.contains("Worktree 1 of 1"), "{taller}");
    let ended = ending_with(session, "q");
    assert_eq!(ended.status.code(), Some(0));
}

#[test]
fn too_short_for_the_view_the_too_small_line_shows_and_growing_brings_the_view_back_where_it_was() {
    let plan = Plan::new();
    let mut session = plan.open(&[]);
    session.press("y");
    let before = frame(&session);

    session.set_size(80, 6);
    session.wait_for_frame(TOO_SMALL);
    assert_eq!(session.screen().lines(), [TOO_SMALL]);
    for key in [ENTER, ESCAPE, "d", BACKSPACE, DOWN, RIGHT, LEFT] {
        session.press(key);
    }
    session.set_size(80, 24);
    session.wait_for_frame(QUIT_HINT);

    assert_eq!(frame(&session), before);
    let ended = ending_with(session, "q");
    assert_eq!(ended.status.code(), Some(0));
    assert!(plan.merged.exists());
}

#[test]
fn at_40_columns_the_view_wraps_the_plan_header_and_hint_to_the_width() {
    let plan = Plan::new();
    let mut session = plan.open(&[]);

    session.set_columns(40);
    session.wait_for_frame(QUIT_HINT);

    assert_snapshot("plan-view-01-merged-40-columns.txt", &frame(&session));
    ending_with(session, "q");
}

#[test]
fn narrowing_the_view_wraps_the_review_card_again_and_widening_brings_it_back() {
    let plan = Plan::new();
    let mut session = plan.open(&[]);
    session.press("y");
    let before = frame(&session);

    session.set_columns(50);
    session.wait_for_frame(QUIT_HINT);
    let narrow = frame(&session);
    session.set_columns(80);
    session.wait_for_frame(QUIT_HINT);

    assert_eq!(frame(&session), before);
    assert!(narrow.starts_with("Worktree 1 of 1  app work"), "{narrow}");
    assert!(narrow.contains("Why it's here"), "{narrow}");
    ending_with(session, "q");
}

#[test]
fn a_shorter_terminal_never_hides_the_question_its_choices_answer() {
    let plan = Plan::new();
    let mut session = plan.open(&[]);
    session.set_columns(40);
    session.wait_for_frame(QUIT_HINT);

    for rows in [11, 10] {
        session.set_size(40, rows);
        session.wait_for_frame(QUIT_HINT);
        let shown = frame(&session);

        if shown.contains("y  Yes") {
            assert!(
                shown.contains("? Remove 1 merged worktree (<size>) and\n  delete its branch?\n"),
                "{shown}"
            );
        }
    }
    assert!(
        frame(&session).starts_with("Need 40x11 (now 40x10)"),
        "{}",
        frame(&session)
    );
    ending_with(session, "q");
}

#[test]
fn narrower_than_40_columns_the_short_line_names_the_rows_the_view_needs_at_40() {
    let plan = Plan::new();
    let mut session = plan.open(&[]);

    session.set_columns(36);
    session.wait_for_frame("Need 40x11 (now 36x24).  Q Quit");

    ending_with(session, "q");
}

#[test]
fn on_the_too_small_line_q_and_ctrl_c_keep_their_plan_view_meaning() {
    for (quit, code, said) in [
        ("q", 0, "\nNothing removed.\n"),
        (CTRL_C, 130, "\nNothing removed.\nStopped.\n"),
    ] {
        let plan = Plan::new();
        let mut session = plan.open(&[]);
        session.press("y");
        session.set_size(80, 6);
        session.wait_for_frame(TOO_SMALL);

        let ended = ending_with(session, quit);

        assert_eq!(ended.status.code(), Some(code), "{quit:?}");
        assert_eq!(scrollback(&ended), said, "{quit:?}");
        assert!(!ended.screen.alternate, "{quit:?}");
        assert!(plan.merged.exists(), "{quit:?}");
        assert!(!plan.fixture.run_record().exists(), "{quit:?}");
    }
}

#[test]
fn sigterm_and_sighup_leave_the_alternate_screen_and_restore_the_terminal() {
    use rustix::process::Signal;
    use rustix::termios::LocalModes;
    use std::os::unix::process::ExitStatusExt;

    for signal in [Signal::TERM, Signal::HUP] {
        let plan = Plan::new();
        let pty = Pty::open();
        let saved = pty.modes();
        let command = plan.clean_on(&pty, &[]);
        let session = pty.spawn(command);
        session.wait_for_frame(QUIT_HINT);
        session.signal(signal);
        let ended = session.finish();

        assert_eq!(ended.status.signal(), Some(signal.as_raw()), "{signal:?}");
        assert!(!ended.screen.alternate, "{signal:?}");
        assert!(ended.screen.cursor_visible, "{signal:?}");
        assert_eq!(ended.modes.local_modes, saved.local_modes, "{signal:?}");
        assert!(
            ended
                .modes
                .local_modes
                .contains(LocalModes::ICANON | LocalModes::ISIG)
        );
        assert!(plan.merged.exists(), "{signal:?}");
        assert!(!plan.fixture.run_record().exists(), "{signal:?}");
    }
}

const PAGE_UP: &str = "\x1b[5~";
const PAGE_DOWN: &str = "\x1b[6~";
const HOME: &str = "\x1b[H";
const END: &str = "\x1b[F";

/// The rules above and below the body, without their dashes.
fn rules(session: &Session) -> (String, String) {
    let lines = session.screen().lines();
    let counts: Vec<String> = lines
        .iter()
        .filter(|line| line.starts_with("────"))
        .map(|line| line.trim_start_matches('─').trim().to_owned())
        .collect();
    (counts[0].clone(), counts[1].clone())
}

fn rules_of(above: &str, below: &str) -> (String, String) {
    (above.to_owned(), below.to_owned())
}

#[test]
fn a_long_plan_scrolls_by_page_and_counts_the_lines_out_of_sight() {
    let plan = Plan::new();
    for n in 0..30 {
        plan.fixture
            .home_file(&format!(".codex/.tmp/git-{n:02}/HEAD"), FIFTEEN_DAYS);
    }
    let mut session = plan.open(&[]);
    session.press("y");
    session.press("k");
    session.press("v");
    session.press(HOME);
    assert_eq!(rules(&session), rules_of("", "↓ 21 more"));

    session.press(RIGHT);
    assert_eq!(rules(&session), rules_of("↑ 17 more", "↓ 4 more"));
    session.press(PAGE_DOWN);
    assert_eq!(rules(&session), rules_of("↑ 21 more", ""));
    session.press(LEFT);
    assert_eq!(rules(&session), rules_of("↑ 4 more", "↓ 17 more"));
    session.press(PAGE_UP);
    assert_eq!(rules(&session), rules_of("", "↓ 21 more"));
    session.press(END);
    assert_eq!(rules(&session), rules_of("↑ 21 more", ""));
    session.press(HOME);
    assert_eq!(rules(&session), rules_of("", "↓ 21 more"));
    session.press(END);
    let ended = ending_with(session, "q");

    assert_eq!(ended.status.code(), Some(0));
}

#[test]
fn the_folded_lines_stay_in_sight_above_a_section_that_fits() {
    let plan = Plan::new();
    let repo = plan.fixture.projects().join("app");
    trash_entry(&repo, "gone-1733000000", FIFTEEN_DAYS);
    for n in 0..30 {
        plan.fixture
            .home_file(&format!(".codex/.tmp/git-{n:02}/HEAD"), FIFTEEN_DAYS);
    }
    let mut session = plan.open(&[]);
    session.press("y");
    session.press("k");
    session.press("v");
    let asked = frame(&session);

    let body: Vec<&str> = asked.lines().skip(2).take(8).collect();
    assert_eq!(
        body,
        [
            "",
            "Worktrees  2 in 1 repository",
            "  ✓ Will remove 1 merged  <size>",
            "  ✓ Decided on 1: deleting 0, keeping 1",
            "",
            "Worktrunk trash",
            "  ➤ Remove 1  <size>",
            body[7],
        ],
        "{asked}"
    );
    assert_eq!(rules(&session).0, "", "{asked}");
    ending_with(session, "q");
}

#[test]
fn a_section_too_long_to_fit_starts_the_body_at_its_heading_with_the_folded_lines_out_of_sight() {
    let plan = Plan::new();
    for n in 0..30 {
        plan.fixture
            .home_file(&format!(".codex/.tmp/git-{n:02}/HEAD"), FIFTEEN_DAYS);
    }
    let mut session = plan.open(&[]);
    session.press("y");
    session.press("k");
    session.press("v");
    let asked = frame(&session);

    assert_eq!(
        rules(&session),
        rules_of("↑ 4 more", "↓ 17 more"),
        "{asked}"
    );
    assert_eq!(
        asked.lines().skip(2).take(3).collect::<Vec<_>>(),
        ["", "Codex temporary checkouts", "  ➤ Remove 31  <size>"],
        "{asked}"
    );
    ending_with(session, "q");
}

/// Answers No to the merged question and Esc to the review, and returns the frame balai drew for
/// the codex-tmp question, as written.
fn drawn_after_answers(env: &[(&str, &str)]) -> String {
    let plan = Plan::new();
    let mut session = plan.open(env);
    session.press("n");
    let before = session.written();
    session.press_until(ESCAPE, "Q Quit\x1b[0m");
    let drawn = session.output_since(before);
    ending_with(session, "q");
    drawn
}

#[test]
fn colour_marks_the_asked_section_and_the_folded_lines() {
    let drawn = drawn_after_answers(&[]);

    for coloured in [
        "\x1b[1mClean\x1b[0m  ",
        "\x1b[90m────",
        "\x1b[1mWorktrees\x1b[0m  \x1b[2m2 in 1 repository\x1b[0m",
        "  \x1b[2m· Will keep 1 merged\x1b[0m",
        "  \x1b[32m✓ Decided on 1: deleting 0, keeping 1\x1b[0m",
        "  \x1b[1m\x1b[36m➤\x1b[0m Remove 1  \x1b[2m",
        "\x1b[36m➤ n  No\x1b[0m",
        "\x1b[90m↑↓  |  Enter  |  V Details  |  ←→ Scroll  |  ⌫ Back  |  Q Quit\x1b[0m",
    ] {
        assert!(drawn.contains(coloured), "{coloured:?} in {drawn:?}");
    }
}

#[test]
fn without_colour_the_view_writes_no_colour_codes() {
    let plan = Plan::new();
    let mut session = plan.open(&[("NO_COLOR", "1")]);
    session.press("n");
    session.press(ESCAPE);
    let ended = ending_with(session, "q");
    let sequences: Vec<&str> = ended
        .output
        .split("\x1b[")
        .skip(1)
        .map(|rest| {
            let end = rest
                .find(|c: char| c.is_ascii_alphabetic())
                .expect("a final letter");
            &rest[..=end]
        })
        .collect();
    let allowed = ["H", "J", "K", "?1049h", "?1049l", "?25l", "?25h"];
    for sequence in &sequences {
        assert!(
            allowed.contains(sequence),
            "{sequence:?} in {:?}",
            ended.output
        );
    }
    assert!(sequences.contains(&"?1049h"));
}

/// A worktree whose repository can't fetch, and a Codex temporary checkout in a folder balai can't write.
fn failing() -> (Fixture, PathBuf) {
    let fixture = Fixture::new();
    let (_, repo) = fixture.cloned_repo("app", "main");
    fixture.idle_worktree(&repo, "feature");
    let missing = fixture.root.join("missing");
    run(git(&repo, &["remote", "set-url", "origin"]).arg(&missing));
    let path = fixture.home_file(".codex/.tmp/git-old/HEAD", FIFTEEN_DAYS);
    let parent = path
        .parent()
        .and_then(Path::parent)
        .expect("the .tmp folder");
    std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o555)).expect("chmod");
    (fixture, path)
}

fn failing_plan() -> Plan {
    let (fixture, path) = failing();
    Plan {
        fixture,
        merged: PathBuf::new(),
        review: PathBuf::new(),
        path,
    }
}

#[test]
fn a_body_line_wider_than_80_columns_wraps_inside_the_frame() {
    let plan = failing_plan();
    let mut session = plan.open(&[]);

    session.press(ESCAPE);
    let lines = session.screen().lines();

    assert!(lines[0].starts_with("Clean "), "{lines:#?}");
    assert!(lines[23].ends_with("Q Quit"), "{lines:#?}");
    let wrapped = lines
        .iter()
        .position(|line| line.starts_with("    fatal: '"));
    let wrapped = wrapped.expect("the fetch's message");
    assert_eq!(lines[wrapped].chars().count(), 80, "{lines:#?}");
    assert!(lines[wrapped + 1].ends_with("does not appear to be a git repository"));
    let ended = ending_with(session, "q");
    assert!(
        !scrollback(&ended).contains("Clean "),
        "{}",
        scrollback(&ended)
    );
}

#[test]
fn q_after_a_failed_plan_step_prints_the_failed_section_then_nothing_removed_and_exits_1() {
    let plan = failing_plan();
    let session = plan.open(&[]);

    let ended = ending_with(session, "q");

    let printed = scrollback(&ended);
    assert_eq!(ended.status.code(), Some(1), "{printed}");
    assert!(
        printed
            .starts_with("\nWorktrees  1 in 1 repository\n  ✗ app: can't fetch main from origin\n"),
        "{printed}"
    );
    assert!(
        printed.ends_with("run balai again\n\nNothing removed.\n"),
        "{printed}"
    );
}

#[test]
fn the_summary_lists_the_plans_failed_steps_before_the_removals() {
    let fixture = Fixture::new();
    let path = fixture.home_file(".t3/userdata/logs/old.log", FIFTEEN_DAYS);
    let logs = path.parent().expect("the logs folder").to_owned();
    let locked = logs.join("locked");
    std::fs::create_dir(&locked).expect("make the folder");
    let mode = |path: &Path, mode| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
    };
    mode(&locked, 0o000);
    mode(&logs, 0o555);
    let plan = Plan {
        fixture,
        merged: PathBuf::new(),
        review: PathBuf::new(),
        path,
    };
    let session = plan.open(&[]);

    let ended = ending_with(session, "y");
    mode(&logs, 0o755);
    mode(&locked, 0o755);

    let printed = scrollback(&ended);
    assert_eq!(ended.status.code(), Some(1), "{printed}");
    let failed: Vec<&str> = printed
        .lines()
        .skip_while(|line| *line != "T3 Code logs")
        .filter(|line| line.starts_with("  ✗ "))
        .collect();
    assert_eq!(
        failed,
        [
            "  ✗ ~/.t3/userdata/logs/locked: can't read the folder: Permission denied (os err",
            "  ✗ ~/.t3/userdata/logs/old.log: can't remove the entry: Permission denied (os e",
        ],
        "{printed}"
    );
}

/// The rows removal leaves after the plan view, below the planning rows, each size written as
/// `<size>`.
fn removal_rows(ended: &Ended) -> String {
    let before_the_view = ended
        .output
        .split(ALTERNATE_SCREEN)
        .next()
        .unwrap_or_default();
    let planning_rows = before_the_view.matches("\r\n").count();
    let rows: Vec<String> = ended
        .screen
        .lines()
        .into_iter()
        .skip(planning_rows)
        .take_while(|line| line.starts_with(['✓', '◎', '✗', '+', '-', 'x']))
        .collect();
    normalized(&(rows.join("\n") + "\n"))
}

#[test]
fn removal_leaves_a_finished_row_and_a_failed_row_after_the_plan_view() {
    for (snapshot, locale) in [
        ("removal-rows.txt", UTF8),
        ("removal-rows.ascii.txt", ASCII),
    ] {
        let fixture = Fixture::new();
        let (_, repo) = fixture.cloned_repo("app", "main");
        let merged = fixture.idle_worktree(&repo, "merged");
        let path = fixture.home_file(".codex/.tmp/git-old/HEAD", FIFTEEN_DAYS);
        let tmp = path
            .parent()
            .and_then(Path::parent)
            .expect("the .tmp folder")
            .to_owned();
        let mode = |mode| {
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode)).expect("chmod");
        };
        mode(0o555);
        let plan = Plan {
            fixture,
            merged,
            review: PathBuf::new(),
            path,
        };
        let mut session = plan.open(&[locale]);
        session.press("y");

        let ended = ending_with(session, "y");
        mode(0o755);

        assert_eq!(ended.status.code(), Some(1), "{:?}", ended.output);
        assert!(!plan.merged.exists());
        assert_snapshot(snapshot, &removal_rows(&ended));
        assert!(
            !ended
                .screen
                .lines()
                .iter()
                .any(|line| line.contains("removed  app")),
            "{}",
            ended.screen.lines().join("\n")
        );
    }
}

#[test]
fn a_plan_with_nothing_to_ask_prints_as_plain_text_and_exits_0() {
    let fixture = Fixture::new();
    let (_, repo) = fixture.cloned_repo("app", "main");
    fixture.worktree(&repo, "fresh");
    let pty = Pty::open();
    let plan = Plan {
        fixture,
        merged: PathBuf::new(),
        review: PathBuf::new(),
        path: PathBuf::new(),
    };
    let command = plan.clean_on(&pty, &[]);
    let ended = pty.spawn(command).finish();

    let printed = scrollback(&ended);
    assert_eq!(ended.status.code(), Some(0), "{printed}");
    assert!(!ended.output.contains("\x1b[?1049h"), "{printed}");
    assert!(printed.contains("Clean"), "{printed}");
    let record = plan.fixture.read_run_record();
    assert_eq!(record["run"].as_str(), Some("interactive"), "{record}");
}

#[test]
fn keys_typed_before_the_view_opens_answer_nothing() {
    let plan = Plan::new();
    let pty = Pty::open();
    let command = plan.clean_on(&pty, &[]);
    let mut session = pty.spawn(command);

    session.send("y\r");
    session.wait_for_frame(QUIT_HINT);
    let asked = frame(&session);
    let ended = ending_with(session, "q");

    assert!(asked.contains("➤ n  No"), "{asked}");
    assert!(asked.contains("question 1 of 3"), "{asked}");
    assert_eq!(ended.status.code(), Some(0));
    assert!(plan.merged.exists());
}

#[test]
fn backspace_at_the_first_question_keeps_the_choice_and_the_section() {
    let plan = Plan::new();
    let mut session = plan.open(&[]);
    session.press(UP);
    let asked = frame(&session);

    session.press(BACKSPACE);

    assert_eq!(frame(&session), asked);
    session.press(ENTER);
    let review = frame(&session);
    assert!(review.contains("Worktree 1 of 1"), "{review}");
    ending_with(session, "q");
}

/// A plan of one question, opened without a merged worktree or a path to remove.
fn only(fixture: Fixture) -> Plan {
    Plan {
        fixture,
        merged: PathBuf::new(),
        review: PathBuf::new(),
        path: PathBuf::new(),
    }
}

#[test]
fn a_review_of_a_long_branch_keeps_the_header_on_one_line() {
    let fixture = Fixture::new();
    let (_, repo) = fixture.cloned_repo("app", "main");
    let review = fixture.worktree(&repo, &format!("feature-{}", "long-name-".repeat(8)));
    commit(&review, "work.txt");
    age_worktree(&review);
    let session = only(fixture).open(&[]);

    let screen = session.screen();
    let lines = screen.lines();

    assert!(lines[0].starts_with("Worktree 1 of 1"), "{lines:#?}");
    assert!(
        lines[0].trim_end().ends_with("question 1 of 1"),
        "{lines:#?}"
    );
    assert!(lines[1].starts_with('─'), "{lines:#?}");
    ending_with(session, "q");
}

#[test]
fn a_command_question_with_a_word_wider_than_the_view_keeps_the_header_in_sight() {
    let fixture = Fixture::new();
    fixture.write_script("tool", "");
    let long_path = format!("/tmp/{}", "very-long-folder-name/".repeat(5));
    fixture.write_config(&format!(
        "scan_folders = [{:?}]\n\n[targets.tool-clean]\ncommand = [\"tool\", {long_path:?}]\n\
         requires = \"tool\"\n",
        fixture.projects()
    ));
    let session = only(fixture).open(&[]);

    let screen = session.screen();
    let lines = screen.lines();

    assert!(lines[0].starts_with("Clean"), "{lines:#?}");
    assert!(lines[lines.len() - 1].contains(QUIT_HINT), "{lines:#?}");
    ending_with(session, "q");
}

#[test]
fn q_after_a_review_card_failed_to_read_prints_why_and_exits_1() {
    let plan = Plan::new();
    let mut session = plan.open(&[]);
    let head = run(&mut git(&plan.review, &["rev-parse", "--git-path", "HEAD"]));
    std::fs::write(plan.review.join(head.trim()), "not a ref\n").expect("break HEAD");
    session.press(ESCAPE);

    let ended = ending_with(session, "q");

    let printed = scrollback(&ended);
    assert_eq!(ended.status.code(), Some(1), "{printed}");
    assert!(
        printed.starts_with("\nWorktrees  2 in 1 repository\n  ✗ "),
        "{printed}"
    );
    assert!(printed.contains("work"), "{printed}");
    assert!(printed.ends_with("\nNothing removed.\n"), "{printed}");
}

#[test]
fn a_review_whose_card_failed_to_read_is_a_failed_step_not_a_kept_review() {
    let plan = Plan::new();
    let mut session = plan.open(&[]);
    let head = run(&mut git(&plan.review, &["rev-parse", "--git-path", "HEAD"]));
    std::fs::write(plan.review.join(head.trim()), "not a ref\n").expect("break HEAD");
    session.press(ESCAPE);

    let ended = ending_with(session, ESCAPE);

    assert_eq!(ended.status.code(), Some(1), "{}", scrollback(&ended));
    let record = plan.fixture.read_run_record();
    assert_eq!(record["reviews"].as_array(), Some(&vec![]), "{record}");
    let failed_steps = record["failed_steps"].as_array().expect("failed steps");
    assert!(
        failed_steps
            .iter()
            .any(|step| step.as_str().is_some_and(|step| step.contains("work"))),
        "{record}"
    );
}

#[test]
fn a_command_question_taller_than_the_terminal_scrolls_and_keeps_its_choices_in_sight() {
    let fixture = Fixture::new();
    fixture.write_script("tool", "");
    let arguments: Vec<String> = (0..24)
        .map(|n| {
            format!(
                "/tmp/caches/tool/argument-{n:02}/{}",
                "cache-file-".repeat(4)
            )
        })
        .collect();
    fixture.write_config(&format!(
        "scan_folders = [{:?}]\n\n[targets.tool-clean]\ncommand = [\"tool\", {}]\n\
         requires = \"tool\"\n",
        fixture.projects(),
        arguments
            .iter()
            .map(|argument| format!("{argument:?}"))
            .collect::<Vec<_>>()
            .join(", ")
    ));
    let mut session = only(fixture).open(&[]);

    let mut seen = String::new();
    for key in [HOME, RIGHT, RIGHT, RIGHT] {
        session.press(key);
        let lines = session.screen().lines();
        assert_eq!(lines.len(), 24, "{lines:#?}");
        assert!(lines[0].starts_with("Clean"), "{lines:#?}");
        assert!(lines[23].contains(QUIT_HINT), "{lines:#?}");
        assert!(lines.iter().any(|line| line.contains("Yes")), "{lines:#?}");
        seen.push_str(&lines.join("\n"));
    }

    for n in 0..24 {
        assert!(seen.contains(&format!("argument-{n:02}")), "{n}: {seen}");
    }
    ending_with(session, "q");
}

const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
const SIGINT: i32 = 2;

/// The screen's last row, the footer's live line, without its spinner frame.
fn live_line(session: &Session) -> String {
    let lines = session.screen().lines();
    let last = lines.last().expect("a frame").clone();
    let (frame, line) = last.split_at(last.char_indices().nth(1).map_or(0, |(at, _)| at));
    assert!(frame.chars().all(|c| SPINNER.contains(&c)), "{lines:#?}");
    line.trim_start().to_owned()
}

#[test]
fn the_footer_shows_a_live_line_while_the_next_review_card_is_read_and_ignores_keys() {
    let plan = Plan::new();
    let mut session = plan.open(&[]);
    plan.fixture.trace_git("log", "4");

    session.send("y");
    session.wait_for_frame("Reading worktree, 1 of 1: ~/worktrees/work");
    assert_eq!(
        live_line(&session),
        "Reading worktree, 1 of 1: ~/worktrees/work"
    );
    session.send("d\r");
    session.set_size(60, 24);
    session.wait_for_frame("(2 s)");
    let reading = session.screen().lines();
    assert_eq!(
        live_line(&session),
        "Reading worktree, 1 of 1: ~/worktrees/work (2 s)"
    );
    session.wait_for_frame("? What should happen to this worktree?");

    assert_eq!(reading.len(), 24, "{reading:#?}");
    assert_eq!(reading[1], "─".repeat(60), "{reading:#?}");
    assert!(
        !reading.iter().any(|row| row.contains(QUIT_HINT)),
        "{reading:#?}"
    );
    let card = frame(&session);
    assert!(card.contains("➤ k  Keep it"), "{card}");
    assert!(!card.contains("Delete this worktree?"), "{card}");
    ending_with(session, "q");
}

#[test]
fn ctrl_c_while_reading_what_deleting_loses_ends_git_and_balai_by_sigint() {
    let plan = Plan::new();
    let mut session = plan.open(&[]);
    session.press("y");
    let trace = plan.fixture.trace_git("status", "30");

    session.send("d");
    session.wait_for_frame("Reading what deleting loses: ~/worktrees/work");
    assert_eq!(
        live_line(&session),
        "Reading what deleting loses: ~/worktrees/work"
    );
    let waiting = std::time::Instant::now();
    while !std::fs::read_to_string(&trace).is_ok_and(|trace| trace == "start\n") {
        assert!(
            waiting.elapsed() < Duration::from_secs(20),
            "git status never started"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    session.send(CTRL_C);
    let stopped = std::time::Instant::now();
    let ended = session.finish();

    assert_eq!(
        ended.status.signal(),
        Some(SIGINT),
        "{:?}\n{:?}",
        ended.status,
        ended.output
    );
    assert!(
        ended.exited.duration_since(stopped) < Duration::from_secs(5),
        "{:?}",
        ended.exited.duration_since(stopped)
    );
    assert_eq!(
        std::fs::read_to_string(&trace).expect("the git trace"),
        "start\n",
        "the git call ran to its end"
    );
    assert!(!ended.screen.alternate);
    assert!(ended.screen.cursor_visible);
    assert!(plan.merged.exists());
    assert!(plan.review.exists());
    assert!(!plan.fixture.run_record().exists());
}
