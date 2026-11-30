// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The waits for user fences, which the guest runs itself.
//!
//! A wait sleeps until a `u64` in the memory of the caller compares with a value as it asks, its
//! timeout passes or a signal arrives. The guest reads the value from the memory of the caller.
//! While the comparison does not hold, a watch on the host compares the value in the object that
//! the address maps, and fires once the work of the GPU made it hold. Its event comes after the
//! backend brought what the work wrote back to the guest, and wakes the wait, which reads the value
//! again. A wait that specifies a queue fails with `EIO` once the queue no longer runs work, as the
//! driver fails it, which a watch on the host reports: the watch of the value, or a watch of the
//! queue. [`wait`] runs a wait over [`Waits`], which the module implements.
//!
//! [`Watches`] has the watches of the waits of a link, by their session and their id, which the
//! guest chooses. A watch runs from its start until its event or its cancel. The id of a cancelled
//! watch is not given again before the reply to the cancel arrives, after which the host reports
//! nothing more of the watch.

use ftlproxy_core::driver::Condition;
use ftlproxy_wire::session::{QueueId, Watch, WatchId};
use ftlproxy_wire::{Errno, SessionId, SessionObject};
use zerocopy::IntoBytes;

use crate::UserMemory;

mod link_watches;
mod next_step;

pub use link_watches::{List, WatchRecord, WatchState, Watches};
use next_step::{Slot, Step, Watching, step};

/// How a sleep of a wait ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slept {
    /// A wake ended it, with `left` ticks of it left.
    Woken {
        /// The ticks left.
        left: u64,
    },
    /// Its ticks passed.
    TimedOut,
    /// A signal ended it, which fails the wait with the error number.
    Interrupted(Errno),
}

/// A watch to start on the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// Until `condition` holds for the `u64` at `offset` in `object`.
    Value {
        /// The object.
        object: SessionObject,
        /// The offset of the `u64` in the object.
        offset: u64,
        /// The condition.
        condition: Condition,
        /// The queue of the session of the object whose end fails the watch with `EIO`, if
        /// any.
        queue: Option<QueueId>,
    },
    /// Until the queue `queue` of `session` no longer runs work, which fails the watch with
    /// `EIO`.
    Queue {
        /// The session.
        session: SessionId,
        /// The queue.
        queue: QueueId,
    },
}

impl Target {
    /// The session that runs the watch.
    #[must_use]
    pub fn session(&self) -> SessionId {
        match self {
            Target::Value { object, .. } => object.session,
            Target::Queue { session, .. } => *session,
        }
    }
}

/// What a wait needs from the module: the session of its file, the wakes and the sleeps of the
/// waits of the link, the objects that the mappings of the caller map, and the watches on the
/// host.
pub trait Waits {
    /// # Errors
    ///
    /// Fails with `ECANCELED` for a file whose session ended.
    fn opened(&mut self) -> Result<Option<SessionId>, Errno>;

    /// The number of wakes of the waits so far, wrapping, which [`Waits::sleep`] compares with.
    fn woken(&mut self) -> u64;

    /// Sleeps for `ticks` at most, or until a wake or a signal for
    /// [`FOREVER`](ftlproxy_core::driver::FOREVER). A wake after the number of wakes was `seen` ends
    /// the sleep at once.
    fn sleep(&mut self, seen: u64, ticks: u64) -> Slept;

    /// The ticks of a sleep until `timeout`, which is positive: nanoseconds from now, or the time
    /// of the monotonic clock in nanoseconds if `absolute`.
    fn ticks(&mut self, timeout: i64, absolute: bool) -> u64;

    /// The object that a mapping of the caller maps at `addr`, or the object of memory of the
    /// caller that the file maps in place of the memory at `addr`, and the offset of `addr` in it,
    /// if the object has the value there, as [`Watch::fits`] checks. The object is the host object
    /// in the session of the file if it has one there, and else one in another session that the
    /// host has, as an object that files share has.
    ///
    /// The backend brings what work wrote into an object of memory of the caller back while the
    /// process may read the memory: the hold of the session removes the mappings of objects of
    /// the device only, so the process may see the value before the other bytes of the work.
    fn mapped(&mut self, addr: u64) -> Option<(SessionObject, u64)>;

    /// # Errors
    ///
    /// Fails with the error of the host, or of a signal that ended the wait for the reply.
    fn watch(&mut self, target: Target) -> Result<WatchId, Errno>;

    /// Where the watch `watch` of `session` is, if the guest has it.
    fn state(&mut self, session: SessionId, watch: WatchId) -> Option<WatchState>;

    /// Ends the watch `watch` of `session`, which the wait needs no more. A watch that runs is
    /// cancelled on the host, without a wait for the reply.
    fn cancel(&mut self, session: SessionId, watch: WatchId);
}

/// # Errors
///
/// Fails with `EINVAL`, `EFAULT`, the error of a signal, `EIO`, the error of a watch, or `ETIME`.
pub fn wait<W: Waits + ?Sized, M: UserMemory + ?Sized>(
    waits: &mut W,
    memory: &mut M,
    addr: u64,
    condition: Condition,
    queue: Option<QueueId>,
    mut ticks: u64,
) -> Result<(), Errno> {
    if !addr.is_multiple_of(Watch::VALUE_LEN) {
        return Err(Errno::EINVAL);
    }
    let opened = waits.opened()?;
    let mapped = waits.mapped(addr);
    let own = |object: SessionObject| opened == Some(object.session);
    let value_watches_queue = ticks > 0 && mapped.is_some_and(|(object, _)| own(object));
    let value = mapped.map(|(object, offset)| Target::Value {
        object,
        offset,
        condition,
        queue: queue.filter(|_| own(object)),
    });
    let queue = (opened.zip(queue).filter(|_| !value_watches_queue))
        .map(|(session, queue)| Target::Queue { session, queue });
    let (mut queue, mut value) = (queue.map(Watching::new), value.map(Watching::new));
    let mut interrupted = None;
    let result = loop {
        let seen = waits.woken();
        let mut current = 0u64;
        if memory.read(addr, current.as_mut_bytes()).is_err() {
            break Err(Errno::EFAULT);
        }
        let (on_queue, on_value) = (
            Watching::watched(queue.as_ref(), waits),
            Watching::watched(value.as_ref(), waits),
        );
        match step(
            condition.holds(current),
            interrupted,
            on_queue,
            on_value,
            ticks,
        ) {
            Step::End(result) => break result,
            Step::Watch(slot) => {
                let watching = match slot {
                    Slot::Queue => &mut queue,
                    Slot::Value => &mut value,
                };
                if let Some(watching) = watching {
                    watching.start(waits);
                }
            }
            Step::Sleep => match waits.sleep(seen, ticks) {
                Slept::Woken { left } => ticks = left,
                Slept::TimedOut => ticks = 0,
                Slept::Interrupted(errno) => interrupted = Some(errno),
            },
        }
    };
    for mut watching in [queue, value].into_iter().flatten() {
        watching.cancel(waits);
    }
    result
}

#[cfg(test)]
mod tests;
