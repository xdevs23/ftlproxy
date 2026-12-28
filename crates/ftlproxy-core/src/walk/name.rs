// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use ftlproxy_wire::Errno;
use ftlproxy_wire::session::{SessionVm, VmId};

use super::{Completion, DriverQueueState};

/// What a field refers to: an object that the callee has for the caller.
///
/// A name of a VM or a queue contains the error number with which the driver fails the call for
/// one that the caller lacks, since drivers differ in it. A field that refers to an open object
/// that the caller lacks fails the call with `ENOENT`, and closing one fails with `EINVAL`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Name {
    /// A new buffer object of `size` bytes, whose handle the callee writes.
    NewObject {
        /// The size of the object.
        size: u64,
        /// Where the forwarder stores the pages of the object.
        residence: Residence,
        /// The VM that the object belongs to, the only one that may bind it, if any.
        vm: Option<VmRef>,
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
        /// The VM of the queue.
        vm: VmRef,
        /// The error number for a `vm` that the caller lacks.
        unknown: Errno,
        /// The state that the driver has for the queue, which the walks of the calls on the queue
        /// read.
        state: DriverQueueState,
    },
    /// A queue that the call leaves in place.
    Queue {
        /// The error number for a queue that the caller lacks.
        unknown: Errno,
    },
    /// A queue that the call destroys.
    ClosedQueue {
        /// The error number for a queue that the caller lacks.
        unknown: Errno,
    },
    /// An open file of a character device of the vendor for the GPU, by the file descriptor of the
    /// caller. The guest sends the session of the file in its place, and the host the descriptor
    /// of the host file of that session. A descriptor of any other file crosses as [`NO_FILE`].
    CharacterFile,
    /// A GPU of the host, by the id that its driver gives it. A call names only the GPU of the
    /// device: the host writes `absent` in place of any other, which the caller reads back.
    Gpu {
        /// The id that names no GPU.
        absent: u32,
    },
}

pub use ftlproxy_wire::NO_FILE;

/// Where the forwarder stores the pages of a buffer object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Residence {
    /// In the RAM of the guest, which the host maps: memory that the CPU caches and that is
    /// coherent with the GPU.
    GuestRam,
    /// On the host only, such as memory of the device.
    Host,
}

/// A VM that a field of a call names: one that an earlier ioctl of the file created, or the
/// implicit VM of the open DRM file, which the queues and the binds of a driver without VM ids use.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum VmRef {
    /// A VM that an earlier ioctl of the file created, by its id.
    Created(u32),
    /// The implicit VM that the open DRM file owns.
    OfFile,
}

impl VmRef {
    /// The VM of the session that the reference names: `None` for the id 0, which no driver
    /// gives a VM.
    #[must_use]
    pub const fn session_vm(self) -> Option<SessionVm> {
        match self {
            VmRef::Created(id) => match VmId::new(id) {
                Some(vm) => Some(SessionVm::Created(vm)),
                None => None,
            },
            VmRef::OfFile => Some(SessionVm::OfFile),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reference_names_the_vm_of_the_session_that_it_refers_to() {
        let created = VmId::new(7).map(SessionVm::Created);
        assert_eq!(VmRef::Created(7).session_vm(), created);
        assert_eq!(VmRef::OfFile.session_vm(), Some(SessionVm::OfFile));
    }

    #[test]
    fn the_id_0_names_no_vm() {
        assert_eq!(VmRef::Created(0).session_vm(), None);
    }
}
