//! `balai clean` on a terminal while its fetches ask for credentials or never answer.

mod fixture;
mod pty;

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use fixture::{Fixture, age_worktree, assert_all_ended, commit, git, run};
use pty::{Pty, Session};
use rustix::termios::LocalModes;

const QUESTION: &str = "What should balai do with this worktree?";
const CTRL_C: &str = "\x03";
const SIGINT: i32 = 2;
const PATIENCE: Duration = Duration::from_secs(20);

/// A clone whose origin is `url`, with an idle worktree one commit ahead of main.
fn repository_with_a_review(fixture: &Fixture, name: &str, url: &str) -> PathBuf {
    let (_, repo) = fixture.cloned_repo(name, "main");
    run(&mut git(&repo, &["remote", "set-url", "origin", url]));
    let worktree = fixture.worktree(&repo, name);
    commit(&worktree, "work.txt");
    age_worktree(&worktree);
    worktree
}

/// An ssh that logs `<pid>`, then runs `body`.
fn ssh(fixture: &Fixture, body: &str) -> PathBuf {
    let log = fixture.root.join("ssh.log");
    fixture.write_script(
        "ssh",
        &format!("echo $$ >> \"{}\"\n{body}\n", log.display()),
    );
    log
}

fn clean_on(fixture: &Fixture, pty: &Pty, deadline: Option<&str>) -> Command {
    let mut command = fixture.command(&["clean"]);
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("TERM", "xterm-256color")
        .env("NO_COLOR", "1")
        .stdin(pty.stdio())
        .stdout(pty.stdio())
        .stderr(pty.stdio());
    if let Some(deadline) = deadline {
        command.env("BALAI_TEST_DEADLINE", deadline);
    }
    command
}

/// Starts `balai clean` on a pty, and returns the session with when it started.
fn start(fixture: &Fixture, deadline: Option<&str>) -> (Session, Instant) {
    let pty = Pty::open();
    let command = clean_on(fixture, &pty, deadline);
    (pty.spawn(command), Instant::now())
}

/// Stops balai at its first question.
fn quit(mut session: Session) -> String {
    session.wait_for_question(QUESTION);
    session.send(CTRL_C);
    session.finish().output
}

/// The plan row above the worktree's folder line.
fn plan_row<'a>(fixture: &Fixture, output: &'a str, worktree: &Path) -> &'a str {
    let folder = format!("      {}", fixture.shown(worktree));
    let lines: Vec<&str> = output.lines().map(str::trim_end).collect();
    lines
        .iter()
        .position(|line| *line == folder)
        .and_then(|index| index.checked_sub(1))
        .map(|index| lines[index])
        .unwrap_or_else(|| panic!("no plan row for {folder:?}:\n{output}"))
}

fn pids(log: &Path) -> Vec<String> {
    fs::read_to_string(log)
        .expect("ssh log")
        .lines()
        .map(str::to_owned)
        .collect()
}

#[test]
fn ssh_prompts_never_reach_the_terminal_and_fail_the_fetch_at_once() {
    for prompt in [
        "Enter passphrase for key '/home/dev/.ssh/id_ed25519': ",
        "Are you sure you want to continue connecting (yes/no/[fingerprint])? ",
    ] {
        let fixture = Fixture::new();
        let worktree = repository_with_a_review(&fixture, "app", "git@github.com:acme/app.git");
        ssh(
            &fixture,
            &format!(
                "printf '%s' \"{prompt}\" > /dev/tty || {{ echo 'Permission denied (publickey).' >&2; exit 255; }}\n\
read answer < /dev/tty\nexit 255"
            ),
        );

        let (session, started) = start(&fixture, None);
        session.wait_for(QUESTION);
        let asked_after = started.elapsed();
        let output = quit(session);

        assert!(!output.contains(prompt.trim()), "{output}");
        assert!(asked_after < Duration::from_secs(5), "{asked_after:?}");
        let review = plan_row(&fixture, &output, &worktree);
        assert!(review.contains("fetch failed"), "{output}");
        assert!(
            output.contains("Permission denied (publickey)."),
            "{output}"
        );
    }
}

#[test]
fn an_https_remote_that_asks_for_a_login_fails_the_fetch_without_a_prompt() {
    let server = TcpListener::bind("127.0.0.1:0").expect("local http server");
    let address = server.local_addr().expect("server address");
    thread::spawn(move || {
        for stream in server.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut request = [0; 4096];
            let _ = stream.read(&mut request);
            let _ = stream.write_all(
                b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"t\"\r\n\
Content-Length: 0\r\nConnection: close\r\n\r\n",
            );
        }
    });
    let fixture = Fixture::new();
    let worktree =
        repository_with_a_review(&fixture, "app", &format!("http://{address}/acme/app.git"));

    let (session, started) = start(&fixture, None);
    session.wait_for(QUESTION);
    let asked_after = started.elapsed();
    let output = quit(session);

    assert_eq!(
        output.matches("Username for").count(),
        output.matches("could not read Username for").count(),
        "{output}"
    );
    assert!(asked_after < Duration::from_secs(5), "{asked_after:?}");
    let review = plan_row(&fixture, &output, &worktree);
    assert!(review.contains("fetch failed"), "{output}");
}

#[test]
fn ctrl_c_during_a_fetch_that_never_answers_ends_balai_and_the_fetch() {
    let fixture = Fixture::new();
    repository_with_a_review(&fixture, "app", "git@github.com:acme/app.git");
    let ssh_log = ssh(&fixture, "exec /bin/sleep 60");
    let pty = Pty::open();
    let modes = pty.modes();
    let command = clean_on(&fixture, &pty, None);

    let mut session = pty.spawn(command);
    let started = Instant::now();
    while fs::read_to_string(&ssh_log).unwrap_or_default().is_empty() {
        assert!(started.elapsed() < PATIENCE, "the fetch didn't start");
        thread::sleep(Duration::from_millis(10));
    }
    thread::sleep(Duration::from_secs(2));
    let pressed = Instant::now();
    session.send(CTRL_C);
    let ended = session.finish();
    let took = pressed.elapsed();

    assert!(took < Duration::from_secs(1), "{took:?}");
    assert_eq!(
        ended.status.signal(),
        Some(SIGINT),
        "{:?}\n{}",
        ended.status,
        ended.output
    );
    // macOS sets PENDIN whenever canonical mode returns, and clears it on the next input.
    let lasting = |modes: LocalModes| modes - LocalModes::PENDIN;
    assert_eq!(lasting(ended.modes.local_modes), lasting(modes.local_modes));
    assert_eq!(ended.modes.input_modes, modes.input_modes);
    assert_eq!(ended.modes.output_modes, modes.output_modes);
    assert_eq!(ended.modes.control_modes, modes.control_modes);
    assert_all_ended(&pids(&ssh_log));
}

#[test]
fn a_host_that_never_answers_costs_one_deadline_for_all_its_repositories() {
    let fixture = Fixture::new();
    for name in ["api", "infra", "webapp"] {
        repository_with_a_review(&fixture, name, &format!("git@github.com:acme/{name}.git"));
    }
    let ssh_log = ssh(&fixture, "exec /bin/sleep 60");

    let (session, started) = start(&fixture, Some("1"));
    session.wait_for(QUESTION);
    let asked_after = started.elapsed();
    let output = quit(session);

    assert!(asked_after < Duration::from_secs(3), "{asked_after:?}");
    assert!(
        output.contains(
            "github.com: git fetch got no answer within 1 s\r\n    \
3 repositories not fetched: api, infra and 1 more"
        ),
        "{output}"
    );
    let (plan, _) = output
        .split_once("\r\nFailed\r\n")
        .unwrap_or_else(|| panic!("no Failed section in:\n{output}"));
    assert_eq!(plan.matches("fetch failed").count(), 3, "{output}");
    let pids = pids(&ssh_log);
    assert_eq!(pids.len(), 1, "{pids:?}");
    assert_all_ended(&pids);
}
