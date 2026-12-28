// SPDX-License-Identifier: GPL-3.0-only

//! The emulation of a driver whose files each own one implicit VM, which its queues and its binds
//! use without naming it: the stand-in driver.

use ftlproxy_core::walk::Completion;
use ftlproxy_exec_emulated::Emulated;
use ftlproxy_executor::{
    CallError, InProcessExecutor, InProcessSession, MemoryError, SessionGroup, discard_events,
};
use ftlproxy_file_vm_stand_in::StandIn;
use ftlproxy_file_vm_stand_in::uapi::{
    AsyncVa, GEM_CREATE_HOST, GEM_CREATE_VM_PRIVATE, GemCreate, IOCTL_ASYNC_VA, IOCTL_GEM_CREATE,
    IOCTL_QUEUE_CREATE, IOCTL_UNION_OP, IOCTL_VA, QueueCreate, UnionOp, UnionOpIn, VA_OP_MAP,
    VA_OP_UNMAP, Va, VaOp,
};
use ftlproxy_uapi::ioc_nr;
use ftlproxy_wire::segment;
use ftlproxy_wire::session::{ObjectId, SessionVm};
use ftlproxy_wire::{Errno, SessionFile};
use zerocopy::{FromBytes, IntoBytes};

use super::{PAGE, call, call_for_effect, page, synthetic_snapshot_without_calls};

const ADDR: u64 = 0x10_0000;

fn session(file_vm: Option<Completion>) -> Box<dyn InProcessSession> {
    Emulated::new(
        StandIn::new(file_vm),
        synthetic_snapshot_without_calls(),
        page(),
    )
    .open_in_process(
        SessionGroup::distinct(),
        discard_events(),
        SessionFile::Render,
    )
    .unwrap()
}

fn create_with_flags(session: &mut dyn InProcessSession, flags: u32) -> Result<u32, Errno> {
    let create = GemCreate {
        size: PAGE,
        flags,
        handle: 0,
        map_offset: 0,
    };
    Ok(call(session, ioc_nr(IOCTL_GEM_CREATE), &create, &[])?.handle)
}

fn create(session: &mut dyn InProcessSession) -> u32 {
    create_with_flags(session, GEM_CREATE_HOST).unwrap()
}

fn va(session: &mut dyn InProcessSession, op: VaOp) -> Result<(), Errno> {
    let va = Va {
        num_ops: 1,
        pad: 0,
        ops: 0,
    };
    call_for_effect(session, ioc_nr(IOCTL_VA), &va, &op_segment(op))
}

fn async_va(session: &mut dyn InProcessSession, op: VaOp) -> Result<(), Errno> {
    let va = AsyncVa {
        num_ops: 1,
        ..AsyncVa::default()
    };
    call_for_effect(session, ioc_nr(IOCTL_ASYNC_VA), &va, &op_segment(op))
}

fn op_segment(op: VaOp) -> Vec<u8> {
    let mut segments = Vec::new();
    segment::append(&mut segments, op.as_bytes()).unwrap();
    segments
}

fn map(object: u32) -> VaOp {
    VaOp {
        handle: object,
        op: VA_OP_MAP,
        offset: 0,
        addr: ADDR,
        range: PAGE,
    }
}

#[test]
fn binds_run_in_the_vm_of_the_file_without_any_ioctl_that_creates_a_vm() {
    let mut session = session(Some(Completion::Syncobj));
    let object = create(&mut *session);
    va(&mut *session, map(object)).unwrap();
    let unmap = VaOp {
        op: VA_OP_UNMAP,
        addr: ADDR,
        range: PAGE,
        ..VaOp::default()
    };
    va(&mut *session, unmap).unwrap();
    assert_eq!(session.unbind(SessionVm::OfFile, ADDR, PAGE), Ok(()));
}

#[test]
fn an_asynchronous_bind_into_the_vm_of_the_file_runs_once_the_default_bind_queue_is_requested() {
    let mut session = session(Some(Completion::Syncobj));
    let object = create(&mut *session);
    assert_eq!(async_va(&mut *session, map(object)), Err(Errno::EINVAL));

    let bind_queue = session.default_bind_queue(SessionVm::OfFile);
    assert!(bind_queue.is_ok(), "{bind_queue:?}");
    assert_eq!(async_va(&mut *session, map(object)), Ok(()));
}

#[test]
fn a_request_for_the_default_bind_queue_fails_with_enoent_when_files_do_not_have_vms() {
    let mut session = session(None);
    assert!(matches!(
        session.default_bind_queue(SessionVm::OfFile),
        Err(CallError::Refused(Errno::ENOENT))
    ));
}

#[test]
fn an_emulation_runs_no_queue_even_in_the_vm_of_the_file() {
    let mut session = session(Some(Completion::Syncobj));
    let created = call(
        &mut *session,
        ioc_nr(IOCTL_QUEUE_CREATE),
        &QueueCreate::default(),
        &[],
    );
    assert_eq!(created, Err(Errno::EOPNOTSUPP));
}

#[test]
fn a_driver_whose_files_own_no_vm_refuses_binds_that_use_one() {
    let mut session = session(None);
    let object = create(&mut *session);
    assert_eq!(va(&mut *session, map(object)), Err(Errno::EINVAL));
    assert_eq!(
        create_with_flags(&mut *session, GEM_CREATE_HOST | GEM_CREATE_VM_PRIVATE),
        Err(Errno::ENOENT)
    );
    assert_eq!(
        session.unbind(SessionVm::OfFile, ADDR, PAGE),
        Err(MemoryError::UnknownVm(SessionVm::OfFile))
    );
}

#[test]
fn an_object_private_to_the_vm_of_the_file_binds_in_it_and_refuses_export() {
    let mut session = session(Some(Completion::Syncobj));
    let private =
        create_with_flags(&mut *session, GEM_CREATE_HOST | GEM_CREATE_VM_PRIVATE).unwrap();
    va(&mut *session, map(private)).unwrap();
    assert!(matches!(
        session.export(ObjectId::new(private).unwrap()),
        Err(CallError::Refused(Errno::EPERM))
    ));
}

#[test]
fn an_emulation_refuses_union_returned_outputs_instead_of_faking_them() {
    let mut session = session(Some(Completion::Syncobj));
    let obj = create(&mut *session);
    let input = UnionOpIn {
        handle: obj,
        must_be_zero: 0,
        data_ptr: 0,
        data_len: 0,
        tail_handle: obj,
        tail_ptr: 0,
        tail_len: 0,
        pad: 0,
    };
    let arg = UnionOp::read_from_bytes(input.as_bytes()).unwrap();
    let result = call(&mut *session, ioc_nr(IOCTL_UNION_OP), &arg, &[]);
    assert_eq!(result, Err(Errno::EOPNOTSUPP));
}
