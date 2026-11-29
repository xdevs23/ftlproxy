// SPDX-License-Identifier: GPL-3.0-only

use std::io;

use ftlproxy_executor::io_error;
use ftlproxy_mutex_lock::lock;
use ftlproxy_residency::Source;
use ftlproxy_wire::{Errno, SHM_ID};
use vhost::vhost_user::message::{VhostUserMMap, VhostUserMMapFlags};
use vhost::vhost_user::{Backend, VhostUserFrontendReqHandler};

use crate::{Queues, Region};

pub trait Frontend: Send + Sync {
    /// # Errors
    ///
    /// Fails when the frontend returns an error for the mapping.
    fn map(&self, offset: u64, len: u64, source: &Source<'_>) -> io::Result<()>;

    /// # Errors
    ///
    /// Fails when the frontend cannot remove the mapping.
    fn unmap(&self, offset: u64, len: u64) -> io::Result<()>;
}

pub(crate) enum Sent {
    Done,
    Refused(io::Error),
    Cancelled,
}

impl Region {
    pub(crate) fn send(
        &self,
        queues: &dyn Queues,
        message: impl Fn(&dyn Frontend) -> io::Result<()>,
    ) -> Sent {
        let Ok(mut run) = queues.wait_running() else {
            return Sent::Cancelled;
        };
        loop {
            let frontend = lock(&self.frontend).clone();
            let answered = match frontend {
                Some(frontend) => message(&*frontend),
                None => Err(io_error(Errno::ENODEV)),
            };
            let Err(error) = answered else {
                return Sent::Done;
            };
            match queues.wait_running() {
                Ok(next) if next != run => run = next,
                Ok(_) => return Sent::Refused(error),
                Err(_) => return Sent::Cancelled,
            }
        }
    }
}

impl Frontend for Backend {
    fn map(&self, offset: u64, len: u64, source: &Source<'_>) -> io::Result<()> {
        let mapping = shmem_mapping(offset, len, source.offset);
        self.shmem_map(&mapping, source.file).map(drop)
    }

    fn unmap(&self, offset: u64, len: u64) -> io::Result<()> {
        self.shmem_unmap(&shmem_mapping(offset, len, 0)).map(drop)
    }
}

fn shmem_mapping(offset: u64, len: u64, fd_offset: u64) -> VhostUserMMap {
    VhostUserMMap {
        shmid: SHM_ID,
        padding: [0; 7],
        fd_offset,
        shm_offset: offset,
        len,
        flags: VhostUserMMapFlags::WRITABLE.bits(),
    }
}

#[cfg(test)]
mod tests;
