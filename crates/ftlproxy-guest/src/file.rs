// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! What a guest file has besides its session: the objects, the syncobjs, the VMs and the queues of
//! the file.
//!
//! The DRM core of the guest stores the handles of the objects and the syncobjs of a file, and the
//! module provides them through [`File`]. A handle never crosses to the host: a call refers to an
//! object by the id that the backend gave it. The VMs that ioctls created have the ids that the
//! host gave them, and a file of a driver with an implicit VM of the file has that VM from the
//! start, as [`enter_file_vm`] enters it. The binding records of each VM follow the binds of the
//! file, each mapping with the object that it maps.
//! The queues have the ids that the host gave them as well, each with the timeline whose points
//! the fences of its work are.

use ftlproxy_core::driver::DriverState;
use ftlproxy_core::walk::{
    CallerMemory, Completion, DeviceFact, FactObject, MemoryObject, ObjectFact, Queue, Registry,
};
use ftlproxy_vm::{Bindings, List};
use ftlproxy_wire::session::{Fence, ObjectId, QueueId, SessionVm};
use ftlproxy_wire::{Buffer, Errno, OutOfMemory, SessionId};

use crate::NewObject;

/// The objects and syncobjs of the guest file whose ioctl runs, and its VMs.
pub trait File {
    /// The VMs of the file.
    type Vms: VmMap;

    /// Pages of memory of the caller that the call pinned for a new object, which unpins them
    /// when it goes before [`File::memory_created`] took it.
    type Pinned;

    /// Runs `f` on the VMs of the file, which no other call of the file changes meanwhile.
    fn vms<R>(&mut self, f: impl FnOnce(&mut Self::Vms) -> R) -> R;

    /// # Errors
    ///
    /// Fails with the error number of the signal that ended the wait.
    fn serialize(&mut self) -> Result<(), Errno>;

    /// The id of the object `handle` in the session of the file.
    ///
    /// # Errors
    ///
    /// Fails with `ENOENT` for a handle that does not exist, and with `EINVAL` for an object
    /// without a home in the session of the file.
    fn object(&mut self, handle: u32) -> Result<ObjectId, Errno>;

    /// The object with the id `id` that the call retains since [`File::object`] returned it, as the
    /// binding records have it.
    fn held(&mut self, id: ObjectId) -> Option<Object<Self>>;

    /// Allocates the object `new` that the call creates, and appends the pages of an object in
    /// guest RAM to `pages`.
    ///
    /// # Errors
    ///
    /// Fails with `ENOMEM` without memory for the object, its pages or its entry.
    fn allocate<B: Buffer>(&mut self, new: NewObject, pages: &mut B) -> Result<(), Errno>;

    /// Records that the backend created the object that the call allocated, with the id `id`.
    /// From here on, the object is closed on the backend when it goes.
    fn created(&mut self, id: ObjectId);

    /// # Errors
    ///
    /// Fails with the error number of memory that the process cannot pin as `memory` requires,
    /// such as `EFAULT`, with `ENOMEM` without memory for the object or its entry, and with
    /// `EINVAL` for writable memory that shares pages with an object of the file without lying in
    /// it.
    fn caller_memory<B: Buffer>(
        &mut self,
        memory: CallerMemory,
        pages: &mut B,
    ) -> Result<CallerObject<Self::Pinned>, Errno>;

    /// # Errors
    ///
    /// Fails with `ENOMEM` without memory to record the object, which then goes.
    fn memory_created(
        &mut self,
        pinned: Self::Pinned,
        session: SessionId,
        id: ObjectId,
    ) -> Result<(), Errno>;

    /// The object that the call maps for the memory of the caller `memory`, as
    /// [`File::caller_memory`] or [`File::memory_created`] had it last.
    fn caller_object(&mut self, memory: CallerMemory) -> Option<MemoryObject>;

    /// The state that the driver set for the file so far: [`DriverState::default`] for a file
    /// without a state.
    fn driver_state(&mut self) -> DriverState;

    /// Records the state that the driver has for the file.
    fn set_driver_state(&mut self, state: DriverState);

    /// # Errors
    ///
    /// Fails with `ENOMEM` without memory for the handle.
    fn handle(&mut self) -> Result<u32, Errno>;

    /// # Errors
    ///
    /// Fails with `ENOENT` for a handle that does not exist, with `EIO` for [`FactObject::New`] in
    /// a call that did not allocate an object, and with the error from setting up the mmap offset.
    fn object_fact(&mut self, object: FactObject, fact: ObjectFact) -> Result<u64, Errno>;

    /// # Errors
    ///
    /// Fails with `EINVAL` for a file whose device has no such fact.
    fn device_fact(&mut self, fact: DeviceFact) -> Result<u32, Errno>;

    /// The session of the file of a character device of the vendor for the GPU that the caller
    /// holds as the file descriptor `fd`, which opens on the host for a file without one yet, or
    /// `None` for a descriptor of any other file.
    ///
    /// # Errors
    ///
    /// Fails with the error of opening the session, or with `ECANCELED` for a file whose session
    /// ended.
    fn character_file(&mut self, fd: u32) -> Result<Option<SessionId>, Errno>;

    /// # Errors
    ///
    /// Fails with `ENOENT` for a queue that the file does not have.
    fn queue(&mut self, queue: QueueId) -> Result<Queue, Errno>;

    /// Reports whether the queue has been marked banned by the host.
    ///
    /// # Errors
    ///
    /// Fails with `ENOENT` for a queue that the file does not have.
    fn queue_banned(&mut self, queue: QueueId) -> Result<bool, Errno>;

    /// Marks the queue `queue` banned synchronously from a call reply.
    fn ban_queue(&mut self, queue: QueueId);

    /// # Errors
    ///
    /// Fails with `ENOMEM` without memory for the room.
    fn reserve_queue(&mut self) -> Result<(), Errno>;

    /// # Errors
    ///
    /// Fails with `ENOMEM` when the room was not made, and with `EIO` when the file already has a
    /// queue with the id `id`.
    fn add_queue(&mut self, id: QueueId, queue: Queue) -> Result<(), Errno>;

    /// Records `id` as the default bind queue of a VM, without exposing it as a user queue.
    ///
    /// # Errors
    ///
    /// Fails with `ENOMEM` when the room was not made, and with `EIO` when the file already has a
    /// queue with the id `id`.
    fn add_bind_queue(&mut self, id: QueueId) -> Result<(), Errno>;

    /// # Errors
    ///
    /// Fails with the error number of the signal that ended the wait.
    fn idle(&mut self, queue: QueueId) -> Result<(), Errno>;

    /// Waits until `fence` signals or its timeline ends.
    ///
    /// # Errors
    ///
    /// Fails with the error number of the signal that ended the wait.
    fn wait_fence(&mut self, fence: Fence) -> Result<(), Errno>;

    /// Removes the queue `queue`, which the call destroyed, and ends its timeline: the fences of
    /// its work that did not signal yet signal with `ECANCELED`, as the driver cancels the work of
    /// a queue that it destroys.
    fn remove_queue(&mut self, queue: QueueId);

    /// # Errors
    ///
    /// Fails with `EINVAL` for a syncobj without a fence.
    fn host_fence(&mut self, handle: u32, point: Option<u64>) -> Result<Option<Fence>, Errno>;

    /// # Errors
    ///
    /// Fails with `EINVAL` for a syncobj without a fence, or with the error of the wait.
    fn wait(&mut self, handle: u32, point: Option<u64>) -> Result<(), Errno>;

    /// # Errors
    ///
    /// Fails with `ENOENT` for no such syncobj.
    fn signal(&mut self, handle: u32, point: Option<u64>) -> Result<(), Errno>;

    /// # Errors
    ///
    /// Fails with `ENOMEM` without memory for the room.
    fn reserve_proxy(&mut self) -> Result<(), Errno>;

    /// # Errors
    ///
    /// Fails with `EIO` for running work without the room that [`File::reserve_proxy`] made.
    fn signal_all(&mut self, submitted: Submitted) -> Result<(), Errno>;
}

/// What a call maps for memory of the caller that a bind maps.
#[derive(Debug, PartialEq, Eq)]
pub enum CallerObject<P> {
    /// An object of the file that has the pages of the memory, at the offset of the memory.
    Mapped(MemoryObject),
    /// The pages of the memory, pinned for a new object.
    Pinned(P),
}

/// The bytes of memory of the caller `memory` that an object of memory of the caller whose pages
/// are those of the `size` bytes of the process from `start` on has as well, if any.
#[must_use]
pub fn shared(start: u64, size: u64, memory: CallerMemory) -> Option<Shared> {
    let end = start.checked_add(size)?;
    let memory_end = memory.addr().checked_add(memory.size())?;
    let first = start.max(memory.addr());
    let len = end
        .min(memory_end)
        .checked_sub(first)
        .filter(|len| *len > 0)?;
    Some(Shared {
        addr: first,
        len,
        offset: first - start,
        whole: len == memory.size(),
    })
}

/// Bytes of memory of the caller that an object of memory of the caller has as well.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shared {
    /// The address of the first byte.
    pub addr: u64,
    /// The number of bytes.
    pub len: u64,
    /// The offset of the first byte in the object.
    pub offset: u64,
    /// Whether they are all of the memory.
    pub whole: bool,
}

/// The work of a call that succeeded, as the syncobjs that the call signals take it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Submitted {
    /// The work completed before the reply, as the work of a bind does.
    Done,
    /// The work runs on the host, as the point `fence` of a queue of `session`, the session that
    /// the call ran on.
    Running {
        /// The session.
        session: SessionId,
        /// The point.
        fence: Fence,
    },
}

/// An object of the file `F` as the binding records of its VMs have it.
pub type Object<F> = <<<F as File>::Vms as VmMap>::Mappings as List>::Object;

/// The VMs of a guest file: the ones that ioctls created by their ids, and the implicit VM of the
/// file.
pub trait VmMap {
    /// The storage of the binding records of each VM.
    type Mappings: List;

    /// The VM `vm`, if the file has it.
    fn get(&mut self, vm: SessionVm) -> Option<&mut Vm<Self::Mappings>>;

    /// # Errors
    ///
    /// Fails without memory for the room.
    fn reserve(&mut self) -> Result<(), OutOfMemory>;

    /// # Errors
    ///
    /// Fails when the room was not made.
    fn insert(&mut self, vm: SessionVm, completion: Completion) -> Result<(), OutOfMemory>;

    /// Removes the VM `vm`.
    fn remove(&mut self, vm: SessionVm);
}

/// Enters the implicit VM of the file into `vms`, the VMs of a guest file that opens, when the
/// driver of `registry` has one, so that the queues and the binds of the file find it.
///
/// # Errors
///
/// Fails without memory for the VM.
pub fn enter_file_vm<R: Registry, V: VmMap>(registry: &R, vms: &mut V) -> Result<(), OutOfMemory> {
    let Some(completion) = registry.file_vm() else {
        return Ok(());
    };
    vms.reserve()?;
    vms.insert(SessionVm::OfFile, completion)
}

/// A VM of a guest file.
#[derive(Debug)]
pub struct Vm<L> {
    /// How its work makes known that it completed.
    pub completion: Completion,
    /// The default bind queue of the VM, once the host created it.
    pub bind_queue: Option<QueueId>,
    /// What its GPU addresses map.
    pub bindings: Bindings<L>,
}

/// How a caller waits for the reply to a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    /// Until the reply arrives or a signal ends the wait.
    Interruptible,
    /// Until the reply arrives or a fatal signal ends the wait: the call changes what the host
    /// has for the file, which the guest learns from the reply only. A call that a fatal signal
    /// ends leaves the file without a state that matches the host.
    Killable,
}

#[cfg(test)]
mod tests {
    use core::num::NonZeroU64;

    use super::*;

    const MEMORY: u64 = 0x7f00_0000_0000;

    const PAGE: NonZeroU64 = NonZeroU64::new(0x1000).unwrap();

    #[test]
    fn memory_shares_with_an_object_the_pages_that_both_have() {
        let shared = |addr, len| {
            let memory = CallerMemory::new(addr, len, PAGE, true).unwrap();
            super::shared(MEMORY, 0x3000, memory)
                .map(|shared| (shared.addr, shared.len, shared.offset, shared.whole))
        };
        assert_eq!(shared(MEMORY - 0x1000, 0x1000), None, "ends at the object");
        assert_eq!(shared(MEMORY + 0x3000, 0x1000), None, "starts at its end");
        assert_eq!(shared(MEMORY, 0x3000), Some((MEMORY, 0x3000, 0, true)));
        let inside = (MEMORY + 0x1000, 0x1000, 0x1000, true);
        assert_eq!(shared(MEMORY + 0x1000, 0x1000), Some(inside));
        assert_eq!(
            shared(MEMORY - 0x1000, 0x2000),
            Some((MEMORY, 0x1000, 0, false))
        );
        let after = (MEMORY + 0x2000, 0x1000, 0x2000, false);
        assert_eq!(shared(MEMORY + 0x2000, 0x2000), Some(after));
        assert_eq!(
            shared(MEMORY - 0x1000, 0x5000),
            Some((MEMORY, 0x3000, 0, false))
        );
        let last = CallerMemory::new(u64::MAX - 0xfff, 0x1000, PAGE, true).unwrap();
        assert_eq!(
            super::shared(u64::MAX - 0xfff, 0x1000, last),
            None,
            "beyond 64 bits"
        );
    }
}
