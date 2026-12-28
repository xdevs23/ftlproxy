// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! Guest logic of the forwarder that runs without kernel services.
//!
//! [`forward`] sends one ioctl of a guest file to the host and returns its result. It confirms the
//! lengths that the call claims with the host, marshals the arguments out of the memory of the
//! caller, sends them as a call, applies the rewrites of the guest to the data that returns, and
//! unmarshals the result into the memory of the caller. An ioctl that the guest handles itself
//! runs in the guest alone. The module provides the registry of the ioctls, the memory of the
//! caller, the backend link with the objects, syncobjs, VMs and queues of the file, the facts of
//! the guest and the buffers through the traits here. [`session`] contains the sessions of a link
//! and of each guest file, [`file`](mod@file) the rest of the state of a guest file, [`request`] the
//! state of one request, and [`readiness`] the readiness of a file of a character device for a
//! poll. [`timeline`] tracks the points of the work of a queue up to the one that completed,
//! [`wait`] runs the waits for user fences, with their watches on the host, and [`share`] gives an
//! object that files share a host object in the session of each.
//!
//! The vendor crate implements the [`Driver`] of a vendor. [`forward`] reads from the driver which
//! ioctls to forward, which ioctls the guest handles itself, and how the guest rewrites the data
//! that returns. These types that the driver and the guest use together are in
//! `ftlproxy_core::driver`:
//!
//! * the [`Rewrite`] of returned data,
//! * the [`Condition`](ftlproxy_core::driver::Condition) of a wait,
//! * the [`DriverState`](ftlproxy_core::driver::DriverState) of a file,
//! * the [`Create`](ftlproxy_core::driver::Create) closure.
//!
//! An ioctl that the guest handles itself uses the services of
//! [`ftlproxy_core::driver::GuestServices`], which [`forward`] provides over the file, the memory
//! of the caller, the waits and the facts.

#![no_std]
#![forbid(unsafe_code)]

use core::num::NonZeroU64;

use ftlproxy_core::driver::{Driver, Rewrite};
use ftlproxy_core::rewrite::{Bracket, ClockId};
use ftlproxy_core::walk::{CallerMemory, MemoryObject, Residence};
use ftlproxy_walk::Reported;
use ftlproxy_wire::segment::Segments;
use ftlproxy_wire::session::{Executed, Fence, QueueId, SessionVm};
use ftlproxy_wire::{
    Buffer, Call, Called, Errno, REPLY_LEN, Reply, Request, SessionId, called_len,
};
use zerocopy::IntoBytes;

use local::LocalCall;

pub mod display;
pub mod file;
mod local;
mod marshal;
pub mod readiness;
pub mod request;
pub mod rewrite;
pub mod session;
pub mod share;
pub mod timeline;
pub mod wait;

pub use file::{
    CallerObject, File, Object, Shared, Submitted, Vm, VmMap, Wait, enter_file_vm, shared,
};
pub use marshal::{
    Intents, Marshal, MemoryObjects, NewObject, Pass, Unmarshal, UserFence, VmOrQueue,
};
pub use wait::Waits;

/// The memory of the process that issued the ioctl.
pub trait UserMemory {
    /// # Errors
    ///
    /// Fails when the bytes are not mapped readable.
    fn read(&mut self, addr: u64, bytes: &mut [u8]) -> Result<(), Fault>;

    /// # Errors
    ///
    /// Fails when the bytes are not mapped writable.
    fn write(&mut self, addr: u64, bytes: &[u8]) -> Result<(), Fault>;

    /// # Errors
    ///
    /// Fails when the bytes lie outside the address space.
    fn accessible(&self, addr: u64, len: usize) -> Result<(), Fault>;
}

/// An address that the process cannot access.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fault;

/// What only the guest can read.
pub trait Facts {
    /// The bytes of a page of guest memory.
    fn page_size(&self) -> NonZeroU64;

    /// The size of guest RAM in bytes, as it was when the module loaded.
    fn ram(&self) -> u64;

    /// The bytes of guest RAM that the objects of the device use.
    fn ram_used(&self) -> u64;

    /// # Errors
    ///
    /// Fails with the error number of a clock that cannot be read.
    fn clock(&mut self, clock: ClockId) -> Result<u64, Errno>;
}

/// The link to the backend, for the calls of one guest file.
pub trait Backend {
    /// # Errors
    ///
    /// Fails with the error number of the host, or of a signal that ended the wait for the reply.
    fn session(&mut self) -> Result<SessionId, Errno>;

    /// # Errors
    ///
    /// Fails with the error number of a request that cannot be sent, of a reply that does not fit,
    /// or of a signal that ended the wait.
    fn call(
        &mut self,
        request: &Request<&[u8]>,
        reply_len: usize,
        wait: Wait,
    ) -> Result<Reply<&mut [u8]>, Errno>;

    /// Wakes the waits for user fences of the device, after the guest wrote a user fence itself.
    fn wake(&mut self);
}

/// # Errors
///
/// Fails with the error number that the call returns to the caller, from the guest or from the
/// host.
pub fn forward<D: Driver, K: Backend + Waits, F: File, M: UserMemory, B: Buffer + Default>(
    driver: &D,
    backend: &mut K,
    file: &mut F,
    memory: &mut M,
    facts: &mut dyn Facts,
    nr: u32,
    args: &mut [u8],
) -> Result<(), Errno> {
    let mut local = LocalCall::new(file, memory, backend, facts);
    if let Some(handled) = driver.local(nr, args, &mut local) {
        return handled;
    }
    if !driver.forwards(nr) {
        return Err(Errno::EINVAL);
    }
    let rewrite = driver.rewrite(driver.operation(nr, args).ok_or(Errno::EINVAL)?);
    confirm_lengths::<D, K, F, M, B>(driver, backend, file, memory, facts, nr, args)?;
    let mut memory_objects =
        |file: &mut F, memory| caller_memory_object::<D, K, F, B>(driver, backend, file, memory);
    let pass = Pass::Sent(&mut memory_objects);
    let marshalled = marshal::<D, F, M, B>(driver, file, memory, facts, nr, args, pass)?;
    let Marshalled {
        args: sent,
        mut segments,
        reply_len,
        intents,
    } = marshalled;
    let bind_queue = default_bind_queue(backend, file, &intents)?;
    let mut pages = B::default();
    if let Some(new) = intents.new_object {
        file.allocate(new, &mut pages)?;
    }
    if intents.new_vm_or_queue == Some(VmOrQueue::Queue) {
        file.reserve_queue()?;
    }
    if intents.signals_point {
        file.reserve_proxy()?;
    }
    if intents.records {
        file.serialize()?;
        file.vms(|vms| reserve(vms, &intents))?;
    }
    let wait = if intents.changes {
        Wait::Killable
    } else {
        Wait::Interruptible
    };

    let clock = match rewrite {
        Some(rewrite) => rewrite::pick_clock(rewrite, &mut segments)?,
        None => None,
    };
    let session = backend.session()?;
    if let Some(queue) = intents.closed_queue
        && file.queue(queue).is_ok()
    {
        file.idle(queue)?;
    }
    if let Some(vm) = intents.closed_vm {
        let bind_queue =
            file.vms(|vms| vms.get(SessionVm::Created(vm)).and_then(|vm| vm.bind_queue));
        if let Some(queue) = bind_queue {
            file.idle(queue)?;
        }
    }
    let before = read(facts, clock)?;
    let call = Call {
        session,
        nr,
        args: &*sent,
        segments: &*segments,
        pages: &*pages,
    };
    let reply = backend.call(&Request::Call(call), reply_len, wait)?;
    let after = read(facts, clock)?;
    let bracket = before
        .zip(after)
        .map(|(before, after)| Bracket { before, after });
    let Executed {
        called,
        fence,
        banned_queue,
    } = check_reply(reply, args.len(), bind_queue)?;
    if let Some(queue) = banned_queue {
        file.ban_queue(queue);
    }

    let returned = Returned {
        called,
        session,
        fence,
        intents,
        rewrite,
        bracket,
        sent_args: &sent,
        segments: &mut segments,
    };
    let wrote = finish(driver, file, memory, facts, nr, args, returned)?;
    if wrote {
        backend.wake();
    }
    Ok(())
}

fn check_reply(
    reply: Reply<&mut [u8]>,
    args_len: usize,
    bind_queue: Option<QueueId>,
) -> Result<Executed<&mut [u8]>, Errno> {
    let executed = match reply {
        Reply::Called(executed) => executed,
        Reply::Failed(errno) => return Err(errno),
        _ => return Err(Errno::EIO),
    };
    if executed.called.args.len() != args_len {
        return Err(Errno::EIO);
    }
    if let (Some(queue), Some(fence)) = (bind_queue, executed.fence)
        && fence.queue != queue
    {
        return Err(Errno::EIO);
    }
    Ok(executed)
}

struct Returned<'r> {
    called: Called<&'r mut [u8]>,
    session: SessionId,
    fence: Option<Fence>,
    intents: Intents,
    rewrite: Option<&'static Rewrite>,
    bracket: Option<Bracket>,
    sent_args: &'r [u8],
    segments: &'r mut [u8],
}

fn finish<D: Driver, F: File, M: UserMemory>(
    driver: &D,
    file: &mut F,
    memory: &mut M,
    facts: &mut dyn Facts,
    nr: u32,
    args: &mut [u8],
    returned: Returned<'_>,
) -> Result<bool, Errno> {
    let Returned {
        mut called,
        session,
        fence,
        intents,
        rewrite,
        bracket,
        sent_args,
        segments,
    } = returned;
    let mut result = called.result.as_deref_mut().ok();
    if let (Some(rewrite), Some(result)) = (rewrite, result.as_deref_mut()) {
        rewrite::apply(rewrite, result, facts, bracket)?;
    }
    let unmarshal = driver
        .ioctl::<Unmarshal<'_, M, F>>(nr)
        .ok_or(Errno::EINVAL)?;
    let result = result.map(Segments::new);
    let page_size = facts.page_size();
    let mut unmarshaller = Unmarshal::new(
        memory,
        file,
        page_size,
        sent_args,
        called.args,
        result,
        segments,
    );
    unmarshal
        .walk(args, &mut unmarshaller)
        .map_err(|error| error.or_size(Errno::EIO))?;
    called.result.map(|_| ())?;
    let submitted = match fence {
        Some(fence) => Submitted::Running { session, fence },
        None if intents.signals_point => return Err(Errno::EIO),
        None => Submitted::Done,
    };
    file.signal_all(submitted)?;
    let mut wrote = false;
    if let Some(UserFence { addr, value }) = intents.user_fence {
        if let Some(fence) = fence {
            file.wait_fence(fence)?;
        }
        wrote = memory.write(addr, value.as_bytes()).is_ok();
    }
    Ok(wrote)
}

fn reserve<V: VmMap>(vms: &mut V, intents: &Intents) -> Result<(), Errno> {
    if let Some(vm) = intents.vm {
        let vm = vms.get(vm).ok_or(Errno::EINVAL)?;
        let reserved = vm.bindings.reserve(intents.operations);
        reserved.map_err(|_| Errno::ENOMEM)?;
    }
    if intents.new_vm_or_queue == Some(VmOrQueue::Vm) {
        vms.reserve().map_err(|_| Errno::ENOMEM)?;
    }
    Ok(())
}

fn default_bind_queue<K: Backend, F: File>(
    backend: &mut K,
    file: &mut F,
    intents: &Intents,
) -> Result<Option<QueueId>, Errno> {
    if !intents.binds_on_default_queue() {
        return Ok(None);
    }
    let vm = intents.vm.ok_or(Errno::EINVAL)?;
    match bind_queue_of(file, vm)? {
        Some(queue) => Ok(Some(queue)),
        None => request_bind_queue(backend, file, vm).map(Some),
    }
}

fn request_bind_queue<K: Backend, F: File>(
    backend: &mut K,
    file: &mut F,
    vm: SessionVm,
) -> Result<QueueId, Errno> {
    file.serialize()?;
    if let Some(added_meanwhile) = bind_queue_of(file, vm)? {
        return Ok(added_meanwhile);
    }
    file.reserve_queue()?;
    let request = Request::DefaultBindQueue {
        session: backend.session()?,
        vm,
    };
    let queue = match backend.call(&request, REPLY_LEN, Wait::Killable)? {
        Reply::DefaultBindQueue { queue } => queue,
        Reply::Failed(errno) => return Err(errno),
        _ => return Err(Errno::EIO),
    };
    file.add_bind_queue(queue)?;
    let added = file.vms(|vms| vms.get(vm).map(|vm| vm.bind_queue = Some(queue)));
    added.ok_or(Errno::EIO)?;
    Ok(queue)
}

fn bind_queue_of<F: File>(file: &mut F, vm: SessionVm) -> Result<Option<QueueId>, Errno> {
    let queue = file.vms(|vms| vms.get(vm).map(|vm| vm.bind_queue));
    queue.ok_or(Errno::EINVAL)
}

fn confirm_lengths<D: Driver, K: Backend, F: File, M: UserMemory, B: Buffer + Default>(
    driver: &D,
    backend: &mut K,
    file: &mut F,
    memory: &mut M,
    facts: &mut dyn Facts,
    nr: u32,
    args: &[u8],
) -> Result<(), Errno> {
    let lengths = driver.ioctl::<Reported>(nr).ok_or(Errno::EINVAL)?;
    let mut ask = B::default();
    ask.append(args).map_err(|_| Errno::ENOMEM)?;
    let mut asked = Reported::ask();
    lengths
        .walk(&mut ask, &mut asked)
        .map_err(|_| Errno::EINVAL)?;
    if !asked.claims() {
        return Ok(());
    }
    let marshalled = marshal::<D, F, M, B>(driver, file, memory, facts, nr, &ask, Pass::Lengths)?;
    if marshalled.intents.work.is_some() {
        return Err(Errno::EIO);
    }
    let call = Call {
        session: backend.session()?,
        nr,
        args: &*marshalled.args,
        segments: &*marshalled.segments,
        pages: &[],
    };
    let reply_len = marshalled.reply_len;
    let reply = backend.call(&Request::Call(call), reply_len, Wait::Interruptible)?;
    let answered = returned_args(reply)?;
    let mut reported = Reported::read();
    lengths
        .walk(answered, &mut reported)
        .map_err(|_| Errno::EIO)?;
    if reported.admits(&asked) {
        Ok(())
    } else {
        Err(Errno::EINVAL)
    }
}

struct Marshalled<B> {
    args: B,
    segments: B,
    reply_len: usize,
    intents: Intents,
}

fn marshal<D: Driver, F: File, M: UserMemory, B: Buffer + Default>(
    driver: &D,
    file: &mut F,
    memory: &mut M,
    facts: &mut dyn Facts,
    nr: u32,
    args: &[u8],
    pass: Pass<'_, '_, F>,
) -> Result<Marshalled<B>, Errno> {
    let marshal = driver
        .ioctl::<Marshal<'_, '_, M, B, F>>(nr)
        .ok_or(Errno::EINVAL)?;
    let mut sent = B::default();
    sent.append(args).map_err(|_| Errno::ENOMEM)?;
    let mut segments = B::default();
    let mut marshaller = Marshal::new(memory, &mut segments, file, facts, pass);
    marshal
        .walk(&mut sent, &mut marshaller)
        .map_err(|error| error.or_size(Errno::EINVAL))?;
    let reply_len = called_len(args.len(), marshaller.returned());
    let intents = marshaller.intents();
    Ok(Marshalled {
        args: sent,
        segments,
        reply_len,
        intents,
    })
}

fn caller_memory_object<D: Driver, K: Backend, F: File, B: Buffer + Default>(
    driver: &D,
    backend: &mut K,
    file: &mut F,
    memory: CallerMemory,
) -> Result<MemoryObject, Errno> {
    file.serialize()?;
    let mut pages = B::default();
    let pinned = match file.caller_memory(memory, &mut pages)? {
        CallerObject::Mapped(object) => return Ok(object),
        CallerObject::Pinned(pinned) => pinned,
    };
    let session = backend.session()?;
    let mut state = file.driver_state();
    let page_size = memory.page_size();
    let mut create = |nr, args: &mut [u8]| {
        create_in_guest_ram::<D, K, F, B>(driver, backend, file, page_size, nr, args, &pages)
    };
    let id = driver.create_memory_object(memory.size(), &mut state, &mut create)?;
    file.set_driver_state(state);
    file.memory_created(pinned, session, id)?;
    Ok(MemoryObject {
        object: id.0,
        offset: 0,
    })
}

fn create_in_guest_ram<D: Driver, K: Backend, F: File, B: Buffer + Default>(
    driver: &D,
    backend: &mut K,
    file: &mut F,
    page_size: NonZeroU64,
    nr: u32,
    args: &mut [u8],
    pages: &[u8],
) -> Result<(), Errno> {
    let mut no_memory_objects = |_: &mut F, _| Err(Errno::EINVAL);
    let pass = Pass::Sent(&mut no_memory_objects);
    let mut facts = PageSizeOnly(page_size);
    let marshalled =
        marshal::<D, F, NoMemory, B>(driver, file, &mut NoMemory, &mut facts, nr, args, pass)?;
    let Some(NewObject {
        residence: Residence::GuestRam,
        ..
    }) = marshalled.intents.new_object
    else {
        return Err(Errno::EIO);
    };
    let call = Call {
        session: backend.session()?,
        nr,
        args: &*marshalled.args,
        segments: &*marshalled.segments,
        pages,
    };
    let reply = backend.call(&Request::Call(call), marshalled.reply_len, Wait::Killable)?;
    let returned = returned_args(reply)?;
    if returned.len() != args.len() {
        return Err(Errno::EIO);
    }
    args.copy_from_slice(returned);
    Ok(())
}

struct PageSizeOnly(NonZeroU64);

impl Facts for PageSizeOnly {
    fn page_size(&self) -> NonZeroU64 {
        self.0
    }

    fn ram(&self) -> u64 {
        0
    }

    fn ram_used(&self) -> u64 {
        0
    }

    fn clock(&mut self, _: ClockId) -> Result<u64, Errno> {
        Err(Errno::EOPNOTSUPP)
    }
}

struct NoMemory;

impl UserMemory for NoMemory {
    fn read(&mut self, _: u64, _: &mut [u8]) -> Result<(), Fault> {
        Err(Fault)
    }

    fn write(&mut self, _: u64, _: &[u8]) -> Result<(), Fault> {
        Err(Fault)
    }

    fn accessible(&self, _: u64, _: usize) -> Result<(), Fault> {
        Err(Fault)
    }
}

fn returned_args(reply: Reply<&mut [u8]>) -> Result<&mut [u8], Errno> {
    match reply {
        Reply::Called(Executed {
            called: Called {
                result: Ok(_),
                args,
            },
            ..
        }) => Ok(args),
        Reply::Called(Executed {
            called: Called {
                result: Err(errno), ..
            },
            ..
        })
        | Reply::Failed(errno) => Err(errno),
        _ => Err(Errno::EIO),
    }
}

fn read(facts: &mut dyn Facts, clock: Option<ClockId>) -> Result<Option<u64>, Errno> {
    clock.map(|clock| facts.clock(clock)).transpose()
}
