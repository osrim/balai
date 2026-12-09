//! `balai clean` on a terminal while its fetches ask for credentials or never answer.

use std::env;
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::net::TcpListener;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use rustix::fs::{Mode, OFlags};
use rustix::io::Errno;
use rustix::process::{ioctl_tiocsctty, setsid};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{ControlModes, InputModes, LocalModes, OutputModes, tcgetattr};
use tempfile::TempDir;

const QUESTION: &str = "What should balai do with this worktree?";
const CTRL_C: &[u8] = b"\x03";
const SIGINT: i32 = 2;
const PATIENCE: Duration = Duration::from_secs(20);
const TEN_DAYS: Duration = Duration::from_secs(10 * 24 * 60 * 60);

type Modes = (InputModes, OutputModes, ControlModes, LocalModes);

struct Fixture {
    _dir: TempDir,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().canonicalize().expect("canonical temp dir");
        for folder in ["home/.config/balai", "projects", "home/worktrees", "bin"] {
            fs::create_dir_all(root.join(folder)).expect("fixture folder");
        }
        symlink(installed_git(), root.join("bin/git")).expect("git on the test PATH");
        fs::write(
            root.join("home/.config/balai/config.toml"),
            format!(
                "roots = [{:?}]\n\n[worktrees]\nidle_days = 3\n",
                root.join("projects")
            ),
        )
        .expect("config");
        Self { _dir: dir, root }
    }

    /// A clone whose origin is `url`, with an idle worktree one commit ahead of main.
    fn repository_with_a_review(&self, name: &str, url: &str) -> PathBuf {
        let upstream = self.root.join("upstream").join(name);
        fs::create_dir_all(&upstream).expect("upstream folder");
        run(&mut git(&upstream, &["init", "-q", "-b", "main"]));
        commit(&upstream, "README.md");
        let repo = self.root.join("projects").join(name);
        run(git(&self.root, &["clone", "-q"]).arg(&upstream).arg(&repo));
        run(&mut git(&repo, &["remote", "set-url", "origin", url]));
        let worktree = self.root.join("home/worktrees").join(name);
        run(git(&repo, &["worktree", "add", "-q", "-b", name]).arg(&worktree));
        commit(&worktree, "work.txt");
        age_worktree(&worktree);
        worktree
    }

    /// An ssh that logs `<pid>`, then runs `body`.
    fn ssh(&self, body: &str) -> PathBuf {
        let log = self.root.join("ssh.log");
        let path = self.root.join("bin/ssh");
        fs::write(
            &path,
            format!("#!/bin/sh\necho $$ >> \"{}\"\n{body}\n", log.display()),
        )
        .expect("ssh script");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("make executable");
        log
    }

    fn clean(&self, deadline: Option<&str>) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_balai"));
        command
            .arg("clean")
            .env("HOME", self.root.join("home"))
            .env("PATH", self.root.join("bin"))
            .env("GIT_SSH_COMMAND", self.root.join("bin/ssh"))
            .env("GIT_SSH_VARIANT", "simple")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("TERM", "xterm-256color")
            .env_remove("XDG_CONFIG_HOME");
        if let Some(deadline) = deadline {
            command.env("BALAI_TEST_DEADLINE", deadline);
        }
        command
    }
}

/// A command running with a pty as its controlling terminal, read as it writes.
struct Session {
    child: Child,
    controller: File,
    terminal: OwnedFd,
    output: Arc<Mutex<Vec<u8>>>,
    started: Instant,
}

impl Session {
    fn start(mut command: Command) -> Self {
        let controller = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).expect("open a pty");
        grantpt(&controller).expect("grant the pty");
        unlockpt(&controller).expect("unlock the pty");
        let name = ptsname(&controller, Vec::new()).expect("pty name");
        let terminal = rustix::fs::open(
            name.as_c_str(),
            OFlags::RDWR | OFlags::NOCTTY,
            Mode::empty(),
        )
        .expect("open the pty terminal");
        for stream in 0..3 {
            let stdio = Stdio::from(terminal.try_clone().expect("clone the pty terminal"));
            match stream {
                0 => command.stdin(stdio),
                1 => command.stdout(stdio),
                _ => command.stderr(stdio),
            };
        }
        // SAFETY: setsid and the ioctl are async-signal-safe; fd 0 is the pty terminal.
        unsafe {
            command.pre_exec(|| {
                setsid()?;
                ioctl_tiocsctty(BorrowedFd::borrow_raw(0))?;
                Ok(())
            });
        }
        let started = Instant::now();
        let child = command.spawn().expect("balai starts");
        let controller = File::from(controller);
        let output = Arc::default();
        {
            let mut controller = controller.try_clone().expect("clone the pty controller");
            let output = Arc::clone(&output);
            thread::spawn(move || read_all(&mut controller, &output));
        }
        Self {
            child,
            controller,
            terminal,
            output,
            started,
        }
    }

    fn output(&self) -> String {
        String::from_utf8_lossy(&self.output.lock().expect("pty output")).into_owned()
    }

    fn wait_for(&self, text: &str) -> Duration {
        while !self.output().contains(text) {
            assert!(
                self.started.elapsed() < PATIENCE,
                "waited for {text:?}:\n{}",
                self.output()
            );
            thread::sleep(Duration::from_millis(10));
        }
        self.started.elapsed()
    }

    fn modes(&self) -> Modes {
        let modes = tcgetattr(&self.terminal).expect("read the terminal modes");
        (
            modes.input_modes,
            modes.output_modes,
            modes.control_modes,
            modes.local_modes,
        )
    }

    fn press(&mut self, keys: &[u8]) {
        self.controller.write_all(keys).expect("type into the pty");
    }

    /// Waits for the exit, and returns it with how long it took.
    fn finish(mut self) -> (ExitStatus, Duration, String) {
        let from = Instant::now();
        let status = loop {
            if let Some(status) = self.child.try_wait().expect("check balai") {
                break status;
            }
            if from.elapsed() > PATIENCE {
                self.child.kill().expect("stop balai");
                panic!("balai did not exit:\n{}", self.output());
            }
            thread::sleep(Duration::from_millis(5));
        };
        (status, from.elapsed(), self.output())
    }

    /// Stops balai at its first question.
    fn quit(mut self) -> String {
        self.wait_for(QUESTION);
        self.press(CTRL_C);
        self.finish().2
    }
}

#[test]
fn ssh_prompts_never_reach_the_terminal_and_fail_the_fetch_at_once() {
    for prompt in [
        "Enter passphrase for key '/home/dev/.ssh/id_ed25519': ",
        "Are you sure you want to continue connecting (yes/no/[fingerprint])? ",
    ] {
        let fixture = Fixture::new();
        let worktree = fixture.repository_with_a_review("app", "git@github.com:acme/app.git");
        fixture.ssh(&format!(
            "printf '%s' \"{prompt}\" > /dev/tty || {{ echo 'Permission denied (publickey).' >&2; exit 255; }}\n\
read answer < /dev/tty\nexit 255"
        ));

        let session = Session::start(fixture.clean(None));
        let asked_after = session.wait_for(QUESTION);
        let output = session.quit();

        assert!(!output.contains(prompt.trim()), "{output}");
        assert!(asked_after < Duration::from_secs(5), "{asked_after:?}");
        let review = output
            .lines()
            .find(|line| line.contains(&worktree.display().to_string()))
            .unwrap_or_else(|| panic!("no review line:\n{output}"));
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
        fixture.repository_with_a_review("app", &format!("http://{address}/acme/app.git"));

    let session = Session::start(fixture.clean(None));
    let asked_after = session.wait_for(QUESTION);
    let output = session.quit();

    assert_eq!(
        output.matches("Username for").count(),
        output.matches("could not read Username for").count(),
        "{output}"
    );
    assert!(asked_after < Duration::from_secs(5), "{asked_after:?}");
    let review = output
        .lines()
        .find(|line| line.contains(&worktree.display().to_string()))
        .unwrap_or_else(|| panic!("no review line:\n{output}"));
    assert!(review.contains("fetch failed"), "{output}");
}

#[test]
fn ctrl_c_during_a_fetch_that_never_answers_ends_balai_and_the_fetch() {
    let fixture = Fixture::new();
    fixture.repository_with_a_review("app", "git@github.com:acme/app.git");
    let ssh_log = fixture.ssh("exec /bin/sleep 60");

    let mut session = Session::start(fixture.clean(None));
    let modes_before = session.modes();
    while fs::read_to_string(&ssh_log).unwrap_or_default().is_empty() {
        assert!(
            session.started.elapsed() < PATIENCE,
            "the fetch didn't start"
        );
        thread::sleep(Duration::from_millis(10));
    }
    thread::sleep(Duration::from_secs(2));
    session.press(CTRL_C);
    let modes_after = session.modes();
    let (status, took, output) = session.finish();

    assert!(took < Duration::from_secs(1), "{took:?}");
    assert_eq!(status.signal(), Some(SIGINT), "{status:?}\n{output}");
    assert_eq!(modes_before, modes_after);
    let pids: Vec<String> = fs::read_to_string(&ssh_log)
        .expect("ssh log")
        .lines()
        .map(str::to_owned)
        .collect();
    assert_all_ended(&pids);
}

#[test]
fn a_host_that_never_answers_costs_one_deadline_for_all_its_repositories() {
    let fixture = Fixture::new();
    for name in ["api", "infra", "webapp"] {
        fixture.repository_with_a_review(name, &format!("git@github.com:acme/{name}.git"));
    }
    let ssh_log = fixture.ssh("exec /bin/sleep 60");

    let session = Session::start(fixture.clean(Some("1")));
    let asked_after = session.wait_for(QUESTION);
    let output = session.quit();

    assert!(asked_after < Duration::from_secs(3), "{asked_after:?}");
    assert!(
        output.contains(
            "github.com: git fetch got no answer within 1 s\r\n    \
3 repositories not fetched: api, infra and 1 more"
        ),
        "{output}"
    );
    let plan = output.split("Failed:").next().unwrap_or_default();
    assert_eq!(plan.matches("fetch failed").count(), 3, "{output}");
    let pids: Vec<String> = fs::read_to_string(&ssh_log)
        .expect("ssh log")
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(pids.len(), 1, "{pids:?}");
    assert_all_ended(&pids);
}

fn assert_all_ended(pids: &[String]) {
    let started = Instant::now();
    let running = || {
        pids.iter()
            .filter(|pid| {
                Command::new("kill")
                    .args(["-0", pid])
                    .stderr(Stdio::null())
                    .status()
                    .expect("kill runs")
                    .success()
            })
            .count()
    };
    while running() > 0 {
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "fixture processes still running: {pids:?}"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

fn read_all(controller: &mut File, output: &Mutex<Vec<u8>>) {
    let mut buffer = [0; 4096];
    loop {
        match controller.read(&mut buffer) {
            Ok(0) => break,
            Ok(length) => output
                .lock()
                .expect("pty output")
                .extend_from_slice(&buffer[..length]),
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) if error.raw_os_error() == Some(Errno::IO.raw_os_error()) => break,
            Err(error) => panic!("read the pty: {error}"),
        }
    }
}

fn installed_git() -> PathBuf {
    env::split_paths(&env::var_os("PATH").expect("PATH is set"))
        .map(|dir| dir.join("git"))
        .find(|path| path.is_file())
        .expect("git is installed")
}

fn git(dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com");
    command
}

fn run(command: &mut Command) {
    let output = command.output().expect("git runs");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn commit(dir: &Path, name: &str) {
    fs::write(dir.join(name), "work\n").expect("work file");
    run(&mut git(dir, &["add", "."]));
    run(&mut git(dir, &["commit", "-q", "-m", name]));
}

/// Moves the worktree's files and git state ten days back, so it's idle.
fn age_worktree(worktree: &Path) {
    let output = git(worktree, &["rev-parse", "--absolute-git-dir"])
        .output()
        .expect("git runs");
    let git_dir = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    let mut paths = vec![worktree.to_owned()];
    for name in ["HEAD", "index", "logs/HEAD"] {
        paths.push(git_dir.join(name));
    }
    for entry in fs::read_dir(worktree).expect("read worktree") {
        let path = entry.expect("worktree entry").path();
        if path.file_name() != Some(".git".as_ref()) {
            paths.push(path);
        }
    }
    for path in paths.into_iter().filter(|path| path.exists()) {
        File::open(&path)
            .expect("open to age")
            .set_modified(SystemTime::now() - TEN_DAYS)
            .expect("age");
    }
}
