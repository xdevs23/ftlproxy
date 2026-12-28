// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use super::{Field, Rule, Visitor, Walk};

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

impl SubmittedWork {
    /// The queue on which the binds run, for binds into a VM whose work signals syncobjs. `None`
    /// for an exec, for binds into a VM whose work writes user fences only and for binds into a VM
    /// that the visitor does not track.
    #[must_use]
    pub fn syncobj_bind_queue(self) -> Option<BindQueue> {
        match self {
            SubmittedWork::Bind {
                queue,
                completion: Some(Completion::Syncobj),
                ..
            } => Some(queue.map_or(BindQueue::Default, BindQueue::Named)),
            SubmittedWork::Bind { .. } | SubmittedWork::Exec { .. } => None,
        }
    }
}

/// The queue on which binds run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BindQueue {
    /// The queue with this id.
    Named(u32),
    /// The default bind queue of the VM.
    Default,
}

/// The walk of the sync entries in one array of a submission.
pub trait Syncs: Walk {
    /// How many entries the driver accepts in the array, if it limits that number.
    const MAX_ENTRIES: Option<u32>;

    /// # Errors
    ///
    /// Fails with the rule that the entry breaks.
    fn check(s: &Self::Struct, work: SubmittedWork) -> Result<(), &'static dyn Rule>;
}

/// The walk of an array with entries that the submission waits for before it runs.
pub trait WaitSyncs: Syncs {
    /// The entry that makes the submission wait for point `point` of the timeline of the
    /// queue `queue` on the host before it runs. The host finds the timeline by the id of the
    /// queue, which the entry has in the place of the handle of a timeline syncobj.
    fn wait_on_queue(queue: u32, point: u64) -> Self::Struct;
}

/// The walk of an array with entries that the submission signals when it completes.
pub trait SignalSyncs: Syncs {
    /// The entry that makes the submission signal `signal` when it completes.
    ///
    /// # Errors
    ///
    /// Fails with the rule that an entry for `signal` breaks.
    fn signal(signal: Signal) -> Result<Self::Struct, &'static dyn Rule>;
}

/// An array of sync entries in the argument struct of a submission.
pub struct SyncArray<'a> {
    /// The address of the first entry.
    pub ptr: &'a mut u64,
    /// The number of entries.
    pub count: &'a mut u32,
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

/// A submission whose arguments are a pointer-array of tagged records (`*const *const Record`),
/// where some records carry synchronization entries and others carry submission payloads.
pub trait RecordList {
    /// One record in the submission.
    type Record: Field;

    /// One entry in a synthesized queue-wait record.
    type WaitEntry: Field;

    /// One entry in a synthesized completion-signal record.
    type SignalEntry: Field;

    /// Whether `record` carries synchronization entries rather than submission payload.
    fn is_sync(record: &Self::Record) -> bool;

    /// Walks `record` with `v`. For a non-sync record this walks its payload, handles, and
    /// placements; for a sync record this visits each sync entry via [`Visitor::syncobj`] (user
    /// fences are not used in record-list submissions).
    ///
    /// # Errors
    ///
    /// Fails with the error that the visitor returns.
    fn walk_record<V: Visitor>(
        record: &mut Self::Record,
        v: &mut V,
        work: SubmittedWork,
    ) -> Result<(), V::Error>;

    /// The payload pointer field of `record`.
    fn payload_ptr(record: &mut Self::Record) -> &mut u64;

    /// A wait record pointing to `count` [`Self::WaitEntry`] entries.
    fn wait_record(count: u32) -> Self::Record;

    /// A wait entry for `point` on the timeline of `queue`, with `queue` in place of the syncobj
    /// handle for the host to translate.
    fn wait_entry(queue: u32, point: u64) -> Self::WaitEntry;

    /// A signal record and its [`Self::SignalEntry`] payload that makes the submission signal
    /// `signal` when it completes.
    fn signal_record(signal: Signal) -> (Self::Record, Self::SignalEntry);
}
