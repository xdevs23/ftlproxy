// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The meaning of ioctl argument fields, written once per struct and read by generic visitors.
//!
//! A [`Walk`] describes one argument struct. It hands every field to a [`Visitor`] as a typed
//! field kind, in a fixed order, and works out with plain code what a field means, for example
//! that a pointer is an array only when a count is above 1. A visitor has the logic of one side,
//! such as marshalling in the guest or checking on the host, and handles every struct through the
//! same field kinds. An [`Ioctl`] ties an ioctl command to the walk of its argument struct, and a
//! driver crate lists its ioctls in a [`Registry`].
//!
//! The bytes behind the pointers of a call travel as segments, one per pointer field, in the order
//! of the walk: a blob, a reported field or an array as its bytes, an extension chain as its links
//! one after the other, the sync entries of a submission as an array. The structs of an array, of
//! a chain and of the sync entries are walked after the segment that contains them.

mod bind;
mod bits;
mod fact;
mod feature;
mod field;
mod name;
mod partial;
mod payload;
#[cfg(test)]
pub(crate) mod recorder;
mod registry;
mod report;
mod rule;
mod submit;
mod visitor;

pub use bind::{Backing, Binding, BoundObject, CallerMemory, CallerSpan, MemoryObject};
pub use bits::{FlagWord, report_bits};
pub use fact::{DeviceFact, FactObject, ObjectFact};
pub use feature::Feature;
pub use field::{Dir, Field, Link, Walk};
pub use name::{NO_FILE, Name, Residence, VmRef};
pub use partial::PartialVisitor;
pub use payload::PayloadWalk;
pub use registry::{ArgumentSize, Ioctl, Operation, Registry, UnacceptedLength, WalkError};
pub use report::{Fit, Report};
pub use rule::{LengthOverflow, Rule};
pub use submit::{
    BindQueue, Completion, DriverQueueState, Queue, RecordList, Signal, SignalSyncs, SubmittedWork,
    SyncArray, SyncUse, Syncs, WaitSyncs,
};
pub use visitor::Visitor;
