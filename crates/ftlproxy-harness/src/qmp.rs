// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::io::{self, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use ftlproxy_report::NextStep;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::de::IoRead;
use serde_json::{StreamDeserializer, Value};

use crate::next_step::OPEN_FILES_LIMIT;

pub(crate) trait Command: Serialize {
    const NAME: &'static str;
    type Return: DeserializeOwned;
}

#[derive(Debug, Deserialize)]
pub(crate) struct Nothing {}

#[derive(Serialize)]
pub(crate) struct QmpCapabilities {}

#[derive(Serialize)]
pub(crate) struct Stop {}

#[derive(Serialize)]
pub(crate) struct Cont {}

#[derive(Serialize)]
pub(crate) struct Quit {}

#[derive(Serialize)]
pub(crate) struct QueryStatus {}

#[derive(Debug, Deserialize)]
pub(crate) struct StatusInfo {
    pub status: RunState,
}

/// A run state of the VM, as `RunState` in `qapi/run-state.json` of QEMU 11.1.2 defines it
/// (<https://gitlab.com/qemu-project/qemu/-/blob/v11.1.2/qapi/run-state.json>, checked on
/// 2026-11-24).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum RunState {
    Debug,
    Inmigrate,
    InternalError,
    IoError,
    Paused,
    Postmigrate,
    Prelaunch,
    FinishMigrate,
    RestoreVm,
    Running,
    SaveVm,
    Shutdown,
    Suspended,
    Watchdog,
    GuestPanicked,
    Colo,
}

impl RunState {
    pub(crate) fn halts_for_good(self) -> bool {
        match self {
            RunState::Running | RunState::Paused | RunState::Suspended => false,
            RunState::Debug
            | RunState::Inmigrate
            | RunState::InternalError
            | RunState::IoError
            | RunState::Postmigrate
            | RunState::Prelaunch
            | RunState::FinishMigrate
            | RunState::RestoreVm
            | RunState::SaveVm
            | RunState::Shutdown
            | RunState::Watchdog
            | RunState::GuestPanicked
            | RunState::Colo => true,
        }
    }
}

impl fmt::Display for RunState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.serialize(f)
    }
}

impl Command for QmpCapabilities {
    const NAME: &'static str = "qmp_capabilities";
    type Return = Nothing;
}

impl Command for Stop {
    const NAME: &'static str = "stop";
    type Return = Nothing;
}

impl Command for Cont {
    const NAME: &'static str = "cont";
    type Return = Nothing;
}

impl Command for Quit {
    const NAME: &'static str = "quit";
    type Return = Nothing;
}

impl Command for QueryStatus {
    const NAME: &'static str = "query-status";
    type Return = StatusInfo;
}

#[derive(Serialize)]
struct Execute<'a, C> {
    execute: &'static str,
    arguments: &'a C,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Message {
    Return {
        #[serde(rename = "return")]
        value: Value,
    },
    Error {
        error: Failure,
    },
    Event {
        event: Event,
    },
    Greeting {
        #[serde(rename = "QMP")]
        _version: Value,
    },
}

#[derive(Deserialize)]
enum Event {
    #[serde(rename = "STOP")]
    Stop,
    #[serde(other)]
    Other,
}

#[derive(Debug, Deserialize)]
pub(crate) struct Failure {
    class: String,
    desc: String,
}

#[derive(Debug)]
pub(crate) enum QmpError {
    Unconnected {
        socket: PathBuf,
        source: io::Error,
    },
    StreamUnduplicated {
        socket: PathBuf,
        source: io::Error,
    },
    NoGreeting,
    CommandUnserializable {
        command: &'static str,
        source: serde_json::Error,
    },
    CommandUnsent {
        command: &'static str,
        source: io::Error,
    },
    MessageUnreadable(serde_json::Error),
    Closed,
    ReturnInvalid {
        command: &'static str,
        source: serde_json::Error,
    },
    CommandFailed {
        command: &'static str,
        failure: Failure,
    },
}

impl fmt::Display for QmpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            QmpError::Unconnected { socket, .. } => {
                write!(f, "cannot connect to the monitor {}", socket.display())
            }
            QmpError::StreamUnduplicated { socket, .. } => write!(
                f,
                "cannot duplicate the connection to the monitor {} for reading",
                socket.display()
            ),
            QmpError::NoGreeting => f.write_str("the monitor does not greet"),
            QmpError::CommandUnserializable { command, .. } => {
                write!(f, "cannot write {command} as JSON")
            }
            QmpError::CommandUnsent { command, .. } => write!(f, "cannot send {command}"),
            QmpError::MessageUnreadable(_) => f.write_str("cannot read a message of the monitor"),
            QmpError::Closed => f.write_str("the monitor closed the connection"),
            QmpError::ReturnInvalid { command, .. } => write!(f, "what {command} returns"),
            QmpError::CommandFailed { command, failure } => {
                write!(f, "{command}: {}: {}", failure.class, failure.desc)
            }
        }
    }
}

impl Error for QmpError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            QmpError::Unconnected { source, .. }
            | QmpError::StreamUnduplicated { source, .. }
            | QmpError::CommandUnsent { source, .. } => Some(source),
            QmpError::CommandUnserializable { source, .. }
            | QmpError::MessageUnreadable(source)
            | QmpError::ReturnInvalid { source, .. } => Some(source),
            QmpError::NoGreeting | QmpError::Closed | QmpError::CommandFailed { .. } => None,
        }
    }
}

impl NextStep for QmpError {
    fn next_step(&self) -> &'static str {
        match self {
            QmpError::Unconnected { .. } => {
                "read qemu.log in the run directory for why QEMU does not serve its monitor"
            }
            QmpError::StreamUnduplicated { .. } => OPEN_FILES_LIMIT,
            QmpError::NoGreeting
            | QmpError::MessageUnreadable(_)
            | QmpError::ReturnInvalid { .. } => {
                "check that the QEMU of the manifest of the guests in FTLPROXY_GUESTS is the one of this tree, whose monitor the harness reads"
            }
            QmpError::CommandUnserializable { .. } => {
                "this is a defect of the harness: keep this line, which names the command that it cannot write as JSON"
            }
            QmpError::CommandUnsent { .. } | QmpError::Closed => {
                "read qemu.log in the run directory for why QEMU closed its monitor"
            }
            QmpError::CommandFailed { .. } => {
                "read qemu.log in the run directory for why QEMU refused the command"
            }
        }
    }
}

pub(crate) struct Qmp {
    messages: StreamDeserializer<'static, IoRead<UnixStream>, Message>,
    commands: UnixStream,
}

impl Qmp {
    pub(crate) fn connect(socket: &Path) -> Result<Qmp, QmpError> {
        let commands = UnixStream::connect(socket).map_err(|source| QmpError::Unconnected {
            socket: socket.to_owned(),
            source,
        })?;
        Qmp::open(commands, socket)
    }

    pub(crate) fn open(commands: UnixStream, socket: &Path) -> Result<Qmp, QmpError> {
        let reader = (commands.try_clone()).map_err(|source| QmpError::StreamUnduplicated {
            socket: socket.to_owned(),
            source,
        })?;
        let messages = serde_json::Deserializer::from_reader(reader).into_iter();
        let mut qmp = Qmp { messages, commands };
        let Message::Greeting { .. } = qmp.next()? else {
            return Err(QmpError::NoGreeting);
        };
        let Nothing {} = qmp.execute(&QmpCapabilities {})?;
        Ok(qmp)
    }

    pub(crate) fn execute<C: Command>(&mut self, command: &C) -> Result<C::Return, QmpError> {
        let execute = Execute {
            execute: C::NAME,
            arguments: command,
        };
        let mut line =
            serde_json::to_vec(&execute).map_err(|source| QmpError::CommandUnserializable {
                command: C::NAME,
                source,
            })?;
        line.push(b'\n');
        (self.commands.write_all(&line)).map_err(|source| match source.kind() {
            kind if means_qemu_closed_the_connection(kind) => QmpError::Closed,
            _ => QmpError::CommandUnsent {
                command: C::NAME,
                source,
            },
        })?;
        loop {
            match self.next()? {
                Message::Return { value } => {
                    return serde_json::from_value(value).map_err(|source| {
                        QmpError::ReturnInvalid {
                            command: C::NAME,
                            source,
                        }
                    });
                }
                Message::Error { error } => {
                    return Err(QmpError::CommandFailed {
                        command: C::NAME,
                        failure: error,
                    });
                }
                Message::Event { .. } | Message::Greeting { .. } => {}
            }
        }
    }

    pub(crate) fn wait_for_halt(&mut self) -> Result<RunState, QmpError> {
        loop {
            let StatusInfo { status } = self.execute(&QueryStatus {})?;
            if status.halts_for_good() {
                return Ok(status);
            }
            while !matches!(self.next()?, Message::Event { event: Event::Stop }) {}
        }
    }

    fn next(&mut self) -> Result<Message, QmpError> {
        let message = self.messages.next().ok_or(QmpError::Closed)?;
        message.map_err(|source| match source.io_error_kind() {
            Some(kind) if means_qemu_closed_the_connection(kind) => QmpError::Closed,
            _ => QmpError::MessageUnreadable(source),
        })
    }
}

fn means_qemu_closed_the_connection(kind: io::ErrorKind) -> bool {
    matches!(
        kind,
        io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAUSED_THEN_HALTED: &str = concat!(
        r#"{"QMP": {"version": {}, "capabilities": []}}"#,
        "\n",
        r#"{"return": {}}"#,
        "\n",
        r#"{"return": {"running": false, "status": "paused"}}"#,
        "\n",
        r#"{"timestamp": {"seconds": 1, "microseconds": 0}, "event": "RESUME"}"#,
        "\n",
        r#"{"timestamp": {"seconds": 2, "microseconds": 0}, "event": "STOP"}"#,
        "\n",
        r#"{"return": {"running": false, "status": "internal-error"}}"#,
        "\n",
    );

    #[test]
    fn the_wait_for_a_halt_passes_a_pause_and_ends_on_a_halt_or_on_the_end_of_qemu() {
        let (harness, mut qemu) = UnixStream::pair().unwrap();
        qemu.write_all(PAUSED_THEN_HALTED.as_bytes()).unwrap();
        let mut qmp = Qmp::open(harness, Path::new("watch.sock")).unwrap();
        assert_eq!(qmp.wait_for_halt().unwrap(), RunState::InternalError);
        drop(qemu);
        assert!(matches!(qmp.wait_for_halt(), Err(QmpError::Closed)));
    }
}
