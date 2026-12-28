// SPDX-License-Identifier: GPL-2.0-only

use ftlproxy_guest::Wait;
use ftlproxy_wire::session::WatchId;
use ftlproxy_wire::{Errno, Reply, Request, SessionId, REPLY_LEN};

use super::{Link, Unanswered};
use crate::errno::errno;
use crate::sys;

impl Link {
    /// Starts a watch of `session` with the request that `request` makes for the id of the watch,
    /// and waits for the reply of the host as `wait` says.
    ///
    /// # Errors
    ///
    /// Fails with the error of the host, or of a signal that ended the wait for the reply.
    pub(crate) fn watch(
        &self,
        session: SessionId,
        request: impl FnOnce(WatchId) -> Request<&'static [u8]>,
        wait: Wait,
    ) -> Result<WatchId, Errno> {
        let watch = self.start_watch(session)?;
        let refused = match self.call(&request(watch), REPLY_LEN, wait) {
            Ok(mut frame) => match frame.reply() {
                Ok(Reply::Done) => return Ok(watch),
                Ok(Reply::Failed(refused)) => refused,
                _ => {
                    self.cancel_watch(session, watch);
                    return Err(Errno::EIO);
                }
            },
            Err(Unanswered::Abandoned(cause)) => {
                self.cancel_watch(session, watch);
                return Err(errno(cause));
            }
            Err(Unanswered::Failed(failed)) => errno(failed),
        };
        self.forget_watch(session, watch);
        Err(refused)
    }

    /// Adds the wait of a poll of `file` with `table` to the waits that the events of the link
    /// wake.
    ///
    /// # Safety
    ///
    /// `file` and `table` are the file and the table of a poll that runs.
    pub(crate) unsafe fn poll_wait(&self, file: *mut sys::file, table: *mut sys::poll_table) {
        // SAFETY: the caller vouches for the poll, and the wait queue is valid as long as the
        // link, which the file holds while it is open.
        unsafe { sys::ftlproxy_poll_wait(file, self.events_wq.get(), table) };
    }
}
