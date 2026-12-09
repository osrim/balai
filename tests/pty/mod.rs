use std::fs::File;
use std::io::{ErrorKind, Read};
use std::os::fd::OwnedFd;
use std::process::{Command, ExitStatus, Stdio};

use rustix::fs::{Mode, OFlags};
use rustix::io::Errno;
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};

/// A pseudo-terminal: give its `stdio()` to a command's streams, then `run` it.
pub struct Pty {
    controller: OwnedFd,
    terminal: OwnedFd,
}

impl Pty {
    pub fn open() -> Self {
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
        Self {
            controller,
            terminal,
        }
    }

    pub fn stdio(&self) -> Stdio {
        Stdio::from(self.terminal.try_clone().expect("clone the pty terminal"))
    }

    /// Runs `command` to its exit, and returns its status and every byte it wrote to the pty.
    pub fn run(self, mut command: Command) -> (ExitStatus, String) {
        let mut child = command.spawn().expect("command starts");
        drop(command);
        drop(self.terminal);
        let mut controller = File::from(self.controller);
        let mut written = Vec::new();
        let mut buffer = [0; 4096];
        loop {
            match controller.read(&mut buffer) {
                Ok(0) => break,
                Ok(length) => written.extend_from_slice(&buffer[..length]),
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) if error.raw_os_error() == Some(Errno::IO.raw_os_error()) => break,
                Err(error) => panic!("read the pty: {error}"),
            }
        }
        let status = child.wait().expect("command exits");
        (status, String::from_utf8_lossy(&written).into_owned())
    }
}
