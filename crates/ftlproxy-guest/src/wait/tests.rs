// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

extern crate alloc;

use alloc::vec;
use alloc::vec::Vec;
use core::cell::Cell;

use ftlproxy_core::driver::FOREVER;
use ftlproxy_wire::session::{Compare, ObjectId};

use super::*;
use crate::Fault;

pub(super) const ONE: SessionId = SessionId(1);
pub(super) const TWO: SessionId = SessionId(2);

struct Value<'a>(&'a Cell<u64>);

impl UserMemory for Value<'_> {
    fn read(&mut self, _addr: u64, bytes: &mut [u8]) -> Result<(), Fault> {
        bytes.copy_from_slice(self.0.get().as_bytes());
        Ok(())
    }

    fn write(&mut self, _addr: u64, _bytes: &[u8]) -> Result<(), Fault> {
        Err(Fault)
    }

    fn accessible(&self, _addr: u64, _len: usize) -> Result<(), Fault> {
        Ok(())
    }
}

struct Unreadable;

impl UserMemory for Unreadable {
    fn read(&mut self, _addr: u64, _bytes: &mut [u8]) -> Result<(), Fault> {
        Err(Fault)
    }

    fn write(&mut self, _addr: u64, _bytes: &[u8]) -> Result<(), Fault> {
        Err(Fault)
    }

    fn accessible(&self, _addr: u64, _len: usize) -> Result<(), Fault> {
        Err(Fault)
    }
}

type Sleep = (u64, Option<WatchState>, Slept);

struct Fake<'a> {
    value: &'a Cell<u64>,
    opened: Option<SessionId>,
    mapped: Option<(SessionObject, u64)>,
    case: Case,
    started: Vec<Target>,
    state: Option<WatchState>,
    slept: usize,
    cancelled: Vec<WatchId>,
}

impl Waits for Fake<'_> {
    fn opened(&mut self) -> Result<Option<SessionId>, Errno> {
        Ok(self.opened)
    }

    fn woken(&mut self) -> u64 {
        0
    }

    fn sleep(&mut self, _seen: u64, _ticks: u64) -> Slept {
        let (value, state, slept) = self.case.sleeps.remove(0);
        self.slept += 1;
        self.value.set(value);
        self.state = state.or(self.state);
        slept
    }

    fn ticks(&mut self, _timeout: i64, _absolute: bool) -> u64 {
        unreachable!("the caller converts the timeout")
    }

    fn mapped(&mut self, _addr: u64) -> Option<(SessionObject, u64)> {
        self.mapped
    }

    fn watch(&mut self, target: Target) -> Result<WatchId, Errno> {
        let refusal = match target {
            Target::Value { .. } => self.case.refusal,
            Target::Queue { .. } => self.case.queue_refusal,
        };
        if let Some(refusal) = refusal {
            if let Some(value) = self.case.brought_back {
                self.value.set(value);
            }
            return Err(refusal);
        }
        self.started.push(target);
        if let Target::Value { .. } = target {
            self.state = Some(WatchState::Running);
        }
        Ok(WatchId(u32::try_from(self.started.len()).unwrap()))
    }

    fn state(&mut self, _session: SessionId, watch: WatchId) -> Option<WatchState> {
        let index = usize::try_from(watch.0 - 1).unwrap();
        match self.started[index] {
            Target::Value { .. } => {
                let later = &self.started[index + 1..];
                let latest = !later.iter().any(|t| matches!(t, Target::Value { .. }));
                assert!(latest, "{watch} is the latest watch of the value");
                self.state
            }
            Target::Queue { .. } => {
                let ended = self.case.queue_ends_after;
                Some(if ended.is_some_and(|after| self.slept >= after) {
                    WatchState::Ended(Err(Errno::EIO))
                } else {
                    WatchState::Running
                })
            }
        }
    }

    fn cancel(&mut self, _session: SessionId, watch: WatchId) {
        self.cancelled.push(watch);
    }
}

struct Ran {
    result: Result<(), Errno>,
    started: Vec<Target>,
    cancelled: Vec<WatchId>,
    left: usize,
}

const EQUAL_1: Condition = Condition {
    value: 1,
    mask: u64::MAX,
    compare: Compare::Equal,
};

struct Case {
    object_session: Option<SessionId>,
    queue: Option<QueueId>,
    refusal: Option<Errno>,
    queue_refusal: Option<Errno>,
    brought_back: Option<u64>,
    queue_ends_after: Option<usize>,
    sleeps: Vec<Sleep>,
    ticks: u64,
}

impl Case {
    fn new(object_session: Option<SessionId>, sleeps: Vec<Sleep>, ticks: u64) -> Case {
        Case {
            object_session,
            queue: Some(QUEUE),
            refusal: None,
            queue_refusal: None,
            brought_back: None,
            queue_ends_after: None,
            sleeps,
            ticks,
        }
    }

    fn run(self) -> Ran {
        let value = Cell::new(0);
        let (queue, ticks) = (self.queue, self.ticks);
        let mut fake = Fake {
            value: &value,
            opened: Some(ONE),
            mapped: self.object_session.map(|session| (object(session), 8)),
            case: self,
            started: Vec::new(),
            state: None,
            slept: 0,
            cancelled: Vec::new(),
        };
        let result = wait(&mut fake, &mut Value(&value), 0x1000, EQUAL_1, queue, ticks);
        Ran {
            result,
            left: fake.case.sleeps.len(),
            started: fake.started,
            cancelled: fake.cancelled,
        }
    }
}

const QUEUE: QueueId = QueueId::new(3).unwrap();

fn object(session: SessionId) -> SessionObject {
    SessionObject {
        session,
        object: ObjectId::new(5).unwrap(),
    }
}

const ON_QUEUE: Target = Target::Queue {
    session: ONE,
    queue: QUEUE,
};

fn on_value(session: SessionId, queue: Option<QueueId>) -> Target {
    Target::Value {
        object: object(session),
        offset: 8,
        condition: EQUAL_1,
        queue,
    }
}

#[test]
fn a_wait_refuses_an_address_off_the_alignment_of_the_value_before_it_reads_or_watches() {
    let value = Cell::new(0);
    let mut fake = Fake {
        value: &value,
        opened: Some(ONE),
        mapped: Some((object(ONE), 12)),
        case: Case::new(Some(ONE), vec![], FOREVER),
        started: Vec::new(),
        state: None,
        slept: 0,
        cancelled: Vec::new(),
    };
    let addr = 0x1004;
    let result = wait(
        &mut fake,
        &mut Unreadable,
        addr,
        EQUAL_1,
        Some(QUEUE),
        FOREVER,
    );
    assert_eq!(result, Err(Errno::EINVAL), "not EFAULT of a read");
    assert!(fake.started.is_empty(), "no watch");
}

#[test]
fn a_wait_ends_on_its_comparison_its_signal_or_its_timeout_in_this_order() {
    let woken = Slept::Woken { left: 5 };
    let interrupted = Slept::Interrupted(Errno::EINTR);
    let ran = Case::new(None, vec![(1, None, interrupted)], FOREVER).run();
    assert_eq!(ran.result, Ok(()), "the comparison comes first");
    let sleeps = vec![(0, None, woken), (0, None, interrupted)];
    let ran = Case::new(None, sleeps, 9).run();
    assert_eq!(ran.result, Err(Errno::EINTR));
    let ran = Case::new(None, vec![(0, None, Slept::TimedOut)], 9).run();
    assert_eq!(ran.result, Err(Errno::ETIME));
    assert_eq!(ran.started, [ON_QUEUE], "no mapping, a watch of the queue");
    let ran = Case::new(Some(ONE), vec![], 0).run();
    assert_eq!(ran.result, Err(Errno::ETIME));
    assert_eq!(
        ran.started,
        [ON_QUEUE],
        "a poll starts no watch of the value"
    );
    assert_eq!(ran.cancelled, [WatchId(1)]);
    let without_queue = Case {
        queue: None,
        ..Case::new(None, vec![(0, None, Slept::TimedOut)], 9)
    };
    let ran = without_queue.run();
    assert_eq!(ran.result, Err(Errno::ETIME));
    assert!(ran.started.is_empty(), "nothing to watch");
}

#[test]
fn a_watch_that_failed_ends_the_wait_before_its_timeout() {
    let failed = Some(WatchState::Ended(Err(Errno::EIO)));
    let ran = Case::new(Some(ONE), vec![(0, failed, Slept::TimedOut)], 9).run();
    assert_eq!(ran.result, Err(Errno::EIO));
    assert_eq!(
        ran.started,
        [on_value(ONE, Some(QUEUE))],
        "the watch of the value fails once the queue of the file ends"
    );
    assert_eq!(ran.cancelled, [WatchId(1)]);
}

#[test]
fn a_watch_that_fired_on_a_value_the_guest_does_not_have_starts_again() {
    let fired = Some(WatchState::Ended(Ok(())));
    let woken = Slept::Woken { left: 5 };
    let sleeps = vec![(0, fired, woken), (1, fired, woken)];
    let ran = Case::new(Some(TWO), sleeps, FOREVER).run();
    assert_eq!(ran.result, Ok(()));
    let on_value = on_value(TWO, None);
    assert_eq!(
        ran.started,
        [ON_QUEUE, on_value, on_value],
        "the queue is of another session"
    );
    assert_eq!(ran.cancelled, [WatchId(2), WatchId(1), WatchId(3)]);
    assert_eq!(ran.left, 0);
}

#[test]
fn a_watch_that_the_host_refuses_fails_the_wait() {
    let refused = Case {
        refusal: Some(Errno::ENOENT),
        ..Case::new(Some(ONE), vec![(0, None, Slept::TimedOut)], FOREVER)
    };
    let ran = refused.run();
    assert_eq!(ran.result, Err(Errno::ENOENT));
    assert!(ran.started.is_empty() && ran.cancelled.is_empty());
    assert_eq!(ran.left, 1, "no sleep");
}

#[test]
fn a_queue_that_ended_fails_the_wait_after_its_comparison_and_its_signal() {
    let woken = Slept::Woken { left: 5 };
    let ended = |object_session, value, slept, ticks| Case {
        queue_ends_after: Some(1),
        ..Case::new(object_session, vec![(value, None, slept)], ticks)
    };
    for object_session in [Some(TWO), None] {
        let ran = ended(object_session, 0, woken, FOREVER).run();
        assert_eq!(ran.result, Err(Errno::EIO), "{object_session:?}");
        assert_eq!(ran.left, 0);
    }
    let ran = ended(None, 1, woken, FOREVER).run();
    assert_eq!(ran.result, Ok(()), "the comparison comes first");
    let ran = ended(None, 0, Slept::Interrupted(Errno::EINTR), FOREVER).run();
    assert_eq!(ran.result, Err(Errno::EINTR), "the signal comes second");
    let ran = ended(None, 0, Slept::TimedOut, 9).run();
    assert_eq!(ran.result, Err(Errno::EIO), "the timeout comes last");
    let cancelled = Some(WatchState::Ended(Err(Errno::ECANCELED)));
    let both = Case {
        queue_ends_after: Some(1),
        ..Case::new(Some(TWO), vec![(0, cancelled, woken)], FOREVER)
    };
    assert_eq!(both.run().result, Err(Errno::EIO), "the queue comes first");
}

#[test]
fn a_queue_that_ended_before_fails_even_a_poll_after_its_comparison() {
    let poll = |brought_back| Case {
        queue_refusal: Some(Errno::EIO),
        brought_back,
        ..Case::new(Some(ONE), vec![], 0)
    };
    let ran = poll(None).run();
    assert_eq!(ran.result, Err(Errno::EIO));
    assert!(ran.started.is_empty() && ran.cancelled.is_empty());
    let ran = poll(Some(1)).run();
    assert_eq!(ran.result, Ok(()), "the value that came back first holds");
}
