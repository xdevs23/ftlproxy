// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use ftlproxy_wire::session::WatchId;
use ftlproxy_wire::{Errno, SessionId};

use super::{FileWatches, Polled, Readiness};
use crate::wait::WatchState;

const SESSION: SessionId = SessionId(4);

#[derive(Default)]
struct HostFiles {
    refused: Option<Errno>,
    running: BTreeMap<(SessionId, WatchId), WatchState>,
    started: u32,
    cancelled: Vec<(SessionId, WatchId)>,
}

impl HostFiles {
    fn end(&mut self, watch: u32, result: Result<(), Errno>) {
        let state = self.running.get_mut(&(SESSION, WatchId(watch))).unwrap();
        *state = WatchState::Ended(result);
    }
}

impl FileWatches for HostFiles {
    fn watch_file(&mut self, session: SessionId) -> Result<WatchId, Errno> {
        if let Some(errno) = self.refused {
            return Err(errno);
        }
        self.started += 1;
        let watch = WatchId(self.started);
        let earlier = self.running.insert((session, watch), WatchState::Running);
        assert_eq!(earlier, None);
        Ok(watch)
    }

    fn state(&mut self, session: SessionId, watch: WatchId) -> Option<WatchState> {
        self.running.get(&(session, watch)).copied()
    }

    fn cancel(&mut self, session: SessionId, watch: WatchId) {
        assert!(self.running.remove(&(session, watch)).is_some());
        self.cancelled.push((session, watch));
    }
}

#[test]
fn a_file_is_ready_for_one_poll_once_its_watch_ends() {
    let (mut readiness, mut host) = (Readiness::default(), HostFiles::default());
    assert_eq!(readiness.poll(SESSION, &mut host), Polled::Pending);
    assert_eq!(readiness.poll(SESSION, &mut host), Polled::Pending);
    assert_eq!(host.started, 1, "one watch runs");
    host.end(1, Ok(()));
    assert_eq!(readiness.poll(SESSION, &mut host), Polled::Data);
    assert_eq!(host.cancelled, [(SESSION, WatchId(1))]);
    assert_eq!(readiness.poll(SESSION, &mut host), Polled::Pending);
    assert_eq!(host.started, 2, "the next poll watches again");
}

#[test]
fn a_watch_that_fails_breaks_the_file_for_one_poll() {
    let (mut readiness, mut host) = (Readiness::default(), HostFiles::default());
    assert_eq!(readiness.poll(SESSION, &mut host), Polled::Pending);
    host.end(1, Err(Errno::EIO));
    assert_eq!(readiness.poll(SESSION, &mut host), Polled::Broken);
    assert_eq!(host.cancelled, [(SESSION, WatchId(1))]);
    assert_eq!(readiness.poll(SESSION, &mut host), Polled::Pending);
}

#[test]
fn a_watch_that_does_not_start_breaks_the_file_until_one_starts() {
    let (mut readiness, mut host) = (Readiness::default(), HostFiles::default());
    host.refused = Some(Errno::ECANCELED);
    assert_eq!(readiness.poll(SESSION, &mut host), Polled::Broken);
    assert_eq!(readiness.poll(SESSION, &mut host), Polled::Broken);
    host.refused = None;
    assert_eq!(readiness.poll(SESSION, &mut host), Polled::Pending);
}

#[test]
fn the_end_of_the_file_cancels_the_watch_that_runs_and_no_other() {
    let (mut readiness, mut host) = (Readiness::default(), HostFiles::default());
    readiness.end(&mut host);
    assert_eq!(host.cancelled, []);
    assert_eq!(readiness.poll(SESSION, &mut host), Polled::Pending);
    readiness.end(&mut host);
    readiness.end(&mut host);
    assert_eq!(host.cancelled, [(SESSION, WatchId(1))]);
}
