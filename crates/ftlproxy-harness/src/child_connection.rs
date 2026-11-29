// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::os::unix::net::{UnixListener, UnixStream};
use std::process::Child;
use std::{fmt, io};

use ftlproxy_report::NextStep;
use rustix::event::{PollFd, PollFlags, poll};
use rustix::io::Errno;
use rustix::process::{Pid, PidfdFlags, pidfd_open};

use crate::next_step::OPEN_FILES_LIMIT;

pub(crate) fn accept_unless_ended(
    listener: &UnixListener,
    child: &Child,
) -> Result<Option<UnixStream>, ChildConnectionError> {
    let ended = pidfd_open(Pid::from_child(child), PidfdFlags::empty())
        .map_err(ChildConnectionError::ChildUnwatched)?;
    loop {
        let mut ready = [
            PollFd::new(listener, PollFlags::IN),
            PollFd::new(&ended, PollFlags::IN),
        ];
        let _ready_count = match poll(&mut ready, None) {
            Err(Errno::INTR) => continue,
            ready => ready.map_err(ChildConnectionError::WaitFailed)?,
        };
        if !ready[0].revents().is_empty() {
            let (connection, _peer) =
                (listener.accept()).map_err(ChildConnectionError::Unaccepted)?;
            return Ok(Some(connection));
        }
        if !ready[1].revents().is_empty() {
            return Ok(None);
        }
    }
}

#[derive(Debug)]
pub(crate) enum ChildConnectionError {
    ChildUnwatched(Errno),
    WaitFailed(Errno),
    Unaccepted(io::Error),
}

impl fmt::Display for ChildConnectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ChildConnectionError::ChildUnwatched(_) => "cannot watch the process for its end",
            ChildConnectionError::WaitFailed(_) => {
                "cannot wait for the process to connect or to end"
            }
            ChildConnectionError::Unaccepted(_) => "cannot accept the connection of the process",
        })
    }
}

impl Error for ChildConnectionError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            ChildConnectionError::ChildUnwatched(source)
            | ChildConnectionError::WaitFailed(source) => Some(source),
            ChildConnectionError::Unaccepted(source) => Some(source),
        }
    }
}

impl NextStep for ChildConnectionError {
    fn next_step(&self) -> &'static str {
        match self {
            ChildConnectionError::ChildUnwatched(_) => {
                "check that the kernel has pidfd_open, and the limit of open files of the harness"
            }
            ChildConnectionError::WaitFailed(_) | ChildConnectionError::Unaccepted(_) => {
                OPEN_FILES_LIMIT
            }
        }
    }
}
