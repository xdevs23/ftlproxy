// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeMap;
use std::io;
use std::num::NonZeroU64;

use ftlproxy_core::character::VendorFile;
use ftlproxy_core::drm::GemCloseArgs;
use ftlproxy_exec_emulated::Emulated;
use ftlproxy_exec_snapshot::{Origin, Snapshot, SnapshotDrm, SnapshotIdentity};
use ftlproxy_executor::{
    BindCall, CallError, Executor, InProcessExecutor, InProcessSession, MemoryError, SessionGroup,
    discard_events,
};
use ftlproxy_host_driver::sweep::{Recorded, Replied};
use ftlproxy_uapi::drm::DRM_IOCTL_GEM_CLOSE;
use ftlproxy_uapi::ioc_nr;
use ftlproxy_uapi_xe::*;
use ftlproxy_wire::session::{ChangeList, ObjectId, QueueId, Range, SessionVm, VmId};
use ftlproxy_wire::{Errno, PciConfigHeader, SessionFile};
use ftlproxy_xe::Xe;
use ftlproxy_xe::nr::DEVICE_QUERY;
use ftlproxy_xe::nr::{GEM_CREATE, VM_BIND, VM_CREATE, VM_DESTROY};
use rustix::fs::{SealFlags, fcntl_get_seals};
use zerocopy::{FromBytes, Immutable, IntoBytes};

use crate::no_extensions;

mod bind_queue;
mod file_vm;

const GEM_CLOSE: u32 = ioc_nr(DRM_IOCTL_GEM_CLOSE);
const PAGE: u64 = 4096;

fn page() -> NonZeroU64 {
    NonZeroU64::new(PAGE).unwrap()
}

fn synthetic_snapshot_without_calls() -> Snapshot {
    Snapshot {
        format: Snapshot::FORMAT,
        origin: Origin::Synthetic {
            description: "no calls".into(),
        },
        identity: SnapshotIdentity {
            pci_config: PciConfigHeader([0; 64]),
            drm: SnapshotDrm {
                major: 1,
                minor: 1,
                patch: 0,
                name: "xe".into(),
                date: "0".into(),
                desc: "emulated".into(),
            },
            character_minors: Vec::new(),
        },
        calls: Vec::new(),
        character_calls: BTreeMap::new(),
    }
}

fn session() -> Box<dyn InProcessSession> {
    session_with_page(page())
}

fn session_with_page(page: NonZeroU64) -> Box<dyn InProcessSession> {
    Emulated::new(
        VendorFile::render(Xe),
        synthetic_snapshot_without_calls(),
        page,
    )
    .open_in_process(
        SessionGroup::distinct(),
        discard_events(),
        SessionFile::Render,
    )
    .unwrap()
}

#[test]
fn an_emulation_replies_as_its_snapshot_does() {
    let query = DrmXeDeviceQuery {
        query: DRM_XE_DEVICE_QUERY_ENGINES,
        ..Default::default()
    };
    let with_a_call = Snapshot {
        calls: vec![Recorded {
            nr: DEVICE_QUERY,
            args: query.as_bytes().to_vec(),
            segments: Vec::new(),
            reply: Replied::Returned {
                args: query.as_bytes().to_vec(),
                segments: Vec::new(),
            },
        }],
        ..synthetic_snapshot_without_calls()
    };
    assert!(
        !Emulated::new(
            VendorFile::render(Xe),
            synthetic_snapshot_without_calls(),
            page()
        )
        .replies()
    );
    assert!(Emulated::new(VendorFile::render(Xe), with_a_call, page()).replies());
}

fn call_bytes(
    session: &mut dyn InProcessSession,
    nr: u32,
    args: &[u8],
    segments: &[u8],
) -> Result<Vec<u8>, Errno> {
    let executed = session.call(nr, args, segments);
    let called = executed.map_err(|error| error.errno())?.called;
    assert_eq!(called.result?, Vec::<u8>::new());
    Ok(called.args)
}

fn call<T: IntoBytes + FromBytes + Immutable>(
    session: &mut dyn InProcessSession,
    nr: u32,
    args: &T,
    segments: &[u8],
) -> Result<T, Errno> {
    let returned = call_bytes(session, nr, args.as_bytes(), segments)?;
    Ok(T::read_from_bytes(&returned).unwrap())
}

fn call_for_effect<T: IntoBytes + Immutable>(
    session: &mut dyn InProcessSession,
    nr: u32,
    args: &T,
    segments: &[u8],
) -> Result<(), Errno> {
    let returned = call_bytes(session, nr, args.as_bytes(), segments)?;
    assert_eq!(returned, args.as_bytes(), "the argument struct comes back");
    Ok(())
}

fn create(session: &mut dyn InProcessSession, size: u64) -> Result<u32, Errno> {
    let create = DrmXeGemCreate {
        size,
        placement: 1,
        cpu_caching: DRM_XE_GEM_CPU_CACHING_WB.try_into().unwrap(),
        ..Default::default()
    };
    Ok(call(session, GEM_CREATE, &create, &no_extensions())?.handle)
}

fn vm(session: &mut dyn InProcessSession) -> u32 {
    let create = DrmXeVmCreate::default();
    call(session, VM_CREATE, &create, &[]).unwrap().vm_id
}

fn default_bind_queue(session: &mut dyn InProcessSession, vm: u32) -> Result<QueueId, Errno> {
    let vm = SessionVm::Created(VmId::new(vm).unwrap());
    session
        .default_bind_queue(vm)
        .map_err(|error| error.errno())
}

fn bind(
    session: &mut dyn InProcessSession,
    vm: u32,
    op: u32,
    obj: u32,
    addr: u64,
    range: u64,
) -> Result<(), Errno> {
    let mut bind = DrmXeVmBind {
        vm_id: vm,
        num_binds: 1,
        ..Default::default()
    };
    let one: &mut DrmXeVmBindOp = zerocopy::transmute_mut!(&mut bind.anon_1);
    (one.op, one.obj, one.addr, one.range) = (op, obj, addr, range);
    call_for_effect(session, VM_BIND, &bind, &[])
}

fn close(session: &mut dyn InProcessSession, handle: u32) -> Result<(), Errno> {
    let close = GemCloseArgs { handle, pad: 0 };
    call_for_effect(session, GEM_CLOSE, &close, &[])
}

#[test]
fn objects_hold_what_was_written_to_them_until_they_close() {
    let mut session = session();
    let object = create(&mut *session, 2 * PAGE).unwrap();
    let mut changes = ChangeList::<Vec<u8>>::new();
    changes
        .push(ObjectId::new(object).unwrap(), PAGE - 2, &[1, 2, 3, 4])
        .unwrap();
    session.write(changes.shared()).unwrap();
    let range = Range {
        object: ObjectId::new(object).unwrap(),
        offset: PAGE - 4,
        len: 8,
    };
    assert_eq!(session.read(range).unwrap(), [0, 0, 1, 2, 3, 4, 0, 0]);

    close(&mut *session, object).unwrap();
    assert!(matches!(
        session.read(range),
        Err(CallError::Refused(Errno::ENOENT))
    ));
    assert_eq!(close(&mut *session, object), Err(Errno::EINVAL));
}

#[test]
fn binds_run_on_their_vm_until_it_is_destroyed() {
    let mut session = session();
    let object = create(&mut *session, 2 * PAGE).unwrap();
    let vm = vm(&mut *session);
    let bind_queue = default_bind_queue(&mut *session, vm);
    assert!(bind_queue.is_ok(), "{bind_queue:?}");
    bind(
        &mut *session,
        vm,
        DRM_XE_VM_BIND_OP_MAP,
        object,
        0x10_0000,
        2 * PAGE,
    )
    .unwrap();
    bind(
        &mut *session,
        vm,
        DRM_XE_VM_BIND_OP_UNMAP,
        0,
        0x10_0000,
        PAGE,
    )
    .unwrap();

    let destroy = DrmXeVmDestroy {
        vm_id: vm,
        ..Default::default()
    };
    call_for_effect(&mut *session, VM_DESTROY, &destroy, &[]).unwrap();
    assert_eq!(
        call_for_effect(&mut *session, VM_DESTROY, &destroy, &[]),
        Err(Errno::ENOENT)
    );
}

#[test]
fn a_bind_call_emulates_the_ioctl_that_it_names() {
    let mut session = session();
    let vm = vm(&mut *session);
    let destroy = DrmXeVmDestroy {
        vm_id: vm,
        ..Default::default()
    };
    let destroyed = session.bind_call(BindCall {
        nr: VM_DESTROY,
        vm: SessionVm::Created(VmId::new(vm).unwrap()),
        changes: Vec::new(),
        args: destroy.as_bytes(),
        segments: &[],
        max_return_segments: u32::MAX,
    });
    assert_eq!(destroyed.unwrap().called.result, Ok(Vec::new()));
    let vm = SessionVm::Created(VmId::new(vm).unwrap());
    assert_eq!(
        session.unbind(vm, 0, PAGE),
        Err(MemoryError::UnknownVm(vm)),
        "the VM is gone"
    );
}

#[test]
fn a_call_that_fails_changes_nothing() {
    let mut session = session();
    let object = create(&mut *session, PAGE).unwrap();
    let vm = vm(&mut *session);
    let unknown = object + 1;
    let map = DRM_XE_VM_BIND_OP_MAP;
    assert_eq!(
        bind(&mut *session, vm, map, unknown, 0, PAGE),
        Err(Errno::ENOENT)
    );
    assert_eq!(
        bind(&mut *session, vm + 1, map, object, 0, PAGE),
        Err(Errno::EINVAL)
    );
    assert_eq!(create(&mut *session, PAGE + 1), Err(Errno::EINVAL));
    assert_eq!(
        create(&mut *session, PAGE),
        Ok(object + 1),
        "no id went to the failed create"
    );
}

#[test]
fn an_object_takes_whole_pages_of_a_host_with_pages_of_16_kib() {
    let mut session = session_with_page(NonZeroU64::new(16 * 1024).unwrap());
    assert_eq!(create(&mut *session, PAGE), Err(Errno::EINVAL));
    assert!(create(&mut *session, 4 * PAGE).is_ok());
}

#[test]
fn the_file_of_an_object_refuses_to_shrink() {
    let mut session = session();
    let object = ObjectId::new(create(&mut *session, PAGE).unwrap()).unwrap();
    let file = session.object_file(object).unwrap().file;
    let seals = fcntl_get_seals(&*file).unwrap();
    assert!(seals.contains(SealFlags::SHRINK), "sealed with {seals:?}");
    assert_eq!(
        file.set_len(0).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    assert_eq!(file.metadata().unwrap().len(), PAGE);
}

#[test]
fn a_call_that_names_nothing_gets_the_reply_of_the_snapshot() {
    let mut session = session();
    let query = DrmXeDeviceQuery {
        query: DRM_XE_DEVICE_QUERY_ENGINES,
        ..Default::default()
    };
    let replied = session.call(DEVICE_QUERY, query.as_bytes(), &[]);
    assert!(
        matches!(replied, Err(CallError::Refused(Errno::EIO))),
        "not recorded"
    );
}

#[test]
fn an_emulated_object_moves_to_another_session_through_an_export() {
    let emulated = Emulated::new(
        VendorFile::render(Xe),
        synthetic_snapshot_without_calls(),
        page(),
    );
    let mut exporter = emulated
        .open_in_process(
            SessionGroup::distinct(),
            discard_events(),
            SessionFile::Render,
        )
        .unwrap();
    let mut importer = emulated
        .open_in_process(
            SessionGroup::distinct(),
            discard_events(),
            SessionFile::Render,
        )
        .unwrap();
    let object = create(&mut *exporter, PAGE).unwrap();
    let mut changes = ChangeList::<Vec<u8>>::new();
    changes
        .push(ObjectId::new(object).unwrap(), PAGE - 2, &[1, 2])
        .unwrap();
    exporter.write(changes.shared()).unwrap();
    let export = exporter.export(ObjectId::new(object).unwrap()).unwrap();
    assert!(matches!(
        exporter.import(export),
        Err(CallError::Refused(Errno::EEXIST))
    ));
    close(&mut *exporter, object).unwrap();
    drop(exporter);
    let moved = importer.import(export).unwrap();
    let end = |len| Range {
        object: moved,
        offset: PAGE - 2,
        len,
    };
    assert_eq!(importer.read(end(2)).unwrap(), [1, 2]);
    assert!(matches!(
        importer.read(end(3)),
        Err(CallError::Refused(Errno::EINVAL))
    ));
    assert_eq!(emulated.release_export(export), Ok(()));
    assert!(matches!(
        importer.import(export),
        Err(CallError::Refused(Errno::ENOENT))
    ));
    assert_eq!(emulated.release_export(export), Err(Errno::ENOENT));
}
