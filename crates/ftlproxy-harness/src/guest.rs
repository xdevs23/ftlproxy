// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Write as _};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixListener;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Sender};
use std::time::Instant;
use std::{fmt, thread};

use ftlproxy_plan::Record;
use ftlproxy_qemu::ConnectingMonitor;
use ftlproxy_report::NextStep;
use rustix::event::{PollFd, PollFlags, poll};
use rustix::io::Errno;
use rustix::process::{Pid, PidfdFlags, Signal, kill_process, pidfd_open};
use time::OffsetDateTime;

use crate::child_connection::{ChildConnectionError, accept_unless_ended};
use crate::console::{Console, Ending};
use crate::interrupts::PendingInterrupts;
use crate::next_step::{RUN_DIR_WRITABLE, SOCKET_BINDABLE};
use crate::qmp::{Qmp, QmpError, RunState};
use crate::run::RunDir;
use crate::sockets::MonitorSocket;

struct Guest(Child);

impl Guest {
    fn shut_down(&self) -> io::Result<()> {
        Ok(kill_process(Pid::from_child(&self.0), Signal::TERM)?)
    }
}

enum Seen {
    Line(String),
    Halted(RunState),
    Unwatched(QmpError),
    Interrupted,
    RelayEnded,
    EndsUnwatched(io::Error),
}

impl Drop for Guest {
    fn drop(&mut self) {
        let _ended_already = self.0.kill();
        let _status = self.0.wait();
    }
}

#[derive(Debug)]
pub(crate) enum BootError<R> {
    LogUnwritable { file: PathBuf, source: io::Error },
    QemuUnstartable(io::Error),
    RecordUnhandled(R),
    MonitorUnbound { socket: PathBuf, source: io::Error },
    MonitorUnconnected(ChildConnectionError),
    VmUnwatched(QmpError),
    EndsUnwatched(io::Error),
    QemuUnkillable(io::Error),
    QemuUnawaited(io::Error),
}

impl<R: fmt::Display> fmt::Display for BootError<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BootError::LogUnwritable { file, .. } => write!(f, "{}", file.display()),
            BootError::QemuUnstartable(_) => f.write_str("cannot start QEMU"),
            BootError::RecordUnhandled(_) => f.write_str("cannot hand on the record of a step"),
            BootError::MonitorUnbound { socket, .. } => {
                write!(f, "cannot bind the monitor socket {}", socket.display())
            }
            BootError::MonitorUnconnected(_) => {
                f.write_str("cannot take the connection of the monitor of QEMU")
            }
            BootError::VmUnwatched(_) => {
                f.write_str("cannot read the monitor of QEMU for whether the VM halted")
            }
            BootError::EndsUnwatched(_) => f.write_str(
                "cannot wait for the interrupts of the harness, or for the end of QEMU or of its relay",
            ),
            BootError::QemuUnkillable(_) => f.write_str("cannot end QEMU"),
            BootError::QemuUnawaited(_) => f.write_str("cannot wait for the end of QEMU"),
        }
    }
}

impl<R: Error + 'static> Error for BootError<R> {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            BootError::LogUnwritable { source, .. }
            | BootError::QemuUnstartable(source)
            | BootError::MonitorUnbound { source, .. }
            | BootError::EndsUnwatched(source)
            | BootError::QemuUnkillable(source)
            | BootError::QemuUnawaited(source) => Some(source),
            BootError::MonitorUnconnected(error) => Some(error),
            BootError::VmUnwatched(error) => Some(error),
            BootError::RecordUnhandled(error) => Some(error),
        }
    }
}

impl<R: NextStep> NextStep for BootError<R> {
    fn next_step(&self) -> &'static str {
        match self {
            BootError::LogUnwritable { .. } => RUN_DIR_WRITABLE,
            BootError::QemuUnstartable(_) => {
                "check that the QEMU of the manifest in FTLPROXY_GUESTS exists and runs on this machine"
            }
            BootError::RecordUnhandled(error) => error.next_step(),
            BootError::MonitorUnbound { .. } => SOCKET_BINDABLE,
            BootError::MonitorUnconnected(error) => error.next_step(),
            BootError::VmUnwatched(error) => error.next_step(),
            BootError::EndsUnwatched(_) => {
                "check that the kernel has pidfd_open, and the limit of open files of the harness"
            }
            BootError::QemuUnkillable(_) | BootError::QemuUnawaited(_) => {
                "check whether the QEMU of the run still runs, and end it"
            }
        }
    }
}

fn log_unwritable<R>(file: &Path) -> impl Fn(io::Error) -> BootError<R> {
    move |source| BootError::LogUnwritable {
        file: file.to_owned(),
        source,
    }
}

pub(crate) fn boot<R>(
    mut qemu: Command,
    dir: RunDir<'_>,
    monitor: &MonitorSocket,
    started: Instant,
    interrupts: &PendingInterrupts,
    relay: Option<Pid>,
    mut recorded: impl FnMut(&Record) -> Result<(), R>,
) -> Result<(Console, Ending), BootError<R>> {
    let console_log = dir.console_log();
    let mut log = File::create(&console_log).map_err(log_unwritable(&console_log))?;
    let qemu_log = dir.qemu_log();
    let socket = monitor.socket.path();
    let listener = UnixListener::bind(socket).map_err(|source| BootError::MonitorUnbound {
        socket: socket.to_owned(),
        source,
    })?;
    let connecting = ConnectingMonitor {
        id: monitor.id,
        socket,
    };
    let child = qemu
        .args(connecting.arguments())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(File::create(&qemu_log).map_err(log_unwritable(&qemu_log))?)
        .process_group(0)
        .spawn()
        .map_err(BootError::QemuUnstartable)?;
    thread::scope(|scope| {
        let mut guest = Guest(child);
        let stdout = guest.0.stdout.take().expect("the console is piped");
        let (sender, seen) = mpsc::channel();
        let monitor_connection =
            accept_unless_ended(&listener, &guest.0).map_err(BootError::MonitorUnconnected)?;
        if let Some(connection) = monitor_connection {
            let sender = sender.clone();
            let _joined_by_the_scope = scope.spawn(move || {
                let halted = Qmp::open(connection, socket).and_then(|mut qmp| qmp.wait_for_halt());
                let halted = match halted {
                    Ok(state) => Seen::Halted(state),
                    Err(QmpError::Closed) => return,
                    Err(error) => Seen::Unwatched(error),
                };
                let _ended_already = sender.send(halted);
            });
        }
        let unwatched = |errno: Errno| BootError::EndsUnwatched(errno.into());
        let qemu_ended =
            pidfd_open(Pid::from_child(&guest.0), PidfdFlags::empty()).map_err(unwatched)?;
        let relay_ended = (relay.map(|relay| pidfd_open(relay, PidfdFlags::empty())))
            .transpose()
            .map_err(unwatched)?;
        let ends = sender.clone();
        let _joined_by_the_scope = scope.spawn(move || {
            if let Err(error) = watch_ends(&qemu_ended, relay_ended, interrupts, &ends) {
                let _ended_already = ends.send(Seen::EndsUnwatched(error));
            }
        });
        let _joined_by_the_scope = scope.spawn(move || {
            for line in BufReader::new(stdout).split(b'\n') {
                let Ok(line) = line else { break };
                let line = String::from_utf8_lossy(&line).trim_end().to_owned();
                if sender.send(Seen::Line(line)).is_err() {
                    break;
                }
            }
        });
        let mut console = Console::default();
        let (mut interrupted, mut halted) = (false, None);
        for next in &seen {
            match next {
                Seen::Line(line) => {
                    writeln!(log, "{line}").map_err(log_unwritable(&console_log))?;
                    let received = OffsetDateTime::now_utc();
                    if let Some(record) = console.read(&line, started.elapsed(), received) {
                        recorded(record).map_err(BootError::RecordUnhandled)?;
                    }
                }
                Seen::Halted(state) => {
                    halted = Some(state);
                    guest.0.kill().map_err(BootError::QemuUnkillable)?;
                    break;
                }
                Seen::Unwatched(error) => return Err(BootError::VmUnwatched(error)),
                Seen::Interrupted => {
                    interrupted = true;
                    guest.shut_down().map_err(BootError::QemuUnkillable)?;
                }
                Seen::RelayEnded => guest.shut_down().map_err(BootError::QemuUnkillable)?,
                Seen::EndsUnwatched(error) => return Err(BootError::EndsUnwatched(error)),
            }
        }
        let status = guest.0.wait().map_err(BootError::QemuUnawaited)?;
        let ending = Ending {
            interrupted,
            halted,
            exit_status: status.code(),
            total: started.elapsed(),
        };
        Ok((console, ending))
    })
}

fn watch_ends(
    qemu: &OwnedFd,
    mut relay: Option<OwnedFd>,
    interrupts: &PendingInterrupts,
    seen: &Sender<Seen>,
) -> io::Result<()> {
    let mut interrupts = Some(interrupts);
    loop {
        let mut watched = vec![PollFd::new(qemu, PollFlags::IN)];
        watched.extend(interrupts.map(|interrupts| PollFd::new(interrupts, PollFlags::IN)));
        watched.extend(
            relay
                .as_ref()
                .map(|relay| PollFd::new(relay, PollFlags::IN)),
        );
        let _ready_count = match poll(&mut watched, None) {
            Err(Errno::INTR) => continue,
            ready => ready?,
        };
        let mut ready = watched.iter().map(|fd| !fd.revents().is_empty());
        let qemu_ended = ready.next() == Some(true);
        let interrupted = interrupts.is_some() && ready.next() == Some(true);
        let relay_ended = relay.is_some() && ready.next() == Some(true);
        if interrupted {
            interrupts = None;
            let _ended_already = seen.send(Seen::Interrupted);
        }
        if relay_ended {
            relay = None;
            let _ended_already = seen.send(Seen::RelayEnded);
        }
        if qemu_ended {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use nix::sys::signal::{Signal as NixSignal, raise};

    use super::*;
    use crate::interrupts::{Interrupt, while_blocked};

    #[test]
    fn an_interrupt_and_the_end_of_the_relay_reach_the_run_until_qemu_ends_and_the_interrupt_stays()
    {
        let blocked = while_blocked(watch_an_interrupt_and_a_relay_end);
        assert_eq!(blocked.unwrap().interrupt, Some(Interrupt));
    }

    fn watch_an_interrupt_and_a_relay_end(interrupts: &PendingInterrupts) {
        let mut relay = Command::new("true").spawn().unwrap();
        let mut qemu = Command::new("sleep").arg("infinity").spawn().unwrap();
        let open = |child: &Child| pidfd_open(Pid::from_child(child), PidfdFlags::empty()).unwrap();
        let (qemu_ended, relay_ended) = (open(&qemu), open(&relay));
        raise(NixSignal::SIGTERM).unwrap();
        let (sender, seen) = mpsc::channel();
        let run = thread::spawn(move || {
            let mut names: Vec<&str> = (seen.iter().take(2))
                .map(|next| match next {
                    Seen::Interrupted => "interrupted",
                    Seen::RelayEnded => "relay ended",
                    _ => "other",
                })
                .collect();
            names.sort_unstable();
            qemu.kill().unwrap();
            let _killed = qemu.wait().unwrap();
            names
        });
        watch_ends(&qemu_ended, Some(relay_ended), interrupts, &sender).unwrap();
        assert_eq!(run.join().unwrap(), ["interrupted", "relay ended"]);
        assert!(relay.wait().unwrap().success());
        assert!(interrupts.arrived().unwrap());
    }
}
