// SPDX-License-Identifier: GPL-3.0-only

use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};

use rustix::event::{PollFd, PollFlags, poll};
use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process_group};

use crate::step::Captured;

const CHUNK: usize = 1 << 14;

pub(crate) fn capture(command: &mut Command) -> io::Result<Captured> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()?;
    let mut pipes = [
        Pipe::new(child.stdout.take()),
        Pipe::new(child.stderr.take()),
    ];
    let read = read_to_end(&mut pipes);
    if read.is_err() {
        kill_process_group(Pid::from_child(&child), Signal::KILL)?;
    }
    let status = child.wait()?;
    read?;
    let [stdout, stderr] = pipes;
    Ok(Captured {
        status: status.code(),
        stdout: stdout.into_text(),
        stderr: stderr.into_text(),
    })
}

fn read_to_end(pipes: &mut [Pipe; 2]) -> io::Result<()> {
    while pipes.iter().any(Pipe::is_open) {
        let mut open: Vec<PollFd<'_>> = (pipes.iter())
            .filter_map(|pipe| pipe.fd.as_ref())
            .map(|fd| PollFd::new(fd, PollFlags::IN))
            .collect();
        wait_until_ready(&mut open)?;
        let ready: Vec<bool> = open.iter().map(|fd| !fd.revents().is_empty()).collect();
        let open_pipes = pipes.iter_mut().filter(|pipe| pipe.is_open());
        for (pipe, _) in open_pipes.zip(ready).filter(|(_, ready)| *ready) {
            pipe.read()?;
        }
    }
    Ok(())
}

fn wait_until_ready(fds: &mut [PollFd<'_>]) -> io::Result<()> {
    loop {
        match poll(fds, None) {
            Err(Errno::INTR) => {}
            ready => return ready.map(drop).map_err(io::Error::from),
        }
    }
}

struct Pipe {
    fd: Option<OwnedFd>,
    bytes: Vec<u8>,
}

impl Pipe {
    fn new(stream: Option<impl Into<OwnedFd>>) -> Pipe {
        Pipe {
            fd: stream.map(Into::into),
            bytes: Vec::new(),
        }
    }

    fn is_open(&self) -> bool {
        self.fd.is_some()
    }

    fn read(&mut self) -> io::Result<()> {
        let Some(fd) = &self.fd else {
            return Ok(());
        };
        let mut chunk = [0; CHUNK];
        loop {
            match rustix::io::read(fd, &mut chunk) {
                Ok(0) => {
                    self.fd = None;
                    return Ok(());
                }
                Ok(len) => {
                    self.bytes.extend_from_slice(&chunk[..len]);
                    return Ok(());
                }
                Err(Errno::INTR) => {}
                Err(error) => return Err(error.into()),
            }
        }
    }

    fn into_text(self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell(script: &str) -> Captured {
        capture(Command::new("sh").args(["-c", script])).unwrap()
    }

    #[test]
    fn both_streams_are_read_as_they_come() {
        let script = "head -c 1000000 /dev/zero >&2; head -c 1000000 /dev/zero; exit 3";
        let captured = shell(script);
        assert_eq!(captured.status, Some(3));
        assert_eq!(captured.stdout.len(), 1_000_000);
        assert_eq!(captured.stderr.len(), 1_000_000);
    }

    #[test]
    fn the_capture_ends_once_a_process_that_outlives_the_command_closed_the_output() {
        let dir = tempfile::tempdir().unwrap();
        let script =
            r#"mkfifo "$1"; { cat "$1" > /dev/null; echo late >&2; } & exec 3> "$1"; echo early"#;
        let fifo = dir.path().join("shell-exited");
        let captured = capture(Command::new("sh").args(["-c", script, "sh"]).arg(&fifo)).unwrap();
        assert_eq!(captured.status, Some(0));
        assert_eq!(captured.stdout, "early\n");
        assert_eq!(captured.stderr, "late\n");
    }
}
