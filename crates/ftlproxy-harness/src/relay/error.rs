// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::path::PathBuf;
use std::{fmt, io};

use ftlproxy_log::ReadError;
use ftlproxy_report::NextStep;

use crate::child_connection::ChildConnectionError;
use crate::next_step::{OPEN_FILES_LIMIT, RUN_DIR_WRITABLE, SOCKET_BINDABLE};

#[derive(Debug)]
pub(crate) enum BackendError {
    SocketUnbound { socket: PathBuf, source: io::Error },
    OutputUncreatable { file: PathBuf, source: io::Error },
    OutputUnduplicated { file: PathBuf, source: io::Error },
    Unstartable { program: PathBuf, source: io::Error },
    NoDelayedCalls,
    DelayedCallsUnconnected(ChildConnectionError),
    EndedBeforeDelayedCalls,
    HelloNotDelayed,
    HelloUnreleased { socket: PathBuf, source: io::Error },
    Unkillable(io::Error),
    Unawaited(io::Error),
}

impl fmt::Display for BackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BackendError::SocketUnbound { socket, .. } => {
                write!(f, "cannot bind {}", socket.display())
            }
            BackendError::OutputUncreatable { file, .. } => write!(f, "{}", file.display()),
            BackendError::OutputUnduplicated { file, .. } => write!(
                f,
                "cannot duplicate {} for the second stream of the output of the backend",
                file.display()
            ),
            BackendError::Unstartable { program, .. } => {
                write!(f, "cannot start {}", program.display())
            }
            BackendError::NoDelayedCalls => f.write_str("the backend delays no calls"),
            BackendError::DelayedCallsUnconnected(_) => {
                f.write_str("cannot take the connection for the calls that the backend delays")
            }
            BackendError::EndedBeforeDelayedCalls => {
                f.write_str("the backend ended before it connected for the calls it delays")
            }
            BackendError::HelloNotDelayed => f.write_str("the backend does not delay Hello"),
            BackendError::HelloUnreleased { socket, .. } => {
                write!(f, "cannot release Hello through {}", socket.display())
            }
            BackendError::Unkillable(_) => f.write_str("cannot end the backend"),
            BackendError::Unawaited(_) => f.write_str("cannot wait for the end of the backend"),
        }
    }
}

impl Error for BackendError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            BackendError::SocketUnbound { source, .. }
            | BackendError::OutputUncreatable { source, .. }
            | BackendError::OutputUnduplicated { source, .. }
            | BackendError::Unstartable { source, .. }
            | BackendError::HelloUnreleased { source, .. }
            | BackendError::Unkillable(source)
            | BackendError::Unawaited(source) => Some(source),
            BackendError::DelayedCallsUnconnected(error) => Some(error),
            BackendError::NoDelayedCalls
            | BackendError::EndedBeforeDelayedCalls
            | BackendError::HelloNotDelayed => None,
        }
    }
}

impl NextStep for BackendError {
    fn next_step(&self) -> &'static str {
        match self {
            BackendError::SocketUnbound { .. } => SOCKET_BINDABLE,
            BackendError::OutputUncreatable { .. } => RUN_DIR_WRITABLE,
            BackendError::OutputUnduplicated { .. } => OPEN_FILES_LIMIT,
            BackendError::DelayedCallsUnconnected(error) => error.next_step(),
            BackendError::Unstartable { .. } => {
                "check that FTLPROXY_TEST_RELAY names ftlproxy-test-relay and that it runs on this machine"
            }
            BackendError::NoDelayedCalls => {
                "this is a defect of the harness, which waits for the delayed calls of a backend that it started without any; until it is fixed, run the plan without its around calls"
            }
            BackendError::HelloNotDelayed => {
                "this is a defect of the harness, which releases Hello in a backend that it started without delaying Hello; until it is fixed, run the plan without its delayed Hello"
            }
            BackendError::EndedBeforeDelayedCalls => {
                "read relay.log in the run directory for why the backend ended"
            }
            BackendError::HelloUnreleased { .. } => {
                "read relay.log in the run directory for why the backend closed the socket of the releases of Hello"
            }
            BackendError::Unkillable(_) | BackendError::Unawaited(_) => {
                "check whether the backend of the run still runs, and end it"
            }
        }
    }
}

#[derive(Debug)]
pub(crate) enum LogsUnreadable {
    Dir { dir: PathBuf, source: io::Error },
    ModifiedTime { log: PathBuf, source: io::Error },
    Log(ReadError),
}

impl fmt::Display for LogsUnreadable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LogsUnreadable::Dir { dir: path, .. }
            | LogsUnreadable::ModifiedTime { log: path, .. } => write!(f, "{}", path.display()),
            LogsUnreadable::Log(_) => f.write_str("cannot read the records of a log"),
        }
    }
}

impl Error for LogsUnreadable {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            LogsUnreadable::Dir { source, .. } | LogsUnreadable::ModifiedTime { source, .. } => {
                Some(source)
            }
            LogsUnreadable::Log(error) => Some(error),
        }
    }
}

impl NextStep for LogsUnreadable {
    fn next_step(&self) -> &'static str {
        match self {
            LogsUnreadable::Dir { .. } => {
                "check that the log directory exists and that the harness may read it"
            }
            LogsUnreadable::ModifiedTime { .. } => {
                "check that the file system of the log directory records when each log was last modified"
            }
            LogsUnreadable::Log(ReadError::Io { .. }) => "check that the harness may read the log",
            LogsUnreadable::Log(ReadError::Malformed { .. }) => {
                "check that a program of this tree wrote the log, and that nothing else wrote into it"
            }
        }
    }
}
