// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use ftlproxy_wire::session::WatchId;
use ftlproxy_wire::{Errno, Loss, OutOfMemory, SessionId};

/// Where a watch is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WatchState {
    /// It runs on the host.
    Running,
    /// Its cancel went out, and its id is not free before the reply to the cancel.
    Cancelling,
    /// It ended: its comparison held, or it failed with the error number.
    Ended(Result<(), Errno>),
}

/// A watch of a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WatchRecord {
    /// The session.
    pub session: SessionId,
    /// The watch.
    pub watch: WatchId,
    /// Where it is.
    pub state: WatchState,
}

/// The list of the watches of a link, which the embedding provides: a kernel vector in the
/// module, a `Vec` in tests.
pub trait List: core::ops::DerefMut<Target = [WatchRecord]> {
    /// # Errors
    ///
    /// Fails without memory for the record.
    fn push(&mut self, record: WatchRecord) -> Result<(), OutOfMemory>;

    /// Removes the record at `index`, if the list has one there. The order of the others may
    /// change.
    fn remove(&mut self, index: usize) -> Option<WatchRecord>;
}

/// The watches of the waits of a link.
#[derive(Debug, Default)]
pub struct Watches<L> {
    list: L,
    next: u32,
}

impl<L: List> Watches<L> {
    /// The watches of a link that started none, in `list`, which is empty.
    pub fn new(list: L) -> Watches<L> {
        Watches { list, next: 0 }
    }

    /// # Errors
    ///
    /// Fails without memory for the record of the watch.
    pub fn start(&mut self, session: SessionId) -> Result<WatchId, OutOfMemory> {
        let mut watch = WatchId(self.next);
        while self.find(session, watch).is_some() {
            watch = WatchId(watch.0.wrapping_add(1));
        }
        self.list.push(WatchRecord {
            session,
            watch,
            state: WatchState::Running,
        })?;
        self.next = watch.0.wrapping_add(1);
        Ok(watch)
    }

    /// Ends the watch `watch` of `session`, which fired with `result`, unless it is cancelled.
    pub fn fired(&mut self, session: SessionId, watch: WatchId, result: Result<(), Errno>) {
        if let Some(index) = self.find(session, watch) {
            let record = &mut self.list[index];
            if record.state == WatchState::Running {
                record.state = WatchState::Ended(result);
            }
        }
    }

    /// Ends the watches that `loss` ends with `ECANCELED`, which the host never reports. A
    /// cancelled watch waits for the reply to its cancel, which comes in any case.
    pub fn lose(&mut self, loss: &Loss) {
        let ends = |record: &WatchRecord| match loss {
            Loss::Session { session, .. } => record.session == *session,
            Loss::Device => true,
        };
        for record in self.list.iter_mut().filter(|record| ends(record)) {
            if record.state == WatchState::Running {
                record.state = WatchState::Ended(Err(Errno::ECANCELED));
            }
        }
    }

    /// Where the watch `watch` of `session` is, if the guest has it.
    pub fn state(&self, session: SessionId, watch: WatchId) -> Option<WatchState> {
        self.find(session, watch)
            .map(|index| self.list[index].state)
    }

    /// Ends the watch `watch` of `session`, which its wait needs no more, and returns where it
    /// was. A watch that runs needs a cancel on the host, and is cancelling until
    /// [`Watches::forget`]. Any other watch is forgotten.
    pub fn cancel(&mut self, session: SessionId, watch: WatchId) -> Option<WatchState> {
        let index = self.find(session, watch)?;
        let state = self.list[index].state;
        match state {
            WatchState::Running => self.list[index].state = WatchState::Cancelling,
            WatchState::Cancelling | WatchState::Ended(_) => {
                let _ended_watch = self.list.remove(index);
            }
        }
        Some(state)
    }

    /// Forgets the watch `watch` of `session`, which does not run on the host: the host refused
    /// it, or replied to its cancel.
    pub fn forget(&mut self, session: SessionId, watch: WatchId) {
        if let Some(index) = self.find(session, watch) {
            let _forgotten_watch = self.list.remove(index);
        }
    }

    fn find(&self, session: SessionId, watch: WatchId) -> Option<usize> {
        let found = |record: &WatchRecord| record.session == session && record.watch == watch;
        self.list.iter().position(found)
    }
}

#[cfg(test)]
mod tests {
    extern crate alloc;

    use alloc::vec::Vec;

    use super::*;
    use crate::wait::tests::{ONE, TWO};

    impl List for Vec<WatchRecord> {
        fn push(&mut self, record: WatchRecord) -> Result<(), OutOfMemory> {
            Vec::push(self, record);
            Ok(())
        }

        fn remove(&mut self, index: usize) -> Option<WatchRecord> {
            (index < self.len()).then(|| Vec::swap_remove(self, index))
        }
    }

    #[test]
    fn a_watch_runs_until_its_event_and_ends_once() {
        let mut watches = Watches::new(Vec::new());
        let first = watches.start(ONE).unwrap();
        let second = watches.start(ONE).unwrap();
        assert_ne!(first, second);
        watches.fired(ONE, first, Err(Errno::EIO));
        watches.fired(TWO, second, Ok(()));
        let failed = WatchState::Ended(Err(Errno::EIO));
        assert_eq!(watches.state(ONE, first), Some(failed));
        assert_eq!(watches.state(ONE, second), Some(WatchState::Running));
        assert_eq!(watches.cancel(ONE, first), Some(failed));
        assert_eq!(
            watches.state(ONE, first),
            None,
            "an ended watch is forgotten"
        );
        assert_eq!(watches.cancel(ONE, second), Some(WatchState::Running));
        watches.fired(ONE, second, Ok(()));
        let cancelling = Some(WatchState::Cancelling);
        assert_eq!(watches.state(ONE, second), cancelling, "the cancel goes on");
        watches.lose(&Loss::Device);
        assert_eq!(watches.state(ONE, second), cancelling, "its reply comes");
        watches.forget(ONE, second);
        assert_eq!(watches.state(ONE, second), None);
    }

    #[test]
    fn an_id_of_a_watch_that_the_guest_has_is_never_given_twice() {
        let mut watches = Watches::new(Vec::new());
        watches.next = u32::MAX;
        let last = watches.start(ONE).unwrap();
        assert_eq!(last, WatchId(u32::MAX));
        assert_eq!(watches.start(ONE), Ok(WatchId(0)));
        let _state_before_the_cancel = watches.cancel(ONE, WatchId(0));
        watches.next = u32::MAX;
        assert_eq!(
            watches.start(ONE),
            Ok(WatchId(1)),
            "{last} runs, 0 is cancelling"
        );
        assert_eq!(watches.start(TWO), Ok(WatchId(2)));
    }

    #[test]
    fn a_lost_session_ends_its_watches_with_ecanceled() {
        let mut watches = Watches::new(Vec::new());
        let (one, two) = (watches.start(ONE).unwrap(), watches.start(TWO).unwrap());
        let ended = WatchState::Ended(Err(Errno::ECANCELED));
        watches.lose(&Loss::Session {
            session: ONE,
            reason: Errno::ECANCELED,
        });
        assert_eq!(watches.state(ONE, one), Some(ended));
        assert_eq!(watches.state(TWO, two), Some(WatchState::Running));
        watches.lose(&Loss::Device);
        assert_eq!(watches.state(TWO, two), Some(ended));
    }
}
