// SPDX-License-Identifier: GPL-3.0-only

use std::fs::File;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread::{self, JoinHandle};
use std::{error, fmt, panic};

use rustix::process::{Pid, Signal, kill_process};

pub(crate) struct Process {
    program: &'static str,
    log: PathBuf,
    child: Child,
    copy: Option<JoinHandle<io::Result<()>>>,
    reaped: Option<ExitStatus>,
}

impl Process {
    pub(crate) fn spawn(
        program: &'static str,
        log: PathBuf,
        command: &mut Command,
    ) -> io::Result<Process> {
        let child = command.stderr(File::create(&log)?).spawn()?;
        Ok(Process {
            program,
            log,
            child,
            copy: None,
            reaped: None,
        })
    }

    pub(crate) fn spawn_watched<T: Send + 'static>(
        program: &'static str,
        log: PathBuf,
        command: &mut Command,
        started: impl FnMut(&str) -> Option<T> + Send + 'static,
    ) -> io::Result<(Process, Receiver<T>)> {
        let file = File::create(&log)?;
        let mut child = command.stderr(Stdio::piped()).spawn()?;
        let messages = (child.stderr.take()).expect("the standard error of the program is a pipe");
        let (sender, receiver) = mpsc::sync_channel(0);
        let copy =
            thread::spawn(move || copy_lines(BufReader::new(messages), file, started, &sender));
        let process = Process {
            program,
            log,
            child,
            copy: Some(copy),
            reaped: None,
        };
        Ok((process, receiver))
    }

    pub(crate) fn child(&mut self) -> &mut Child {
        &mut self.child
    }

    pub(crate) fn wait(&mut self) -> Result<ExitStatus, EndError> {
        if let Some(status) = self.reaped {
            return Ok(status);
        }
        let program = self.program;
        if let Some(copy) = self.copy.take() {
            join(copy).map_err(|source| EndError::Copy {
                program,
                log: self.log.clone(),
                source,
            })?;
        }
        let status = (self.child.wait()).map_err(|source| EndError::Wait { program, source })?;
        self.reaped = Some(status);
        Ok(status)
    }

    pub(crate) fn wait_for_start<T>(&mut self, started: &Receiver<T>) -> Result<T, EndError> {
        if let Ok(message) = started.recv() {
            return Ok(message);
        }
        let status = self.wait()?;
        Err(EndError::Exited(self.exited(status)))
    }

    pub(crate) fn end(&mut self) -> Result<(), EndError> {
        let status = self.wait()?;
        if status.success() {
            Ok(())
        } else {
            Err(EndError::Exited(self.exited(status)))
        }
    }

    pub(crate) fn stop(&mut self, signal: Signal) -> Result<(), EndError> {
        if self.reaped.is_none() {
            kill_process(Pid::from_child(&self.child), signal).map_err(|error| {
                EndError::Signal {
                    program: self.program,
                    source: error.into(),
                }
            })?;
        }
        self.end()
    }

    pub(crate) fn exited(&self, status: ExitStatus) -> Exited {
        Exited {
            program: self.program,
            status,
            log: self.log.clone(),
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if self.reaped.is_some() {
            return;
        }
        let killed = self.child.kill();
        let ended = killed.map_err(|source| EndError::Signal {
            program: self.program,
            source,
        });
        if let Err(error) = ended.and_then(|()| self.wait()) {
            eprintln!("ftlproxy-desktop: kill {}: {error}", self.program);
        }
    }
}

fn copy_lines<T>(
    messages: impl BufRead,
    mut log: File,
    mut read: impl FnMut(&str) -> Option<T>,
    started: &SyncSender<T>,
) -> io::Result<()> {
    let mut starting = true;
    for line in messages.split(b'\n') {
        let line = line?;
        log.write_all(&line)?;
        log.write_all(b"\n")?;
        if starting && let Some(value) = read(&String::from_utf8_lossy(&line)) {
            starting = false;
            let _start_no_longer_awaited = started.send(value);
        }
    }
    Ok(())
}

pub(crate) fn join<T>(thread: JoinHandle<T>) -> T {
    thread
        .join()
        .unwrap_or_else(|payload| panic::resume_unwind(payload))
}

#[derive(Debug)]
pub(crate) enum EndError {
    Signal {
        program: &'static str,
        source: io::Error,
    },
    Wait {
        program: &'static str,
        source: io::Error,
    },
    Copy {
        program: &'static str,
        log: PathBuf,
        source: io::Error,
    },
    Exited(Exited),
}

impl fmt::Display for EndError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EndError::Signal { program, source } => {
                write!(f, "send the signal to {program}: {source}")
            }
            EndError::Wait { program, source } => write!(f, "wait for {program}: {source}"),
            EndError::Copy {
                program,
                log,
                source,
            } => write!(
                f,
                "copy the messages of {program} into {}: {source}",
                log.display()
            ),
            EndError::Exited(exited) => exited.fmt(f),
        }
    }
}

impl error::Error for EndError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            EndError::Signal { source, .. }
            | EndError::Wait { source, .. }
            | EndError::Copy { source, .. } => Some(source),
            EndError::Exited(exited) => Some(exited),
        }
    }
}

#[derive(Debug)]
pub(crate) struct Exited {
    pub program: &'static str,
    pub status: ExitStatus,
    pub log: PathBuf,
}

impl Exited {
    pub(crate) fn signal(&self) -> Option<i32> {
        self.status.signal()
    }
}

impl fmt::Display for Exited {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Exited {
            program,
            status,
            log,
        } = self;
        write!(
            f,
            "{program} ended with {status}; read {} for the messages of {program}",
            log.display()
        )
    }
}

impl error::Error for Exited {}

#[cfg(test)]
mod tests {
    use std::fs;

    use rustix::process::test_kill_process;
    use tempfile::TempDir;

    use super::*;

    fn sleep(logs: &TempDir) -> Process {
        let log = logs.path().join("sleep.log");
        Process::spawn("sleep", log, Command::new("sleep").arg("1000")).unwrap()
    }

    #[test]
    fn a_stopped_program_ended_by_the_signal() {
        let logs = tempfile::tempdir().unwrap();
        let mut process = sleep(&logs);
        let Err(EndError::Exited(exited)) = process.stop(Signal::TERM) else {
            panic!("sleep ended with success");
        };
        assert_eq!(exited.signal(), Some(Signal::TERM.as_raw()));
        let Err(EndError::Exited(again)) = process.stop(Signal::KILL) else {
            panic!("sleep ended with success");
        };
        assert_eq!(again.status, exited.status);
    }

    #[test]
    fn a_dropped_program_is_killed() {
        let logs = tempfile::tempdir().unwrap();
        let process = sleep(&logs);
        let pid = Pid::from_child(&process.child);
        drop(process);
        assert!(test_kill_process(pid).is_err(), "the program still runs");
    }

    fn watch_sh(log: PathBuf, script: &str) -> (Process, Receiver<()>) {
        let started = |line: &str| (line == "ready").then_some(());
        Process::spawn_watched("sh", log, Command::new("sh").args(["-c", script]), started).unwrap()
    }

    #[test]
    fn a_program_that_ends_before_its_start_ends_the_wait_for_the_start() {
        let logs = tempfile::tempdir().unwrap();
        let (mut process, receiver) = watch_sh(logs.path().join("sh.log"), "echo one >&2; exit 3");
        assert!(receiver.recv().is_err());
        let Err(EndError::Exited(exited)) = process.end() else {
            panic!("sh ended with success");
        };
        assert_eq!(exited.status.code(), Some(3));
    }

    #[test]
    fn a_failed_copy_ends_the_wait_for_a_program_that_still_runs() {
        let log_that_fails_every_write = PathBuf::from("/dev/full");
        let (mut process, receiver) =
            watch_sh(log_that_fails_every_write, "echo one >&2; exec sleep 1000");
        assert!(receiver.recv().is_err());
        assert!(matches!(process.wait(), Err(EndError::Copy { .. })));
    }

    #[test]
    fn the_copy_of_the_messages_reports_the_first_start() {
        let logs = tempfile::tempdir().unwrap();
        let log = logs.path().join("sh.log");
        let script = "echo one >&2; echo ready >&2; echo ready again >&2";
        let started = |line: &str| line.starts_with("ready").then(|| line.to_owned());
        let (mut process, receiver) = Process::spawn_watched(
            "sh",
            log.clone(),
            Command::new("sh").args(["-c", script]),
            started,
        )
        .unwrap();
        assert_eq!(receiver.recv().unwrap(), "ready");
        assert!(receiver.recv().is_err());
        process.end().unwrap();
        assert_eq!(
            fs::read_to_string(log).unwrap(),
            "one\nready\nready again\n"
        );
    }
}
