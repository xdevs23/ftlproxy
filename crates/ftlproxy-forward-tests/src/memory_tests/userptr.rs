// SPDX-License-Identifier: GPL-3.0-only

use core::num::NonZeroU64;

use ftlproxy_core::walk::{Backing, CallerMemory, Residence};
use ftlproxy_guest::Wait;
use ftlproxy_uapi_xe::*;
use ftlproxy_vm::Mapping;
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::VmId;
use ftlproxy_xe::gem::residence;
use ftlproxy_xe::guest::Compression;
use ftlproxy_xe::testing::{GEM_CREATE, VM_BIND, VM_DESTROY};
use zerocopy::FromBytes;

use super::file::{Ref, user_pages};
use super::host::Sent;
use super::{FIRST_ID, Setup, bind, bind_op, id};
use crate::tests::{BASE, GUEST_PAGE_SIZE};

const MEMORY: u64 = 0x7f00_0000_0000;
const GPU: u64 = 0x10_0000;

fn userptr_op(memory: u64, gpu: u64, range: u64, flags: u32) -> DrmXeVmBindOp {
    let mut op = bind_op(0, gpu, range);
    op.op = DRM_XE_VM_BIND_OP_MAP_USERPTR;
    op.flags = flags;
    op.anon_1.bindgen_union_field = [memory];
    op
}

fn unmap_op(addr: u64, range: u64) -> DrmXeVmBindOp {
    let mut op = bind_op(0, addr, range);
    op.op = DRM_XE_VM_BIND_OP_UNMAP;
    op
}

fn assert_memory_object_created(create: &Sent, flags: u32) {
    let created = DrmXeGemCreate::read_from_bytes(&create.args).unwrap();
    assert_eq!(residence(&created), Residence::GuestRam);
    assert_eq!(
        created.size,
        0x1000 * u64::try_from(create.pages[0].len()).unwrap()
    );
    assert_eq!(created.flags, flags);
    assert_eq!(create.wait, Wait::Killable);
}

fn op_of(bind: &DrmXeVmBind) -> (u32, u32, [u64; 1]) {
    let op: DrmXeVmBindOp = zerocopy::transmute!(bind.anon_1);
    (op.op, op.obj, op.anon_1.bindgen_union_field)
}

fn caller_op(memory: u64) -> (u32, u32, [u64; 1]) {
    (DRM_XE_VM_BIND_OP_MAP_USERPTR, 0, [memory])
}

fn memory(addr: u64, len: u64, writable: bool) -> CallerMemory {
    CallerMemory::new(addr, len, GUEST_PAGE_SIZE, writable).unwrap()
}

impl Setup {
    fn mappings(&self, vm: u32) -> &[Mapping<Ref>] {
        self.file.vms[&VmId::new(vm).unwrap()].bindings.mappings()
    }
}

#[test]
fn a_userptr_maps_an_object_whose_pages_are_the_pages_of_the_memory() {
    let mut setup = Setup::new();
    let handle = setup.create(0x1000);
    let vm = setup.vm(0);
    let mut args = bind(vm, userptr_op(MEMORY, GPU, 0x3000, 0), 0);
    setup.forward(VM_BIND, &mut args).unwrap();

    assert_eq!(setup.file.pinned(), [memory(MEMORY, 0x3000, true)]);
    let [created, _, create, bound] = &setup.host.sent[..] else {
        panic!("the objects, the VM and the bind reached the host");
    };
    assert_eq!(create.pages, [user_pages(3)]);
    assert_memory_object_created(create, DRM_XE_GEM_CREATE_FLAG_NO_COMPRESSION);
    assert_eq!(
        create.segments, created.segments,
        "both cross as the walk sends them"
    );
    assert_eq!(
        Compression::try_from(setup.file.state),
        Ok(Compression::Taken)
    );
    let sent = DrmXeVmBind::read_from_bytes(&bound.args).unwrap();
    assert_eq!(op_of(&sent), (DRM_XE_VM_BIND_OP_MAP, FIRST_ID + 1, [0]));
    assert_eq!(
        op_of(&args),
        caller_op(MEMORY),
        "the caller gets its operation back"
    );
    let mapping = &setup.mappings(vm)[0];
    assert_eq!((mapping.start, mapping.end), (GPU, GPU + 0x3000));
    assert_eq!(mapping.backing, Backing::Object { offset: 0 });
    assert_eq!(setup.objects(vm), [Some(id(FIRST_ID + 1))]);
    assert_ne!(handle, FIRST_ID + 1);
}

#[test]
fn each_userptr_of_an_array_maps_an_object_with_its_memory() {
    let mut setup = Setup::new();
    let handle = setup.create(0x1000);
    let vm = setup.vm(0);
    let ops = [
        bind_op(handle, 0x20_0000, 0x1000),
        userptr_op(MEMORY, GPU, 0x2000, DRM_XE_VM_BIND_FLAG_READONLY),
    ];
    setup.write_at_base(&ops);
    let mut args = DrmXeVmBind {
        vm_id: vm,
        num_binds: 2,
        ..Default::default()
    };
    args.anon_1.bindgen_union_field[0] = BASE;
    setup.forward(VM_BIND, &mut args).unwrap();

    assert_eq!(setup.file.pinned(), [memory(MEMORY, 0x2000, false)]);
    let sent = <[DrmXeVmBindOp; 2]>::read_from_bytes(&setup.sent().segments[0]).unwrap();
    assert_eq!([sent[0].op, sent[1].op], [DRM_XE_VM_BIND_OP_MAP; 2]);
    assert_eq!([sent[0].obj, sent[1].obj], [FIRST_ID, FIRST_ID + 1]);
    let objects = setup.objects(vm);
    assert_eq!(objects, [Some(id(FIRST_ID + 1)), Some(id(FIRST_ID))]);
    assert!(!setup.mappings(vm)[0].writable);
}

#[test]
fn a_userptr_inside_an_object_of_memory_maps_that_object_at_its_offset() {
    let mut setup = Setup::new();
    let vm = setup.vm(0);
    let mut first = bind(vm, userptr_op(MEMORY, GPU, 0x3000, 0), 0);
    setup.forward(VM_BIND, &mut first).unwrap();
    let calls = setup.host.sent.len();

    let inside = userptr_op(MEMORY + 0x1000, 0x40_0000, 0x1000, 0);
    let mut args = bind(vm, inside, 0);
    setup.forward(VM_BIND, &mut args).unwrap();
    assert_eq!(setup.host.sent.len(), calls + 1, "only the bind");
    let sent = DrmXeVmBind::read_from_bytes(&setup.sent().args).unwrap();
    assert_eq!(op_of(&sent), (DRM_XE_VM_BIND_OP_MAP, FIRST_ID, [0x1000]));
    assert_eq!(op_of(&args), caller_op(MEMORY + 0x1000));
    let mapping = &setup.mappings(vm)[1];
    assert_eq!(mapping.backing, Backing::Object { offset: 0x1000 });
    assert_eq!(setup.objects(vm), [Some(id(FIRST_ID)); 2]);
    assert_eq!(setup.file.pinned().len(), 1, "the pages are pinned once");
}

#[test]
fn a_userptr_takes_whole_pages_of_the_guest_whatever_their_size() {
    let mut setup = Setup::new();
    setup.page_size = NonZeroU64::new(0x4000).unwrap();
    let vm = setup.vm(0);
    let calls = setup.host.sent.len();
    let mut one_small_page = bind(vm, userptr_op(MEMORY, GPU, 0x1000, 0), 0);
    let failed = setup.forward(VM_BIND, &mut one_small_page);
    assert_eq!(failed, Err(Errno::EINVAL));
    assert!(setup.file.pins.is_empty(), "xe reads no memory");
    assert_eq!(setup.host.sent.len(), calls);
}

#[test]
fn a_userptr_whose_memory_cannot_be_pinned_never_reaches_the_host() {
    let mut setup = Setup::new();
    let vm = setup.vm(0);
    let calls = setup.host.sent.len();
    let mut unaligned = bind(vm, userptr_op(MEMORY + 8, GPU, 0x1000, 0), 0);
    assert_eq!(setup.forward(VM_BIND, &mut unaligned), Err(Errno::EINVAL));
    assert!(setup.file.pins.is_empty(), "xe reads no memory");
    setup.file.pin_failure = Some(Errno::EFAULT);
    let mut unmapped = bind(vm, userptr_op(MEMORY, GPU, 0x1000, 0), 0);
    assert_eq!(setup.forward(VM_BIND, &mut unmapped), Err(Errno::EFAULT));
    assert_eq!(setup.host.sent.len(), calls);
}

#[test]
fn a_userptr_that_fails_on_the_host_maps_nothing_and_unpins_its_pages() {
    let mut setup = Setup::new();
    let vm = setup.vm(0);
    let mut args = bind(vm, userptr_op(MEMORY, GPU, 0x1000, 0), 0);
    setup.host.failure = Some(Errno::ENOMEM);
    setup.host.failing = Some(GEM_CREATE);
    assert_eq!(setup.forward(VM_BIND, &mut args), Err(Errno::ENOMEM));
    assert_eq!(setup.host.sent.len(), 2, "no bind follows");
    assert_eq!(setup.file.pinned(), []);
    assert_eq!(
        Compression::try_from(setup.file.state),
        Ok(Compression::Untried)
    );

    setup.host.failure = Some(Errno::EINVAL);
    setup.host.failing = Some(VM_BIND);
    assert_eq!(setup.forward(VM_BIND, &mut args), Err(Errno::EINVAL));
    assert_eq!(op_of(&args), caller_op(MEMORY));
    assert_eq!(setup.mappings(vm), []);
    assert_eq!(setup.file.pinned(), [], "the object went with the call");
}

#[test]
fn a_device_that_refuses_the_hint_gets_objects_without_it_from_then_on() {
    for refused in [Errno::EOPNOTSUPP, Errno::EINVAL] {
        let mut setup = Setup::new();
        let vm = setup.vm(0);
        setup.host.refuses_hint = Some(refused);
        let mut args = bind(vm, userptr_op(MEMORY, GPU, 0x1000, 0), 0);
        setup.forward(VM_BIND, &mut args).unwrap();
        let [_, hinted, create, _] = &setup.host.sent[..] else {
            panic!("the VM, the two creates and the bind reached the host");
        };
        assert_memory_object_created(hinted, DRM_XE_GEM_CREATE_FLAG_NO_COMPRESSION);
        assert_memory_object_created(create, 0);
        assert_eq!(create.pages, [user_pages(1)]);
        assert_eq!(
            Compression::try_from(setup.file.state),
            Ok(Compression::Refused)
        );

        let calls = setup.host.sent.len();
        let mut next = bind(vm, userptr_op(MEMORY + 0x1000, 0x40_0000, 0x1000, 0), 0);
        setup.forward(VM_BIND, &mut next).unwrap();
        assert_eq!(setup.host.sent.len(), calls + 2, "one create and the bind");
        assert_memory_object_created(&setup.host.sent[calls], 0);
    }
}

#[test]
fn the_pages_of_a_userptr_are_unpinned_with_the_last_mapping_of_its_object() {
    let mut setup = Setup::new();
    let handle = setup.create(0x3000);
    let vm = setup.vm(0);
    let mut userptr = bind(vm, userptr_op(MEMORY, GPU, 0x3000, 0), 0);
    let pinned = [memory(MEMORY, 0x3000, true)];

    setup.forward(VM_BIND, &mut userptr).unwrap();
    setup
        .forward(VM_BIND, &mut bind(vm, unmap_op(GPU + 0x1000, 0x1000), 0))
        .unwrap();
    assert_eq!(setup.objects(vm).len(), 2, "the pieces around");
    assert_eq!(setup.file.pinned(), pinned);
    setup
        .forward(VM_BIND, &mut bind(vm, unmap_op(GPU, 0x3000), 0))
        .unwrap();
    assert_eq!(setup.file.pinned(), [], "an unmap of the last mapping");

    setup.forward(VM_BIND, &mut userptr).unwrap();
    let over = bind_op(handle, GPU, 0x3000);
    setup.forward(VM_BIND, &mut bind(vm, over, 0)).unwrap();
    assert_eq!(setup.file.pinned(), [], "a map over the last mapping");

    let mut other = bind(vm, userptr_op(MEMORY, 0x40_0000, 0x3000, 0), 0);
    setup.forward(VM_BIND, &mut other).unwrap();
    assert_eq!(setup.file.pinned(), pinned);
    let mut destroy = DrmXeVmDestroy {
        vm_id: vm,
        ..Default::default()
    };
    setup.forward(VM_DESTROY, &mut destroy).unwrap();
    assert_eq!(setup.file.pinned(), [], "the destroy of the VM");
}
