// SPDX-License-Identifier: GPL-3.0-only

use std::fs::File;
use std::os::fd::OwnedFd;
use std::sync::{Arc, Mutex};

use ftlproxy_host_driver::{WaitEnd, wire_errno};
use ftlproxy_mutex_lock::lock;
use ftlproxy_wire::Errno;
use rustix::event::{PollFd, PollFlags};
use rustix::pipe::PipeFlags;

const DATA: PollFlags = PollFlags::IN.union(PollFlags::PRI);
const BROKEN: PollFlags = PollFlags::ERR.union(PollFlags::HUP).union(PollFlags::NVAL);

/// A wait for a read of a host file to find data, as a poll of the file reports it. Once
/// disarmed, every wait returns at once: the wait polls the read end of a pipe whose write end
/// the disarm closes.
pub(crate) struct FileReadiness {
    file: Arc<File>,
    disarmed: OwnedFd,
    armed: Mutex<Option<OwnedFd>>,
}

impl FileReadiness {
    pub(crate) fn new(file: Arc<File>) -> Result<FileReadiness, Errno> {
        let (disarmed, armed) = rustix::pipe::pipe_with(PipeFlags::CLOEXEC).map_err(wire_errno)?;
        Ok(FileReadiness {
            file,
            disarmed,
            armed: Mutex::new(Some(armed)),
        })
    }

    pub(crate) fn disarm(&self) {
        *lock(&self.armed) = None;
    }

    pub(crate) fn wait(&self) -> WaitEnd {
        let mut polled = [
            PollFd::new(&*self.file, DATA),
            PollFd::new(&self.disarmed, PollFlags::empty()),
        ];
        match rustix::event::poll(&mut polled, None) {
            Ok(_) if polled[0].revents().intersects(BROKEN) => WaitEnd::Failed(Errno::EIO),
            Ok(_) if polled[0].revents().intersects(DATA) => WaitEnd::Met,
            Ok(_) => WaitEnd::Disarmed,
            Err(rustix::io::Errno::INTR) => WaitEnd::Woken,
            Err(error) => WaitEnd::Failed(wire_errno(error)),
        }
    }
}

#[cfg(test)]
mod tests;
