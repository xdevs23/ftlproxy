// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The readiness of a file of a character device for a poll: whether a read of its host file finds
//! data. While a poll finds the file not ready, a watch of the host file runs, whose event wakes
//! the poll. The end of the watch makes the file ready for one poll, and the next poll starts a new
//! watch, which a host file that still has data ends at once.

use ftlproxy_wire::session::WatchId;
use ftlproxy_wire::{Errno, SessionId};

use crate::wait::WatchState;

/// What a poll of a file finds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Polled {
    /// A read of the host file finds data.
    Data,
    /// The host file reported an error or a hang-up, the session of the file ended, or the watch
    /// did not start.
    Broken,
    /// A watch of the host file runs, whose event wakes the poll.
    Pending,
}

/// The watches of the host files of a link, which the module implements.
pub trait FileWatches {
    /// Starts a watch of the host file of `session`, and waits for the reply of the host.
    ///
    /// # Errors
    ///
    /// Fails with the error of the host, or of a signal that ended the wait for the reply.
    fn watch_file(&mut self, session: SessionId) -> Result<WatchId, Errno>;

    /// Where the watch `watch` of `session` is, if the guest has it.
    fn state(&mut self, session: SessionId, watch: WatchId) -> Option<WatchState>;

    /// Ends the watch `watch` of `session`, which the file needs no more. A watch that runs is
    /// cancelled on the host, without a wait for the reply.
    fn cancel(&mut self, session: SessionId, watch: WatchId);
}

/// The watch of the host file of a file of a character device, while one runs.
#[derive(Debug, Default)]
pub struct Readiness {
    watch: Option<(SessionId, WatchId)>,
}

impl Readiness {
    /// Polls the file, whose session is `session`.
    pub fn poll<W: FileWatches + ?Sized>(&mut self, session: SessionId, watches: &mut W) -> Polled {
        let Some((watch_session, watch)) = self.watch else {
            return watches.watch_file(session).map_or(Polled::Broken, |watch| {
                self.watch = Some((session, watch));
                Polled::Pending
            });
        };
        match watches.state(watch_session, watch) {
            Some(WatchState::Running | WatchState::Cancelling) => Polled::Pending,
            Some(WatchState::Ended(result)) => {
                self.end(watches);
                result.map_or(Polled::Broken, |()| Polled::Data)
            }
            None => {
                self.watch = None;
                Polled::Broken
            }
        }
    }

    /// Ends the watch of the file, if one runs.
    pub fn end<W: FileWatches + ?Sized>(&mut self, watches: &mut W) {
        if let Some((session, watch)) = self.watch.take() {
            watches.cancel(session, watch);
        }
    }
}

#[cfg(test)]
mod tests;
