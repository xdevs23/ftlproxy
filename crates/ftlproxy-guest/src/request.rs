// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The state of one request of the guest protocol, from the moment it is sent until its caller
//! has the reply.
//!
//! The backend completes every request exactly once, also a request whose caller stopped waiting
//! for it, for example because a signal arrived. The reply to such a request is returned to the
//! link, which may have to undo what the request did on the host, such as closing a session that
//! it opened.

use ftlproxy_wire::Errno;

/// Where the reply to a request goes. `F` is the frame of a reply.
#[derive(Debug, PartialEq, Eq)]
pub enum Slot<F> {
    /// The caller waits for the reply.
    Waiting,
    /// No caller waits for the reply: the caller stopped waiting, or it has the reply already.
    Abandoned,
    /// The reply arrived: the frame that the backend wrote, or why the request ended without one.
    Replied(Result<F, Errno>),
}

impl<F> Slot<F> {
    /// Records `reply`, the completion of the request. Returns `reply` back when no caller waits
    /// for it.
    pub fn complete(&mut self, reply: Result<F, Errno>) -> Option<Result<F, Errno>> {
        match self {
            Slot::Waiting => {
                *self = Slot::Replied(reply);
                None
            }
            Slot::Abandoned | Slot::Replied(_) => Some(reply),
        }
    }

    /// The reply, once it arrived, which only one call returns.
    pub fn take(&mut self) -> Option<Result<F, Errno>> {
        match core::mem::replace(self, Slot::Abandoned) {
            Slot::Replied(reply) => Some(reply),
            waiting @ (Slot::Waiting | Slot::Abandoned) => {
                *self = waiting;
                None
            }
        }
    }

    /// Ends the wait of the caller. A reply that arrived already is returned all the same, and
    /// the caller returns it, as if it had not stopped waiting.
    pub fn abandon(&mut self) -> Option<Result<F, Errno>> {
        let reply = self.take();
        *self = Slot::Abandoned;
        reply
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_waiting_caller_takes_its_reply_once() {
        let mut slot = Slot::Waiting;
        assert_eq!(slot.take(), None);
        assert_eq!(slot.complete(Ok("frame")), None);
        assert_eq!(slot.take(), Some(Ok("frame")));
        assert_eq!(slot.take(), None);
    }

    #[test]
    fn a_reply_after_the_caller_stopped_waiting_returns_to_the_link() {
        let mut slot = Slot::Waiting;
        assert_eq!(slot.abandon(), None);
        assert_eq!(slot.complete(Ok("frame")), Some(Ok("frame")));
        assert_eq!(slot.take(), None);
    }

    #[test]
    fn a_reply_that_arrived_before_the_caller_stopped_waiting_goes_to_the_caller() {
        let mut slot = Slot::Waiting;
        assert_eq!(slot.complete(Err(Errno::ECANCELED)), None);
        assert_eq!(slot.abandon(), Some(Err(Errno::ECANCELED)));
        assert_eq!(slot.complete(Ok("late")), Some(Ok("late")));
    }
}
