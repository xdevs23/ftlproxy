// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::thread::{self, JoinHandle};
use std::{fmt, io};

use ftlproxy_exec_held::{HoldMessage, HoldStream};
use ftlproxy_plan::{AroundCall, VmAction};
use ftlproxy_report::{NextStep, print_failure};

use crate::next_step::OPEN_FILES_LIMIT;
use crate::qmp::{Cont, Nothing, Qmp, QmpError, Quit, Stop};

#[derive(Debug)]
pub(crate) enum AroundError {
    StreamUnusable(io::Error),
    ThreadPanicked,
    CallUnreceived(io::Error),
    NotHeld(HoldMessage),
    NoAction { nr: u32, session: u32 },
    MonitorUnconnected(QmpError),
    VmUnstopped(QmpError),
    VmUncontinued(QmpError),
    CallUnreleased(io::Error),
    EndUnreceived(io::Error),
    EndUnsent,
    NotRan(HoldMessage),
}

impl fmt::Display for AroundError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AroundError::StreamUnusable(_) => f.write_str("cannot use the stream to the relay"),
            AroundError::ThreadPanicked => f.write_str("the thread that acts on the VM panicked"),
            AroundError::CallUnreceived(_) => f.write_str("the calls that the relay delays"),
            AroundError::NotHeld(message) => {
                write!(
                    f,
                    "the relay sends {message:?} in place of a call that waits"
                )
            }
            AroundError::NoAction { nr, session } => write!(
                f,
                "the relay delays a call of ioctl {nr:#x} of session {session} without an action"
            ),
            AroundError::MonitorUnconnected(_) => {
                f.write_str("cannot connect to the monitor of QEMU")
            }
            AroundError::VmUnstopped(_) => f.write_str("cannot stop the VM before a delayed call"),
            AroundError::VmUncontinued(_) => {
                f.write_str("cannot continue the VM after a delayed call")
            }
            AroundError::CallUnreleased(_) => f.write_str("cannot release the delayed call"),
            AroundError::EndUnreceived(_) => f.write_str("the end of the delayed call"),
            AroundError::EndUnsent => {
                f.write_str("the relay closes the stream in place of the end of the call")
            }
            AroundError::NotRan(message) => write!(
                f,
                "the relay sends {message:?} in place of the end of the call"
            ),
        }
    }
}

impl Error for AroundError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            AroundError::StreamUnusable(source)
            | AroundError::CallUnreceived(source)
            | AroundError::CallUnreleased(source)
            | AroundError::EndUnreceived(source) => Some(source),
            AroundError::MonitorUnconnected(error)
            | AroundError::VmUnstopped(error)
            | AroundError::VmUncontinued(error) => Some(error),
            AroundError::ThreadPanicked
            | AroundError::NotHeld(_)
            | AroundError::NoAction { .. }
            | AroundError::EndUnsent
            | AroundError::NotRan(_) => None,
        }
    }
}

impl NextStep for AroundError {
    fn next_step(&self) -> &'static str {
        match self {
            AroundError::StreamUnusable(_) => OPEN_FILES_LIMIT,
            AroundError::ThreadPanicked => {
                "this is a defect of the harness: keep the panic that it printed above this line, and until it is fixed, run the plan without its around calls"
            }
            AroundError::CallUnreceived(_)
            | AroundError::EndUnreceived(_)
            | AroundError::EndUnsent => {
                "read relay.log in the run directory for why the relay closed the stream of the calls that it delays"
            }
            AroundError::NotHeld(_) | AroundError::NoAction { .. } | AroundError::NotRan(_) => {
                "check that FTLPROXY_TEST_RELAY names the ftlproxy-test-relay of this tree, which delays only the calls that the harness names"
            }
            AroundError::MonitorUnconnected(error)
            | AroundError::VmUnstopped(error)
            | AroundError::VmUncontinued(error) => error.next_step(),
            AroundError::CallUnreleased(_) => {
                "read relay.log in the run directory for why the relay closed the stream of the delayed call"
            }
        }
    }
}

pub(crate) struct AroundCalls {
    thread: Option<JoinHandle<Result<usize, AroundError>>>,
    relay_to_shut_down: UnixStream,
}

impl AroundCalls {
    pub(crate) fn start(
        relay: UnixStream,
        monitor: PathBuf,
        around: Vec<AroundCall>,
    ) -> Result<Self, AroundError> {
        let shutdown = relay.try_clone().map_err(AroundError::StreamUnusable)?;
        let mut relay = HoldStream::new(relay).map_err(AroundError::StreamUnusable)?;
        let thread = thread::spawn(move || {
            let acted = act_around_calls(&mut relay, &monitor, &around);
            fail_the_calls_that_the_relay_delays(&relay);
            acted
        });
        Ok(AroundCalls {
            thread: Some(thread),
            relay_to_shut_down: shutdown,
        })
    }

    pub(crate) fn finish(mut self) -> Result<usize, AroundError> {
        let thread = (self.thread.take()).expect("only finish, end and drop, which run once, join");
        let acted = thread.join();
        acted.map_err(|_panic| AroundError::ThreadPanicked)?
    }

    pub(crate) fn end(self) -> Result<usize, AroundError> {
        let _shut_already = self.relay_to_shut_down.shutdown(Shutdown::Both);
        self.finish()
    }
}

impl Drop for AroundCalls {
    fn drop(&mut self) {
        if let Some(thread) = self.thread.take() {
            let _shut_already = self.relay_to_shut_down.shutdown(Shutdown::Both);
            let _run_fails_for_its_own_error = thread.join();
        }
    }
}

fn fail_the_calls_that_the_relay_delays(relay: &HoldStream) {
    let _shut_already = relay.shutdown();
}

fn act_around_calls(
    relay: &mut HoldStream,
    monitor: &Path,
    around: &[AroundCall],
) -> Result<usize, AroundError> {
    let mut qmp = None;
    let mut acted = 0;
    while let Some(message) = relay.receive().map_err(AroundError::CallUnreceived)? {
        let HoldMessage::Held { nr, session } = message else {
            return Err(AroundError::NotHeld(message));
        };
        let action = (around.iter().find(|around| around.call == nr))
            .ok_or(AroundError::NoAction { nr, session })?;
        let qmp = match &mut qmp {
            Some(qmp) => qmp,
            None => qmp.insert(Qmp::connect(monitor).map_err(AroundError::MonitorUnconnected)?),
        };
        act_around(action.vm, qmp, || run_call(relay))?;
        acted += 1;
    }
    Ok(acted)
}

fn act_around(
    action: VmAction,
    qmp: &mut Qmp,
    call: impl FnOnce() -> Result<(), AroundError>,
) -> Result<(), AroundError> {
    match action {
        VmAction::StopAndContinue => {
            let stopped = Stopped::new(qmp).map_err(AroundError::VmUnstopped)?;
            call()?;
            stopped.resume().map_err(AroundError::VmUncontinued)
        }
    }
}

fn run_call(relay: &mut HoldStream) -> Result<(), AroundError> {
    (relay.send(HoldMessage::Run)).map_err(AroundError::CallUnreleased)?;
    match relay.receive().map_err(AroundError::EndUnreceived)? {
        Some(HoldMessage::Ran) => Ok(()),
        Some(other) => Err(AroundError::NotRan(other)),
        None => Err(AroundError::EndUnsent),
    }
}

struct Stopped<'a>(Option<&'a mut Qmp>);

impl<'a> Stopped<'a> {
    fn new(qmp: &'a mut Qmp) -> Result<Stopped<'a>, QmpError> {
        let Nothing {} = qmp.execute(&Stop {})?;
        Ok(Stopped(Some(qmp)))
    }

    fn resume(mut self) -> Result<(), QmpError> {
        self.0.take().map_or(Ok(()), continue_or_end_qemu)
    }
}

impl Drop for Stopped<'_> {
    fn drop(&mut self) {
        if let Some(qmp) = self.0.take()
            && let Err(error) = continue_or_end_qemu(qmp)
        {
            print_failure("cannot continue the VM after a failure", &error);
        }
    }
}

fn continue_or_end_qemu(qmp: &mut Qmp) -> Result<(), QmpError> {
    let Err(uncontinued) = qmp.execute(&Cont {}) else {
        return Ok(());
    };
    match qmp.execute(&Quit {}) {
        Ok(Nothing {}) | Err(QmpError::Closed) => {}
        Err(error) => print_failure("cannot end QEMU, whose VM stays stopped", &error),
    }
    Err(uncontinued)
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::thread;

    use ftlproxy_exec_held::{HoldMessage, HoldStream};
    use ftlproxy_plan::{AroundCall, VmAction};

    use super::{AroundError, act_around_calls};

    const BIND: u32 = 0x45;

    fn monitor(
        socket: &std::path::Path,
        refused: Option<&'static str>,
    ) -> thread::JoinHandle<Vec<String>> {
        let listener = UnixListener::bind(socket).unwrap();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.write_all(br#"{"QMP": {"version": {}}}"#).unwrap();
            let mut names = Vec::new();
            for line in BufReader::new(stream.try_clone().unwrap()).lines() {
                let command: serde_json::Value = serde_json::from_str(&line.unwrap()).unwrap();
                let name = command["execute"].as_str().unwrap().to_owned();
                let reply: &[u8] = if refused == Some(name.as_str()) {
                    br#"{"error": {"class": "GenericError", "desc": "refused"}}"#
                } else {
                    br#"{"return": {}}"#
                };
                stream.write_all(reply).unwrap();
                names.push(name);
            }
            names
        })
    }

    fn around() -> Vec<AroundCall> {
        vec![AroundCall {
            call: BIND,
            vm: VmAction::StopAndContinue,
        }]
    }

    #[test]
    fn the_vm_stops_while_a_delayed_call_runs() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("qmp.sock");
        let commands = monitor(&socket, None);
        let (ours, theirs) = UnixStream::pair().unwrap();
        let relay = thread::spawn(move || {
            let mut relay = HoldStream::new(theirs).unwrap();
            for _ in 0..2 {
                relay
                    .send(HoldMessage::Held {
                        nr: BIND,
                        session: 1,
                    })
                    .unwrap();
                assert_eq!(relay.receive().unwrap(), Some(HoldMessage::Run));
                relay.send(HoldMessage::Ran).unwrap();
            }
        });
        let mut ours = HoldStream::new(ours).unwrap();
        assert_eq!(act_around_calls(&mut ours, &socket, &around()).unwrap(), 2);
        relay.join().unwrap();
        drop(ours);
        let names = ["qmp_capabilities", "stop", "cont", "stop", "cont"];
        assert_eq!(commands.join().unwrap(), names);
    }

    #[test]
    fn a_call_that_fails_while_the_vm_is_stopped_continues_it() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("qmp.sock");
        let commands = monitor(&socket, None);
        let (ours, theirs) = UnixStream::pair().unwrap();
        let mut relay = HoldStream::new(theirs).unwrap();
        relay
            .send(HoldMessage::Held {
                nr: BIND,
                session: 1,
            })
            .unwrap();
        drop(relay);
        let mut ours = HoldStream::new(ours).unwrap();
        let failed = act_around_calls(&mut ours, &socket, &around());
        let failed_since_the_relay_closed_its_end = matches!(
            failed,
            Err(AroundError::CallUnreleased(_)
                | AroundError::EndUnreceived(_)
                | AroundError::EndUnsent)
        );
        assert!(failed_since_the_relay_closed_its_end, "{failed:?}");
        drop(ours);
        let names = ["qmp_capabilities", "stop", "cont"];
        assert_eq!(commands.join().unwrap(), names);
    }

    #[test]
    fn a_vm_that_cannot_continue_after_a_delayed_call_ends_qemu() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("qmp.sock");
        let commands = monitor(&socket, Some("cont"));
        let (ours, theirs) = UnixStream::pair().unwrap();
        let relay = thread::spawn(move || {
            let mut relay = HoldStream::new(theirs).unwrap();
            relay
                .send(HoldMessage::Held {
                    nr: BIND,
                    session: 1,
                })
                .unwrap();
            assert_eq!(relay.receive().unwrap(), Some(HoldMessage::Run));
            relay.send(HoldMessage::Ran).unwrap();
        });
        let mut ours = HoldStream::new(ours).unwrap();
        let failed = act_around_calls(&mut ours, &socket, &around());
        assert!(
            matches!(failed, Err(AroundError::VmUncontinued(_))),
            "{failed:?}"
        );
        relay.join().unwrap();
        drop(ours);
        let names = ["qmp_capabilities", "stop", "cont", "quit"];
        assert_eq!(commands.join().unwrap(), names);
    }
}
