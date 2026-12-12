// SPDX-License-Identifier: GPL-3.0-only

use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::Receiver;

use ftlproxy_executor::{
    BindCall, CallError, Denied, GpuAccess, InProcess, MemoryBind, MemoryChange, MemoryError,
    MemoryRun, MemoryWatch, ObjectFileError, RunFault, Session,
};
use ftlproxy_host_driver::bind::{BindError, MemoryBindError};
use ftlproxy_host_driver::page_size;
use ftlproxy_host_driver::unknown_device::UnknownDevice;
use ftlproxy_uapi::narrow;
use ftlproxy_uapi_xe::{
    DRM_IOCTL_XE_VM_DESTROY, DRM_XE_QUERY_GT_TYPE_MAIN, DRM_XE_QUERY_GT_TYPE_MEDIA,
    DRM_XE_VM_BIND_OP_MAP_USERPTR, DRM_XE_VM_BIND_OP_UNMAP, DrmXeGt, DrmXeVmBind, DrmXeVmBindOp,
    DrmXeVmDestroy,
};
use ftlproxy_wire::session::{
    Compare, Executed, ObjectId, SessionEvent, SessionVm, VmId, Watch, WatchId,
};
use ftlproxy_wire::{Errno, SessionId};
use ftlproxy_xe::nr::{VM_BIND, WAIT_USER_FENCE};
use vm_memory::{FileOffset, MmapRegion};

use super::{
    LocalSession, SIZE, call_for_effect, copier, create, create_queue, create_vm, exec, fence,
    session_on_node,
};
use crate::fake::{FIRST_HANDLE, FakeNode, HostRange, mmap_offset};
use zerocopy::IntoBytes;

const ADDR: u64 = 0x10_0000;

const READ_WRITE: i32 = libc::PROT_READ | libc::PROT_WRITE;

fn session_on(version: u16) -> (Arc<FakeNode>, LocalSession, Receiver<SessionEvent>) {
    let node = Arc::new(FakeNode::new(move |cmd, args| {
        copier::query(version, cmd, args)
    }));
    let (session, events) = session_on_node(&node, SessionId(1));
    (node, session, events)
}

fn session() -> (Arc<FakeNode>, LocalSession, u32) {
    let (node, mut session, _) = session_on(20);
    let vm = create_vm(&mut session, 0);
    (node, session, vm)
}

fn vm_id(vm: u32) -> SessionVm {
    SessionVm::Created(VmId(NonZeroU32::new(vm).unwrap()))
}

fn page_len() -> usize {
    usize::try_from(page_size().get()).unwrap()
}

fn memory(pages: usize, prot: i32) -> Arc<MmapRegion> {
    let flags = libc::MAP_ANONYMOUS | libc::MAP_PRIVATE;
    Arc::new(MmapRegion::build(None, pages * page_len(), prot, flags).unwrap())
}

fn run(memory: &Arc<MmapRegion>, first: usize, pages: usize, addr: u64) -> MemoryRun {
    MemoryRun {
        memory: memory.clone(),
        offset: first * page_len(),
        len: pages * page_len(),
        addr,
    }
}

fn bind(session: &mut LocalSession, vm: u32, runs: Vec<MemoryRun>) -> Result<(), MemoryError> {
    let bind = MemoryBind {
        vm: vm_id(vm),
        runs,
        access: GpuAccess::ReadWrite,
    };
    session.bind_memory(bind)
}

fn unbind(session: &mut LocalSession, vm: u32, addr: u64, len: u64) -> Result<(), MemoryError> {
    session.unbind(vm_id(vm), addr, len)
}

fn bind_call(
    session: &mut LocalSession,
    vm: u32,
    runs: Vec<MemoryRun>,
    unmaps: &[std::ops::Range<u64>],
) -> Result<Executed<Vec<u8>>, ftlproxy_executor::CallError> {
    let changes = runs
        .into_iter()
        .map(MemoryChange::Map)
        .chain(unmaps.iter().cloned().map(MemoryChange::Unmap))
        .collect();
    bind_changes(session, vm, changes)
}

fn bind_changes(
    session: &mut LocalSession,
    vm: u32,
    changes: Vec<MemoryChange>,
) -> Result<Executed<Vec<u8>>, ftlproxy_executor::CallError> {
    let operations: Vec<DrmXeVmBindOp> = changes
        .iter()
        .map(|change| match change {
            MemoryChange::Map(run) => {
                let mut op = DrmXeVmBindOp {
                    op: DRM_XE_VM_BIND_OP_MAP_USERPTR,
                    addr: run.addr,
                    range: run.len as u64,
                    ..Default::default()
                };
                op.anon_1.bindgen_union_field = [at(&run.memory, run.offset)];
                op
            }
            MemoryChange::Unmap(range) => DrmXeVmBindOp {
                op: DRM_XE_VM_BIND_OP_UNMAP,
                addr: range.start,
                range: range.end - range.start,
                ..Default::default()
            },
        })
        .collect();
    let mut bind = DrmXeVmBind {
        vm_id: vm,
        num_binds: u32::try_from(operations.len()).unwrap(),
        ..Default::default()
    };
    let mut segments = Vec::new();
    if operations.len() == 1 {
        let inline: &mut DrmXeVmBindOp = zerocopy::transmute_mut!(&mut bind.anon_1);
        *inline = operations[0];
    } else if !operations.is_empty() {
        ftlproxy_wire::segment::append(&mut segments, operations.as_bytes()).unwrap();
    }
    session.bind_call(BindCall {
        nr: VM_BIND,
        vm: vm_id(vm),
        changes,
        args: bind.as_bytes(),
        segments: &segments,
    })
}

fn assert_ran(executed: Result<Executed<Vec<u8>>, CallError>) {
    assert_eq!(executed.unwrap().called.result, Ok(Vec::new()));
}

fn at(memory: &MmapRegion, offset: usize) -> u64 {
    (memory.as_ptr().addr() + offset) as u64
}

#[test]
fn each_run_maps_its_pages_in_place_and_its_memory_goes_once_nothing_maps_it() {
    let (node, mut session, vm) = session();
    let memory = memory(4, READ_WRITE);
    let page = page_size().get();
    let runs = vec![run(&memory, 2, 1, ADDR), run(&memory, 0, 2, ADDR + page)];
    bind(&mut session, vm, runs).unwrap();
    let host = |addr, range, address| HostRange {
        addr,
        range,
        address,
        read_only: false,
    };
    assert_eq!(
        node.state().host_ranges(vm),
        [
            host(ADDR, page, at(&memory, 2 * page_len())),
            host(ADDR + page, 2 * page, at(&memory, 0)),
        ]
    );
    assert_eq!(Arc::strong_count(&memory), 3, "each run retains its memory");

    unbind(&mut session, vm, ADDR, page).unwrap();
    assert_eq!(Arc::strong_count(&memory), 2);
    let middle = ADDR + page + page / 2;
    assert_eq!(
        unbind(&mut session, vm, middle, page),
        Err(MemoryError::UnbindRange)
    );
    bind(&mut session, vm, vec![run(&memory, 3, 1, ADDR + 3 * page)]).unwrap();
    unbind(&mut session, vm, ADDR + 2 * page, page).unwrap();
    assert_eq!(
        Arc::strong_count(&memory),
        3,
        "the first page of the second run, and the new run"
    );
    unbind(&mut session, vm, ADDR, 4 * page).unwrap();
    assert_eq!(Arc::strong_count(&memory), 1);
}

#[test]
fn a_bind_over_a_bound_range_takes_the_place_of_its_memory() {
    let (node, mut session, vm) = session();
    let (old, new) = (memory(3, READ_WRITE), memory(1, libc::PROT_READ));
    bind(&mut session, vm, vec![run(&old, 0, 3, ADDR)]).unwrap();
    let page = page_size().get();
    let read = MemoryBind {
        vm: vm_id(vm),
        runs: vec![run(&new, 0, 1, ADDR + page)],
        access: GpuAccess::Read,
    };
    session.bind_memory(read).unwrap();
    assert_eq!(
        Arc::strong_count(&old),
        3,
        "the pages of the old memory before and after the new one"
    );
    assert_eq!(Arc::strong_count(&new), 2);
    let ranges = node.state().host_ranges(vm);
    let read_only: Vec<_> = ranges.iter().map(|range| range.read_only).collect();
    assert_eq!(
        read_only,
        [true],
        "the stand-in drops a range that a later map overlaps"
    );
    unbind(&mut session, vm, ADDR + page, page).unwrap();
    assert_eq!(Arc::strong_count(&new), 1);
    assert_eq!(Arc::strong_count(&old), 3);
}

#[test]
fn a_run_that_cannot_be_mapped_fails_the_bind_before_the_kernel_sees_it() {
    let (node, mut session, vm) = session();
    let memory = memory(2, READ_WRITE);
    let page = page_len();
    let good = || run(&memory, 0, 1, ADDR);
    let unaligned = MemoryRun {
        offset: 1,
        ..good()
    };
    let empty = MemoryRun { len: 0, ..good() };
    let unaligned_addr = MemoryRun {
        addr: ADDR + 1,
        ..good()
    };
    let wraps = MemoryRun {
        addr: u64::MAX - (page as u64 - 1),
        len: 2 * page,
        ..good()
    };
    for bad in [unaligned, empty, unaligned_addr, wraps] {
        assert_eq!(
            bind(&mut session, vm, vec![good(), bad]),
            Err(MemoryError::Run {
                run: 1,
                fault: RunFault::NotPages
            })
        );
    }
    // SAFETY: the region describes the mapping of `memory`, which it does not unmap, and which
    // outlives it.
    let borrowed = unsafe { MmapRegion::build_raw(memory.as_ptr(), page, READ_WRITE, 0) };
    let file = tempfile::tempfile().unwrap();
    file.set_len(page as u64).unwrap();
    let file = Some(FileOffset::new(file, 0));
    let private = MmapRegion::build(file, page, READ_WRITE, libc::MAP_PRIVATE);
    let [borrowed, private] = [borrowed, private].map(|region| Arc::new(region.unwrap()));
    let faults = [
        (run(&memory, 1, 2, ADDR), RunFault::OutsideMapping),
        (run(&borrowed, 0, 1, ADDR), RunFault::Borrowed),
        (run(&private, 0, 1, ADDR), RunFault::Private),
        (
            run(&self::memory(1, libc::PROT_NONE), 0, 1, ADDR),
            RunFault::NotReadable,
        ),
        (
            run(&self::memory(1, libc::PROT_READ), 0, 1, ADDR),
            RunFault::NotWritable,
        ),
    ];
    for (bad, fault) in faults {
        let failed = bind(&mut session, vm, vec![bad]);
        assert_eq!(failed, Err(MemoryError::Run { run: 0, fault }));
    }
    assert_eq!(
        bind(&mut session, vm + 1, vec![good()]),
        Err(MemoryError::UnknownVm(vm_id(vm + 1)))
    );
    assert_eq!(node.state().host_ranges(vm), []);
    assert_eq!(Arc::strong_count(&memory), 1);
}

#[test]
fn a_bind_that_the_kernel_fails_retains_no_memory() {
    let (node, mut session, vm) = session();
    let memory = memory(1, READ_WRITE);
    for (errno, failed) in [
        (Errno::EFAULT, MemoryBindError::Unreachable),
        (
            Errno::EINVAL,
            MemoryBindError::Bind(BindError::Refused(Errno::EINVAL)),
        ),
    ] {
        node.state().bind_fails = Some(errno);
        assert_eq!(
            bind(&mut session, vm, vec![run(&memory, 0, 1, ADDR)]),
            Err(MemoryError::Bind(failed))
        );
        assert_eq!(Arc::strong_count(&memory), 1);
    }
    assert_eq!(
        unbind(&mut session, vm, ADDR, page_size().get()),
        Err(MemoryError::Unbind(BindError::Refused(Errno::EINVAL)))
    );
}

#[test]
fn a_bind_whose_wait_fails_loses_the_session_and_retains_the_memory() {
    let (node, mut session, vm) = session();
    let memory = memory(1, READ_WRITE);
    node.state().wait_fails.push(Errno::EIO);
    assert_eq!(
        bind(&mut session, vm, vec![run(&memory, 0, 1, ADDR)]),
        Err(MemoryError::Lost)
    );
    assert_eq!(Arc::strong_count(&memory), 2);
    assert_eq!(
        bind(&mut session, vm, vec![run(&memory, 0, 1, ADDR)]),
        Err(MemoryError::Lost)
    );
    drop(session);
    assert_eq!(node.state().host_ranges(vm), []);
    assert_eq!(Arc::strong_count(&memory), 1);
}

#[test]
fn an_unbind_whose_wait_fails_retains_the_memory() {
    let (node, mut session, vm) = session();
    let memory = memory(1, READ_WRITE);
    let page = page_size().get();
    bind(&mut session, vm, vec![run(&memory, 0, 1, ADDR)]).unwrap();
    node.state().wait_fails.push(Errno::EIO);
    assert_eq!(
        unbind(&mut session, vm, ADDR, page),
        Err(MemoryError::Unbind(BindError::Unfinished(Errno::EIO)))
    );
    assert_eq!(Arc::strong_count(&memory), 2);
    unbind(&mut session, vm, ADDR, page).unwrap();
    assert_eq!(Arc::strong_count(&memory), 1);
}

#[test]
fn the_memory_of_a_vm_goes_with_the_vm_and_the_rest_with_the_session() {
    let (node, mut session, first) = session();
    let second = create_vm(&mut session, 0);
    let memory = memory(1, READ_WRITE);
    for vm in [first, second] {
        bind(&mut session, vm, vec![run(&memory, 0, 1, ADDR)]).unwrap();
    }
    let destroy = DrmXeVmDestroy {
        vm_id: first,
        ..Default::default()
    };
    call_for_effect(&mut session, DRM_IOCTL_XE_VM_DESTROY, &destroy, &[]).unwrap();
    assert_eq!(Arc::strong_count(&memory), 2);
    assert_eq!(
        bind(&mut session, first, vec![run(&memory, 0, 1, ADDR)]),
        Err(MemoryError::UnknownVm(vm_id(first)))
    );
    drop(session);
    assert_eq!(node.state().host_ranges(second), [], "the session unbinds");
    assert_eq!(Arc::strong_count(&memory), 1);
}

#[test]
fn memory_whose_unbind_fails_at_the_end_of_the_session_remains_mapped() {
    let (node, mut session, vm) = session();
    let memory = memory(1, READ_WRITE);
    bind(&mut session, vm, vec![run(&memory, 0, 1, ADDR)]).unwrap();
    node.state().bind_fails = Some(Errno::EIO);
    drop(session);
    assert_eq!(
        Arc::strong_count(&memory),
        2,
        "the session leaks the region"
    );
}

#[test]
fn a_session_looks_up_the_coherent_pat_index_once() {
    let queries = Arc::new(AtomicUsize::new(0));
    let counted = queries.clone();
    let node = Arc::new(FakeNode::new(move |cmd, args| {
        let _earlier_queries_read_from_the_total = counted.fetch_add(1, Ordering::SeqCst);
        copier::query(20, cmd, args)
    }));
    let (mut session, _) = session_on_node(&node, SessionId(1));
    let vm = create_vm(&mut session, 0);
    let memory = memory(2, READ_WRITE);
    bind(&mut session, vm, vec![run(&memory, 0, 1, ADDR)]).unwrap();
    let first = queries.load(Ordering::SeqCst);
    assert_ne!(first, 0, "the first bind looks the index up");
    let second = ADDR + page_size().get();
    bind(&mut session, vm, vec![run(&memory, 1, 1, second)]).unwrap();
    assert_eq!(
        queries.load(Ordering::SeqCst),
        first,
        "the second bind queries nothing"
    );
}

#[test]
fn a_device_that_the_vendor_does_not_know_binds_no_memory_and_names_why() {
    let main = |version| DrmXeGt {
        type_: narrow(DRM_XE_QUERY_GT_TYPE_MAIN),
        ip_ver_major: version,
        ..Default::default()
    };
    let media = DrmXeGt {
        type_: narrow(DRM_XE_QUERY_GT_TYPE_MEDIA),
        ip_ver_major: 20,
        ..Default::default()
    };
    let memory = memory(1, READ_WRITE);
    for (gt_list, unknown) in [
        (
            [[1u32, 0].as_bytes(), main(12).as_bytes()].concat(),
            UnknownDevice::GenerationUnlisted(12),
        ),
        (
            [[1u32, 0].as_bytes(), media.as_bytes()].concat(),
            UnknownDevice::GenerationUnreported,
        ),
        ([1u32, 0].as_bytes().to_vec(), UnknownDevice::ReplyMalformed),
    ] {
        let node = Arc::new(FakeNode::new(move |cmd, args| {
            copier::query_listing(&gt_list, cmd, args)
        }));
        let (mut session, _) = session_on_node(&node, SessionId(1));
        let vm = create_vm(&mut session, 0);
        assert_eq!(
            bind(&mut session, vm, vec![run(&memory, 0, 1, ADDR)]),
            Err(MemoryError::Bind(MemoryBindError::UnknownDevice(unknown)))
        );
        assert_eq!(node.state().host_ranges(vm), []);
    }
}

#[test]
fn a_device_that_refuses_the_query_of_what_it_is_binds_no_memory() {
    let memory = memory(1, READ_WRITE);
    let (node, mut session, _) = super::session_with_events();
    let vm = create_vm(&mut session, 0);
    assert_eq!(
        bind(&mut session, vm, vec![run(&memory, 0, 1, ADDR)]),
        Err(MemoryError::Bind(MemoryBindError::DeviceQuery(
            Errno::ENODEV
        )))
    );
    assert_eq!(node.state().host_ranges(vm), []);
}

#[test]
fn an_unbind_and_session_drop_on_a_device_without_gt_list_query_succeed_without_querying() {
    let memory = memory(1, READ_WRITE);
    let (node, mut session, _) = super::session_with_events();
    let vm = create_vm(&mut session, 0);
    let page = page_size().get();

    assert_ran(bind_call(
        &mut session,
        vm,
        vec![run(&memory, 0, 1, ADDR)],
        &[],
    ));
    assert_eq!(Arc::strong_count(&memory), 2);
    assert_eq!(unbind(&mut session, vm, ADDR, page), Ok(()));
    assert_eq!(Arc::strong_count(&memory), 1);

    assert_ran(bind_call(
        &mut session,
        vm,
        vec![run(&memory, 0, 1, ADDR)],
        &[],
    ));
    assert_eq!(Arc::strong_count(&memory), 2);
    drop(session);
    assert_eq!(node.state().host_ranges(vm), []);
    assert_eq!(Arc::strong_count(&memory), 1);
}

#[test]
fn a_lost_session_binds_nothing_and_gives_no_file() {
    let (node, mut session, events) = session_on(20);
    let vm = create_vm(&mut session, 0);
    let queue = create_queue(&mut session, vm);
    let object = ObjectId::new(create(&mut session)).unwrap();
    assert_eq!(
        exec(&mut session, queue, &[]).unwrap(),
        Some(fence(queue, 1))
    );
    node.state().query_fails = Some(Errno::EINVAL);
    node.complete();
    assert_eq!(events.recv(), Ok(SessionEvent::Lost(Errno::EINVAL)));
    let memory = memory(1, READ_WRITE);
    assert_eq!(
        bind(&mut session, vm, vec![run(&memory, 0, 1, ADDR)]),
        Err(MemoryError::Lost)
    );
    assert_eq!(
        unbind(&mut session, vm, ADDR, page_size().get()),
        Err(MemoryError::Lost)
    );
    assert_eq!(
        session.object_file(object).err(),
        Some(ObjectFileError::Lost)
    );
    assert_eq!(node.state().host_ranges(vm), []);
}

#[test]
fn one_bind_call_keeps_mixed_operations_atomic_and_releases_their_memory() {
    let (node, mut session, vm) = session();
    let memory = memory(2, READ_WRITE);
    let page = page_size().get();
    assert_ran(bind_call(
        &mut session,
        vm,
        vec![run(&memory, 0, 1, ADDR), run(&memory, 1, 1, ADDR + page)],
        std::slice::from_ref(&(ADDR + 2 * page..ADDR + 3 * page)),
    ));
    assert_eq!(node.state().bind_fences, 1, "one ioctl for the whole bind");
    assert_eq!(
        Arc::strong_count(&memory),
        3,
        "one reference per mapped run"
    );
    assert_ran(bind_call(
        &mut session,
        vm,
        vec![],
        std::slice::from_ref(&(ADDR..ADDR + 2 * page)),
    ));
    assert_eq!(node.state().bind_fences, 2);
    assert_eq!(Arc::strong_count(&memory), 1);

    assert_ran(bind_call(
        &mut session,
        vm,
        vec![run(&memory, 0, 1, ADDR)],
        &[],
    ));
    let destroy = DrmXeVmDestroy {
        vm_id: vm,
        ..Default::default()
    };
    call_for_effect(&mut session, DRM_IOCTL_XE_VM_DESTROY, &destroy, &[]).unwrap();
    assert_eq!(Arc::strong_count(&memory), 1);
    let refused = bind_call(&mut session, vm, vec![run(&memory, 0, 1, ADDR)], &[]);
    assert!(matches!(refused, Err(CallError::Refused(Errno::EINVAL))));
    let second = create_vm(&mut session, 0);
    assert_ran(bind_call(
        &mut session,
        second,
        vec![run(&memory, 0, 1, ADDR)],
        &[],
    ));
    drop(session);
    assert_eq!(Arc::strong_count(&memory), 1);
}

#[test]
fn a_bind_call_runs_as_the_ioctl_that_it_names() {
    let (_node, mut session, vm) = session();
    let nr = WAIT_USER_FENCE;
    let call = BindCall {
        nr,
        vm: vm_id(vm),
        changes: Vec::new(),
        args: &[],
        segments: &[],
    };
    let unregistered = |error: CallError| match error {
        CallError::Denied(denied) => {
            matches!(*denied, Denied::Unregistered(denied_nr) if denied_nr == nr)
        }
        _ => false,
    };
    assert!(session.call(nr, &[], &[]).is_err_and(unregistered));
    assert!(session.bind_call(call).is_err_and(unregistered));
}

#[test]
fn overlapping_changes_of_one_bind_retain_memory_in_operation_order() {
    let (_node, mut session, vm) = session();
    let first = memory(1, READ_WRITE);
    let second = memory(1, READ_WRITE);
    let page = page_size().get();
    assert_ran(bind_call(
        &mut session,
        vm,
        vec![run(&first, 0, 1, ADDR)],
        &[],
    ));
    assert_ran(bind_changes(
        &mut session,
        vm,
        vec![
            MemoryChange::Unmap(ADDR..ADDR + page),
            MemoryChange::Map(run(&second, 0, 1, ADDR)),
        ],
    ));
    assert_eq!(Arc::strong_count(&first), 1);
    assert_eq!(Arc::strong_count(&second), 2);
    assert_ran(bind_changes(
        &mut session,
        vm,
        vec![
            MemoryChange::Map(run(&first, 0, 1, ADDR)),
            MemoryChange::Unmap(ADDR..ADDR + page),
        ],
    ));
    assert_eq!(Arc::strong_count(&first), 1);
    assert_eq!(Arc::strong_count(&second), 1);
}

#[test]
fn a_bind_call_that_the_kernel_fails_retains_no_memory() {
    let (node, mut session, vm) = session();
    let memory = memory(1, READ_WRITE);
    node.state().bind_fails = Some(Errno::EINVAL);
    let executed = bind_call(&mut session, vm, vec![run(&memory, 0, 1, ADDR)], &[]).unwrap();
    assert_eq!(executed.called.result, Err(Errno::EINVAL));
    assert_eq!(Arc::strong_count(&memory), 1);
}

#[test]
fn a_bind_call_with_an_unknown_result_loses_the_session_and_retains_both_mappings() {
    for old_remains in [false, true] {
        let (node, mut session, vm) = session();
        let old = memory(1, READ_WRITE);
        let new = memory(1, READ_WRITE);
        assert_ran(bind_call(
            &mut session,
            vm,
            vec![run(&old, 0, 1, ADDR)],
            &[],
        ));
        if old_remains {
            node.state().skip_binds = 1;
        }
        node.state().wait_fails.push(Errno::EIO);
        let failed = bind_call(&mut session, vm, vec![run(&new, 0, 1, ADDR)], &[]);
        assert!(matches!(failed, Err(CallError::Lost)));
        assert_eq!(Arc::strong_count(&old), 2);
        assert_eq!(Arc::strong_count(&new), 2);
        let expected = if old_remains { &old } else { &new };
        assert_eq!(
            node.state().host_ranges(vm),
            [HostRange {
                addr: ADDR,
                range: page_size().get(),
                address: at(expected, 0),
                read_only: false,
            }]
        );
        let later = bind_call(&mut session, vm, vec![run(&new, 0, 1, ADDR)], &[]);
        assert!(matches!(later, Err(CallError::Lost)));
        assert_eq!(node.state().bind_fences, 2, "no later ioctl runs");
        drop(session);
        assert_eq!(node.state().host_ranges(vm), []);
        assert_eq!(Arc::strong_count(&old), 1);
        assert_eq!(Arc::strong_count(&new), 1);
    }
}

#[test]
fn a_memory_watch_fires_on_the_actual_process_mapping() {
    let (_node, mut session, events) = session_on(20);
    let memory = memory(1, READ_WRITE);
    let watch = Watch {
        watch: WatchId(4),
        object: ObjectId::new(1).unwrap(),
        offset: 0,
        value: 0,
        mask: u64::MAX,
        compare: Compare::Equal,
        queue: None,
    };
    session
        .watch_memory(watch, MemoryWatch { memory, offset: 0 })
        .unwrap();
    assert_eq!(
        events.recv(),
        Ok(SessionEvent::WatchFired {
            watch: WatchId(4),
            result: Ok(()),
        })
    );
}

#[test]
fn an_object_is_mapped_through_the_file_of_its_session_from_its_offset() {
    let (node, mut session, _) = session_on(20);
    let object = ObjectId::new(create(&mut session)).unwrap();
    let file = session.object_file(object).unwrap();
    assert!(Arc::ptr_eq(&file.file, node.file()));
    assert_eq!(file.offset, mmap_offset(FIRST_HANDLE));
    assert_eq!(file.len, u64::from(SIZE));
    let unknown = ObjectId::new(object.get() + 1).unwrap();
    assert_eq!(
        session.object_file(unknown).err(),
        Some(ObjectFileError::UnknownObject(unknown))
    );
}
