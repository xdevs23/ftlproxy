// SPDX-License-Identifier: GPL-3.0-only

use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::task::{Context, Poll};

use tokio::io::Interest;
use tokio::io::unix::{AsyncFd, AsyncFdReadyGuard, AsyncFdRegisterError};

pub struct RegisteredFd(AsyncFd<OwnedFd>);

impl RegisteredFd {
    /// Registers `fd` with the reactor of the runtime that this runs in.
    ///
    /// # Errors
    ///
    /// Fails when the reactor refuses the file descriptor, such as a regular file.
    pub fn register(fd: OwnedFd) -> io::Result<RegisteredFd> {
        // SAFETY: `AsyncFd::register` needs the descriptor that `as_raw_fd` returns to stay open,
        // to refer to the same file description and to stay the one that `as_raw_fd` returns
        // while the `AsyncFd` owns it. An `OwnedFd` returns the one descriptor it owns from every
        // `as_raw_fd` and closes it only when dropped. `RegisteredFd` never hands out the
        // `AsyncFd` or the `OwnedFd` mutably or by value, so nothing can replace or drop the
        // descriptor before the `AsyncFd` deregisters it on drop. The safe constructor that
        // Tokio had for this, `AsyncFd::new`, is deprecated as unsound for types without these
        // guarantees: <https://github.com/tokio-rs/tokio/pull/8587>
        unsafe { AsyncFd::register(fd) }
            .map(RegisteredFd)
            .map_err(registration_refused)
    }

    /// # Errors
    ///
    /// Fails when the reactor fails.
    pub fn poll_read_ready<'a>(
        &'a self,
        cx: &mut Context<'_>,
    ) -> Poll<io::Result<AsyncFdReadyGuard<'a, OwnedFd>>> {
        self.0.poll_read_ready(cx)
    }

    /// # Errors
    ///
    /// Fails when the reactor fails.
    pub fn poll_write_ready<'a>(
        &'a self,
        cx: &mut Context<'_>,
    ) -> Poll<io::Result<AsyncFdReadyGuard<'a, OwnedFd>>> {
        self.0.poll_write_ready(cx)
    }

    /// # Errors
    ///
    /// Fails when the reactor fails or `io` fails with another error than `WouldBlock`.
    pub async fn async_io<R>(
        &self,
        interest: Interest,
        io: impl FnMut(&OwnedFd) -> io::Result<R>,
    ) -> io::Result<R> {
        self.0.async_io(interest, io).await
    }
}

impl AsFd for RegisteredFd {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.get_ref().as_fd()
    }
}

fn registration_refused(refused: AsyncFdRegisterError<OwnedFd>) -> io::Error {
    let (fd, cause) = refused.into_parts();
    drop(fd);
    cause
}

#[cfg(test)]
mod tests;
