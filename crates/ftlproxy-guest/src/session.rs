// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The sessions of a link, and the session of each guest file, as the guest learns of them from
//! replies and events.
//!
//! A file opens its session on its first call that crosses to the host, so that opens that only
//! probe a node leave no state on the host. Two calls of one file may each open a session at the
//! same time: the first to return becomes the session of the file, and the other is closed again.
//!
//! [`Sessions`] has every session that the host opened on a link and that the guest has not closed
//! yet, each open or lost. A session that the host loses is lost for good, because the objects of
//! its file are gone with it: the calls of the file fail with `ECANCELED`, the error number of the
//! forwarder for a device that is gone. The guest still closes a lost session, which frees what the
//! backend has for it.

use ftlproxy_wire::{Errno, Loss, OutOfMemory, SessionId};

/// Whether the host still has a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Liveness {
    /// The host has the session.
    Open,
    /// The host lost the session.
    Lost,
}

/// A map from session ids to their liveness, which the embedding provides: a red-black tree in
/// the module, a `BTreeMap` in tests.
pub trait SessionMap {
    /// The liveness of `session`, if the map has it.
    fn get(&self, session: SessionId) -> Option<Liveness>;

    /// # Errors
    ///
    /// Fails without memory for a new session.
    fn insert(&mut self, session: SessionId, liveness: Liveness) -> Result<(), OutOfMemory>;

    /// Removes `session`, and returns whether the map had it.
    fn remove(&mut self, session: SessionId) -> bool;

    /// Marks every session as lost.
    fn lose_all(&mut self);

    /// Removes every session.
    fn clear(&mut self);
}

/// The sessions that the host opened on one link, which the guest has not closed yet.
#[derive(Debug, Default)]
pub struct Sessions<M> {
    map: M,
    device_losses: u64,
}

impl<M: SessionMap> Sessions<M> {
    /// The sessions of a link that opened none yet, in `map`, which is empty.
    pub fn new(map: M) -> Self {
        Sessions {
            map,
            device_losses: 0,
        }
    }

    /// How often the host lost the device so far, which a request that opens a session records
    /// when it is sent.
    pub fn device_losses(&self) -> u64 {
        self.device_losses
    }

    /// # Errors
    ///
    /// Fails without room in the map.
    pub fn opened(&mut self, session: SessionId, sent: u64) -> Result<(), OutOfMemory> {
        let liveness = if sent == self.device_losses {
            Liveness::Open
        } else {
            Liveness::Lost
        };
        self.map.insert(session, liveness)
    }

    /// Applies `loss`, which the host sent. A session that the guest does not have is not one
    /// of its sessions any more, or never was, and stays unknown.
    pub fn apply(&mut self, loss: &Loss) {
        match loss {
            Loss::Session { session, .. } => {
                if self.map.get(*session).is_some() {
                    let _changed = self.map.insert(*session, Liveness::Lost);
                }
            }
            Loss::Device => {
                self.device_losses = self.device_losses.wrapping_add(1);
                self.map.lose_all();
            }
        }
    }

    /// # Errors
    ///
    /// Fails with `ECANCELED` unless the host has the session.
    pub fn check(&self, session: SessionId) -> Result<(), Errno> {
        match self.map.get(session) {
            Some(Liveness::Open) => Ok(()),
            Some(Liveness::Lost) | None => Err(Errno::ECANCELED),
        }
    }

    /// Whether the guest has not closed `session` yet, which the host opened, lost or not.
    pub fn has(&self, session: SessionId) -> bool {
        self.map.get(session).is_some()
    }

    /// Forgets `session`, which the guest closes, and returns whether the backend has it, so that
    /// the guest sends the close.
    pub fn close(&mut self, session: SessionId) -> bool {
        self.map.remove(session)
    }

    /// Forgets every session: the link went down, and with it everything the backend had.
    pub fn reset(&mut self) {
        self.map.clear();
    }
}

/// The session of one guest file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileSession {
    /// The file has made no call that crosses to the host.
    Unopened,
    /// The file has a session, which the host may have lost since.
    Open(SessionId),
    /// The file has no state that matches the host any more, because a call that changed it
    /// ended without its reply. Every later call fails with `ECANCELED`.
    Ended,
}

/// What becomes of a session that the host opened for a file.
#[derive(Debug, PartialEq, Eq)]
pub struct Opened {
    /// The session of the file.
    pub session: SessionId,
    /// A session that the file does not use, to close again.
    pub close: Option<SessionId>,
}

impl FileSession {
    /// Records `opened`, a session that the host opened for the file.
    pub fn opened(&mut self, opened: SessionId) -> Opened {
        match *self {
            FileSession::Unopened => {
                *self = FileSession::Open(opened);
                Opened {
                    session: opened,
                    close: None,
                }
            }
            FileSession::Open(session) => Opened {
                session,
                close: Some(opened),
            },
            FileSession::Ended => Opened {
                session: opened,
                close: Some(opened),
            },
        }
    }

    /// # Errors
    ///
    /// Fails with `ECANCELED` for a file whose session ended.
    pub fn current(self) -> Result<Option<SessionId>, Errno> {
        match self {
            FileSession::Unopened => Ok(None),
            FileSession::Open(session) => Ok(Some(session)),
            FileSession::Ended => Err(Errno::ECANCELED),
        }
    }

    /// Ends the state of the file, and returns the session to close.
    pub fn end(&mut self) -> Option<SessionId> {
        core::mem::replace(self, FileSession::Ended).close()
    }

    /// The session to close as the file closes.
    #[must_use]
    pub fn close(self) -> Option<SessionId> {
        match self {
            FileSession::Open(session) => Some(session),
            FileSession::Unopened | FileSession::Ended => None,
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::collections::BTreeMap;

    use super::*;

    const ONE: SessionId = SessionId(1);
    const TWO: SessionId = SessionId(2);

    impl SessionMap for BTreeMap<SessionId, Liveness> {
        fn get(&self, session: SessionId) -> Option<Liveness> {
            BTreeMap::get(self, &session).copied()
        }

        fn insert(&mut self, session: SessionId, liveness: Liveness) -> Result<(), OutOfMemory> {
            let _replaced = BTreeMap::insert(self, session, liveness);
            Ok(())
        }

        fn remove(&mut self, session: SessionId) -> bool {
            BTreeMap::remove(self, &session).is_some()
        }

        fn lose_all(&mut self) {
            for liveness in self.values_mut() {
                *liveness = Liveness::Lost;
            }
        }

        fn clear(&mut self) {
            BTreeMap::clear(self);
        }
    }

    fn sessions() -> Sessions<BTreeMap<SessionId, Liveness>> {
        Sessions::new(BTreeMap::new())
    }

    fn lost(session: SessionId) -> Loss {
        Loss::Session {
            session,
            reason: Errno::ECANCELED,
        }
    }

    #[test]
    fn a_file_opens_its_session_once() {
        let mut file = FileSession::Unopened;
        assert_eq!(file.close(), None);
        assert_eq!(
            file.opened(ONE),
            Opened {
                session: ONE,
                close: None
            }
        );
        assert_eq!(
            file.opened(TWO),
            Opened {
                session: ONE,
                close: Some(TWO)
            }
        );
        assert_eq!(file.close(), Some(ONE));
    }

    #[test]
    fn a_file_whose_state_ended_closes_its_session_and_makes_no_more_calls() {
        let mut file = FileSession::Unopened;
        let _opened_before_the_end = file.opened(ONE);
        assert_eq!(file.end(), Some(ONE));
        assert_eq!(file.current(), Err(Errno::ECANCELED));
        assert_eq!(file.end(), None);
        assert_eq!(file.close(), None);
        let opened = file.opened(TWO);
        assert_eq!(opened.close, Some(TWO));
    }

    #[test]
    fn a_lost_session_is_lost_for_good_and_still_closed() {
        let mut sessions = sessions();
        sessions.opened(ONE, 0).unwrap();
        sessions.opened(TWO, 0).unwrap();
        sessions.apply(&lost(ONE));
        assert_eq!(sessions.check(ONE), Err(Errno::ECANCELED));
        assert_eq!(sessions.check(TWO), Ok(()));
        assert!(sessions.has(ONE), "a lost session is the guest's to close");
        assert!(sessions.close(ONE));
        assert!(!sessions.has(ONE));
        assert!(!sessions.close(ONE), "a session is closed once");
        sessions.apply(&lost(ONE));
        assert_eq!(sessions.map.get(&ONE), None);
    }

    #[test]
    fn a_session_lost_before_its_file_has_it_is_lost() {
        let mut sessions = sessions();
        sessions.opened(ONE, 0).unwrap();
        sessions.apply(&lost(ONE));
        let mut file = FileSession::Unopened;
        let opened = file.opened(ONE);
        assert_eq!(sessions.check(opened.session), Err(Errno::ECANCELED));
    }

    #[test]
    fn a_lost_device_ends_every_session_and_the_sessions_that_open_across_it() {
        let mut sessions = sessions();
        sessions.opened(ONE, 0).unwrap();
        let sent = sessions.device_losses();
        sessions.apply(&Loss::Device);
        sessions.opened(TWO, sent).unwrap();
        assert_eq!(sessions.check(ONE), Err(Errno::ECANCELED));
        assert_eq!(sessions.check(TWO), Err(Errno::ECANCELED));
        let three = SessionId(3);
        sessions.opened(three, sessions.device_losses()).unwrap();
        assert_eq!(sessions.check(three), Ok(()));
    }

    #[test]
    fn a_link_that_goes_down_has_no_sessions_to_close() {
        let mut sessions = sessions();
        sessions.opened(ONE, 0).unwrap();
        sessions.reset();
        assert_eq!(sessions.check(ONE), Err(Errno::ECANCELED));
        assert!(!sessions.close(ONE));
    }
}
