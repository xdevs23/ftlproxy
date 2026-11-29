// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

#[cfg(doc)]
use super::Visitor;
use super::{Rule, Walk};

/// How the work submitted in a VM makes known that it completed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Completion {
    /// It signals syncobjs and user fences.
    Syncobj,
    /// It writes user fences only, and its submissions cannot signal syncobjs.
    UserFence,
}

/// The state that a driver has for a queue between the call that creates it and the calls that
/// submit work to it.
///
/// A visitor that tracks the queues of its calls stores it with the queue and hands it back in the
/// [`Queue`]. The visitor does not use the word: the walk of the call that creates the queue gives
/// it one, and only the walks of the driver read it, each through a type of the driver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DriverQueueState(u32);

impl DriverQueueState {
    /// The state of a driver, stored as the word `word`.
    #[must_use]
    pub const fn new(word: u32) -> DriverQueueState {
        DriverQueueState(word)
    }

    /// The word of the driver.
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }
}

/// A queue, as a visitor that tracks the queues of a call has it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Queue {
    /// The state that the driver set for the queue when the call created it.
    pub state: DriverQueueState,
    /// How the work of the VM of the queue makes known that it completed.
    pub completion: Completion,
}

/// What a sync entry of a submission does with its syncobj.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncUse {
    /// The submission waits for it before it runs.
    Wait,
    /// The submission signals it when it completes.
    Signal,
}

/// Work that a call submits, with the sync entries that it waits for and signals. The ids of its
/// queues are the ones of the call, before a visitor of [`Visitor::names`] handled them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubmittedWork {
    /// Batch buffers on the queue `queue`. A user fence of their sync entries is an address
    /// of the VM, which the GPU writes.
    Exec {
        /// The id of the queue.
        queue: u32,
        /// How the work of the VM of the queue completes, if the visitor tracks the queue.
        completion: Option<Completion>,
        /// Whether the work writes the user fences of the sync entries when it completes, if the
        /// walk can tell. The driver may ignore an exec that runs no batch buffers.
        writes_user_fences: Option<bool>,
    },
    /// Binds on the bind queue `queue`, or on the default one of the VM. A user fence of their
    /// sync entries is an address in the memory of the caller, which the callee writes.
    Bind {
        /// The id of the queue, if not the default one.
        queue: Option<u32>,
        /// How the work of the VM completes, if the visitor tracks the VM.
        completion: Option<Completion>,
        /// Whether the call has no operations, so that it only signals.
        empty: bool,
    },
}

/// The walk of the sync entries of a submission, through which a host adds signals of its own.
pub trait Syncs: Walk {
    /// The entry that makes the submission signal `signal` when it completes.
    fn signal(signal: Signal) -> Self::Struct;

    /// The entry that makes the submission wait for point `point` of the timeline of the
    /// queue `queue` on the host before it runs. The host finds the timeline by the id of the
    /// queue, which the entry has in the place of the handle of a timeline syncobj.
    fn wait_on_queue(queue: u32, point: u64) -> Self::Struct;

    /// # Errors
    ///
    /// Fails with the rule that the entry breaks.
    fn check(s: &Self::Struct, work: SubmittedWork) -> Result<(), &'static dyn Rule>;
}

/// What a submission signals when it completes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    /// Point `point` of the timeline syncobj `handle`.
    Timeline {
        /// The handle of the syncobj.
        handle: u32,
        /// The point.
        point: u64,
    },
    /// The user fence that writes `value` to `addr` in the memory of the caller, for a
    /// [`SubmittedWork::Bind`].
    UserFence {
        /// The address.
        addr: u64,
        /// The value.
        value: u64,
    },
}
