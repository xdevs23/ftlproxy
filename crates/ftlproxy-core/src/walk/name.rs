// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use core::num::NonZeroU32;

use ftlproxy_wire::Errno;

use super::{Completion, DriverQueueState};

/// What a field refers to: an object that the callee has for the caller.
///
/// A name of a VM contains the error number with which the driver fails the call for a VM that
/// the caller lacks, since drivers differ in it. A field that refers to an object or a queue that
/// the caller lacks fails the call with `ENOENT`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Name {
    /// A new buffer object of `size` bytes, whose handle the callee writes.
    NewObject {
        /// The size of the object.
        size: u64,
        /// Where the forwarder stores the pages of the object.
        residence: Residence,
        /// The id of the VM that the object belongs to, the only one that may bind it, if any.
        vm: Option<NonZeroU32>,
        /// The error number for a `vm` that the caller lacks.
        unknown: Errno,
        /// The error number with which the driver refuses to export the object as a dma-buf, if
        /// it refuses.
        export_refused: Option<Errno>,
    },
    /// A buffer object that the call leaves open.
    Object,
    /// A buffer object that the call closes.
    ClosedObject,
    /// A VM that the call leaves in place.
    Vm {
        /// The error number for a VM that the caller lacks.
        unknown: Errno,
    },
    /// A new VM, whose id the callee writes.
    NewVm {
        /// How the work of its submissions makes known that it completed.
        completion: Completion,
    },
    /// A VM that the call destroys.
    ClosedVm {
        /// The error number for a VM that the caller lacks.
        unknown: Errno,
    },
    /// A VM whose attributes or faults the call reads or changes, without binding into it.
    VmAttributes {
        /// The error number for a VM that the caller lacks.
        unknown: Errno,
    },
    /// A new queue, whose id the callee writes.
    NewQueue {
        /// The id of the VM of the queue.
        vm: u32,
        /// The error number for a `vm` that the caller lacks.
        unknown: Errno,
        /// The state that the driver has for the queue, which the walks of the calls on the queue
        /// read.
        state: DriverQueueState,
    },
    /// A queue that the call leaves in place.
    Queue,
    /// A queue that the call destroys.
    ClosedQueue,
}

/// Where the forwarder stores the pages of a buffer object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Residence {
    /// In the RAM of the guest, which the host maps: memory that the CPU caches and that is
    /// coherent with the GPU.
    GuestRam,
    /// On the host only, such as memory of the device.
    Host,
}
