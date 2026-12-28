// SPDX-License-Identifier: GPL-3.0-only

use core::num::NonZeroU64;

use ftlproxy_guest::{UserMemory, forward};
use ftlproxy_uapi::narrow;
use ftlproxy_uapi_xe::*;
use ftlproxy_wire::session::{ObjectId, QueueId, SessionVm, VmId};
use ftlproxy_wire::{Errno, SessionId};
use ftlproxy_xe::nr::{GEM_CREATE, VM_BIND, VM_CREATE};
use zerocopy::{FromBytes, Immutable, IntoBytes};

use self::file::GuestFile;
use self::host::{Host, Sent};
use crate::tests::{BASE, GUEST_PAGE_SIZE, Guest, Memory};

mod binds;
mod creates;
mod execs;
mod file;
mod file_vm;
mod host;
mod named_files;
mod shares;
mod userptr;

const FIRST_ID: u32 = 100;
const VM: u32 = 7;
const BIND_QUEUE: u32 = 8;
const QUEUE: u32 = 9;
const POINT: u64 = 3;
const BIND_POINT: u64 = 5;
const CREATOR: SessionId = SessionId(4);
const IMPORTER: SessionId = SessionId(5);

struct Setup {
    host: Host,
    file: GuestFile,
    importer: GuestFile,
    shares: u64,
    memory: Memory,
    page_size: NonZeroU64,
}

/// The guest file whose ioctl runs: the one that a setup starts with, or the one of another
/// session, which imports what the first one shares.
#[derive(Clone, Copy)]
enum Caller {
    Creator,
    Importer,
}

impl Setup {
    fn new() -> Setup {
        Setup {
            host: Host::default(),
            file: GuestFile::default(),
            importer: GuestFile::of(IMPORTER),
            shares: 0,
            memory: Memory(vec![0; 0x1000]),
            page_size: GUEST_PAGE_SIZE,
        }
    }

    fn forward<T: IntoBytes + FromBytes>(&mut self, nr: u32, args: &mut T) -> Result<(), Errno> {
        self.forward_by(Caller::Creator, nr, args)
    }

    fn forward_by<T: IntoBytes + FromBytes>(
        &mut self,
        caller: Caller,
        nr: u32,
        args: &mut T,
    ) -> Result<(), Errno> {
        let Setup {
            host,
            file,
            importer,
            memory,
            page_size,
            ..
        } = self;
        let file = match caller {
            Caller::Creator => file,
            Caller::Importer => importer,
        };
        host.session = file.session;
        let args = args.as_mut_bytes();
        let mut guest = Guest {
            now: 0,
            page_size: *page_size,
        };
        let result = forward::<_, _, _, _, Vec<u8>>(
            &ftlproxy_xe::Xe,
            host,
            file,
            memory,
            &mut guest,
            nr,
            args,
        );
        file.end_call();
        result
    }

    fn write_at_base(&mut self, value: &(impl IntoBytes + Immutable + ?Sized)) {
        self.memory.write(BASE, value.as_bytes()).unwrap();
    }

    fn sent(&self) -> &Sent {
        self.host.sent.last().unwrap()
    }

    fn create(&mut self, size: u64) -> u32 {
        let mut create = gem_create(size, 1, DRM_XE_GEM_CPU_CACHING_WB);
        self.forward(GEM_CREATE, &mut create).unwrap();
        create.handle
    }

    fn objects(&self, vm: u32) -> Vec<Option<ObjectId>> {
        let mappings = self.file.vms[&created_vm(vm)].bindings.mappings();
        mappings
            .iter()
            .map(|m| m.object.as_ref().map(|object| object.id(CREATOR).unwrap()))
            .collect()
    }

    fn vm(&mut self, flags: u32) -> u32 {
        self.vm_of(Caller::Creator, flags)
    }

    fn vm_after_a_default_bind(&mut self) -> u32 {
        let handle = self.create(0x1000);
        let vm = self.vm(0);
        let mut first = bind(vm, bind_op(handle, 0, 0x1000), 0);
        self.forward(VM_BIND, &mut first).unwrap();
        vm
    }

    fn vm_of(&mut self, caller: Caller, flags: u32) -> u32 {
        let mut create = DrmXeVmCreate {
            flags,
            ..Default::default()
        };
        self.forward_by(caller, VM_CREATE, &mut create).unwrap();
        create.vm_id
    }
}

fn created_vm(raw: u32) -> SessionVm {
    SessionVm::Created(VmId::new(raw).unwrap())
}

fn id(raw: u32) -> ObjectId {
    ObjectId::new(raw).unwrap()
}

fn gem_create(size: u64, placement: u32, cpu_caching: u32) -> DrmXeGemCreate {
    DrmXeGemCreate {
        size,
        placement,
        cpu_caching: narrow(cpu_caching),
        ..Default::default()
    }
}

fn bind_op(obj: u32, addr: u64, range: u64) -> DrmXeVmBindOp {
    let mut op = DrmXeVmBindOp {
        obj,
        addr,
        range,
        op: DRM_XE_VM_BIND_OP_MAP,
        ..Default::default()
    };
    op.anon_1.bindgen_union_field = [0];
    op
}

fn bind(vm: u32, op: DrmXeVmBindOp, num_syncs: u32) -> DrmXeVmBind {
    let mut bind = DrmXeVmBind {
        vm_id: vm,
        num_binds: 1,
        num_syncs,
        syncs: if num_syncs == 0 { 0 } else { BASE },
        ..Default::default()
    };
    bind.anon_1 = zerocopy::transmute!(op);
    bind
}

fn sync(type_: u32, flags: u32, handle: u64, value: u64) -> DrmXeSync {
    let mut sync = DrmXeSync {
        type_,
        flags,
        timeline_value: value,
        ..Default::default()
    };
    sync.anon_1.bindgen_union_field = [handle];
    sync
}

fn queue_id(raw: u32) -> QueueId {
    QueueId::new(raw).unwrap()
}
