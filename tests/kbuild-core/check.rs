// SPDX-License-Identifier: GPL-2.0-only

//! Links the shared crates into a module and runs one `DEVICE_QUERY` through `forward`.

use core::convert::Infallible;
use core::num::NonZeroU64;
use core::ops::{Deref, DerefMut};

use ftlproxy_core::driver::DriverState;
use ftlproxy_core::rewrite::ClockId;
use ftlproxy_core::walk::{
    CallerMemory, Completion, DeviceFact, FactObject, MemoryObject, ObjectFact, Queue,
};
use ftlproxy_guest::wait::{Slept, Target, WatchState};
use ftlproxy_guest::{
    forward, Backend, CallerObject, Facts, Fault, File, NewObject, Submitted, UserMemory, Vm,
    VmMap, Wait, Waits,
};
use ftlproxy_uapi_xe::{DrmXeDeviceQuery, DRM_XE_DEVICE_QUERY_CONFIG};
use ftlproxy_vendors::Vendor;
use ftlproxy_vm::{List, Mapping};
use ftlproxy_wire::session::{Fence, ObjectId, QueueId, SessionVm, WatchId};
use ftlproxy_wire::{
    Buffer, Errno, OutOfMemory, Reply, Request, RequestId, SessionId, SessionObject,
};
use kernel::prelude::*;
use zerocopy::IntoBytes;

module! {
    type: CoreCheck,
    name: "ftlproxy_core_check",
    authors: ["The ftlproxy contributors"],
    description: "Links the shared ftlproxy crates into a module",
    license: "GPL",
}

#[derive(Default)]
struct Bytes(KVec<u8>);

impl Deref for Bytes {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.0
    }
}

impl DerefMut for Bytes {
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.0
    }
}

impl Buffer for Bytes {
    fn append(&mut self, bytes: &[u8]) -> Result<(), OutOfMemory> {
        self.0
            .extend_from_slice(bytes, GFP_KERNEL)
            .map_err(|_| OutOfMemory)
    }

    fn grow(&mut self, len: usize) -> Result<&mut [u8], OutOfMemory> {
        let start = self.0.len();
        self.0
            .extend_with(len, 0, GFP_KERNEL)
            .map_err(|_| OutOfMemory)?;
        Ok(&mut self.0[start..])
    }
}

struct Unreachable(Bytes);

impl Backend for Unreachable {
    fn session(&mut self) -> Result<SessionId, Errno> {
        Ok(SessionId(0))
    }

    fn call(
        &mut self,
        request: &Request<&[u8]>,
        _reply_len: usize,
        _wait: Wait,
    ) -> Result<Reply<&mut [u8]>, Errno> {
        request
            .encode(RequestId(1), &mut self.0)
            .map_err(|_| Errno::ENOMEM)?;
        Request::decode(&mut self.0).map_err(|_| Errno::EIO)?;
        Err(Errno::ECANCELED)
    }

    fn wake(&mut self) {}
}

impl Waits for Unreachable {
    fn opened(&mut self) -> Result<Option<SessionId>, Errno> {
        Ok(None)
    }

    fn woken(&mut self) -> u64 {
        0
    }

    fn sleep(&mut self, _seen: u64, _ticks: u64) -> Slept {
        Slept::TimedOut
    }

    fn ticks(&mut self, _timeout: i64, _absolute: bool) -> u64 {
        0
    }

    fn mapped(&mut self, _addr: u64) -> Option<(SessionObject, u64)> {
        None
    }

    fn watch(&mut self, _target: Target) -> Result<WatchId, Errno> {
        Err(Errno::ECANCELED)
    }

    fn state(&mut self, _session: SessionId, _watch: WatchId) -> Option<WatchState> {
        None
    }

    fn cancel(&mut self, _session: SessionId, _watch: WatchId) {}
}

struct NoMemory;

impl UserMemory for NoMemory {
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

struct NoFile(NoVms);

impl File for NoFile {
    type Vms = NoVms;
    type Pinned = Infallible;

    fn vms<R>(&mut self, f: impl FnOnce(&mut NoVms) -> R) -> R {
        f(&mut self.0)
    }

    fn serialize(&mut self) -> Result<(), Errno> {
        Ok(())
    }

    fn object(&mut self, _handle: u32) -> Result<ObjectId, Errno> {
        Err(Errno::ENOENT)
    }

    fn held(&mut self, _id: ObjectId) -> Option<ObjectId> {
        None
    }

    fn allocate<B: Buffer>(&mut self, _new: NewObject, _pages: &mut B) -> Result<(), Errno> {
        Err(Errno::ENOMEM)
    }

    fn created(&mut self, _id: ObjectId) {}

    fn caller_memory<B: Buffer>(
        &mut self,
        _memory: CallerMemory,
        _pages: &mut B,
    ) -> Result<CallerObject<Infallible>, Errno> {
        Err(Errno::ENOMEM)
    }

    fn memory_created(
        &mut self,
        pinned: Infallible,
        _session: SessionId,
        _id: ObjectId,
    ) -> Result<(), Errno> {
        match pinned {}
    }

    fn caller_object(&mut self, _memory: CallerMemory) -> Option<MemoryObject> {
        None
    }

    fn driver_state(&mut self) -> DriverState {
        DriverState::default()
    }

    fn set_driver_state(&mut self, _state: DriverState) {}

    fn handle(&mut self) -> Result<u32, Errno> {
        Err(Errno::ENOMEM)
    }

    fn object_fact(&mut self, _object: FactObject, _fact: ObjectFact) -> Result<u64, Errno> {
        Err(Errno::ENOENT)
    }

    fn device_fact(&mut self, _fact: DeviceFact) -> Result<u32, Errno> {
        Err(Errno::EINVAL)
    }

    fn character_file(&mut self, _fd: u32) -> Result<Option<SessionId>, Errno> {
        Ok(None)
    }

    fn queue(&mut self, _queue: QueueId) -> Result<Queue, Errno> {
        Err(Errno::ENOENT)
    }

    fn queue_banned(&mut self, _queue: QueueId) -> Result<bool, Errno> {
        Err(Errno::ENOENT)
    }

    fn ban_queue(&mut self, _queue: QueueId) {}

    fn reserve_queue(&mut self) -> Result<(), Errno> {
        Err(Errno::ENOMEM)
    }

    fn add_queue(&mut self, _id: QueueId, _queue: Queue) -> Result<(), Errno> {
        Err(Errno::ENOMEM)
    }

    fn add_bind_queue(&mut self, _id: QueueId) -> Result<(), Errno> {
        Err(Errno::ENOMEM)
    }

    fn idle(&mut self, _queue: QueueId) -> Result<(), Errno> {
        Ok(())
    }

    fn wait_fence(&mut self, _fence: Fence) -> Result<(), Errno> {
        Ok(())
    }

    fn remove_queue(&mut self, _queue: QueueId) {}

    fn host_fence(&mut self, _handle: u32, _point: Option<u64>) -> Result<Option<Fence>, Errno> {
        Err(Errno::EINVAL)
    }

    fn wait(&mut self, _handle: u32, _point: Option<u64>) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }

    fn signal(&mut self, _handle: u32, _point: Option<u64>) -> Result<(), Errno> {
        Err(Errno::ENOENT)
    }

    fn reserve_proxy(&mut self) -> Result<(), Errno> {
        Err(Errno::ENOMEM)
    }

    fn signal_all(&mut self, _submitted: Submitted) -> Result<(), Errno> {
        Ok(())
    }
}

struct NoVms;

impl VmMap for NoVms {
    type Mappings = NoMappings;

    fn get(&mut self, _vm: SessionVm) -> Option<&mut Vm<NoMappings>> {
        None
    }

    fn reserve(&mut self) -> Result<(), OutOfMemory> {
        Err(OutOfMemory)
    }

    fn insert(&mut self, _vm: SessionVm, _completion: Completion) -> Result<(), OutOfMemory> {
        Err(OutOfMemory)
    }

    fn remove(&mut self, _vm: SessionVm) {}
}

struct NoMappings;

impl List for NoMappings {
    type Object = ObjectId;

    fn mappings(&self) -> &[Mapping<ObjectId>] {
        &[]
    }

    fn reserve(&mut self, _additional: usize) -> Result<(), OutOfMemory> {
        Err(OutOfMemory)
    }

    fn insert(&mut self, _index: usize, _mapping: Mapping<ObjectId>) -> Result<(), OutOfMemory> {
        Err(OutOfMemory)
    }

    fn retain(&mut self, _keep: impl FnMut(&Mapping<ObjectId>) -> bool) {}
}

struct NoFacts;

impl Facts for NoFacts {
    fn page_size(&self) -> NonZeroU64 {
        NonZeroU64::MIN
    }

    fn ram(&self) -> u64 {
        0
    }

    fn ram_used(&self) -> u64 {
        0
    }

    fn clock(&mut self, _clock: ClockId) -> Result<u64, Errno> {
        Err(Errno::EINVAL)
    }
}

struct CoreCheck;

impl kernel::Module for CoreCheck {
    fn init(_module: &'static ThisModule) -> Result<Self> {
        let vendor = Vendor::from_drm_name(b"xe").ok_or(ENODEV)?;
        let mut query = DrmXeDeviceQuery {
            query: DRM_XE_DEVICE_QUERY_CONFIG,
            ..Default::default()
        };
        let result = forward::<_, _, _, _, Bytes>(
            &vendor,
            &mut Unreachable(Bytes::default()),
            &mut NoFile(NoVms),
            &mut NoMemory,
            &mut NoFacts,
            ftlproxy_xe::nr::DEVICE_QUERY,
            query.as_mut_bytes(),
        );
        pr_info!(
            "forwarded a size query to a backend that gives up: {:?}\n",
            result
        );
        Ok(CoreCheck)
    }
}
