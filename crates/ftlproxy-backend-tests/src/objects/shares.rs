// SPDX-License-Identifier: GPL-3.0-only

use std::os::unix::fs::{FileExt, MetadataExt};
use std::sync::Arc;

use ftlproxy_backend_objects::{Failure, Shares};
use ftlproxy_executor::CallError;
use ftlproxy_residency_mirrored::Mirrored;
use ftlproxy_wire::session::{ExportId, SessionEvent};
use ftlproxy_wire::{Errno, SessionId, ShareId};
use ftlproxy_xe::testing::{EXEC, VM_BIND};
use vm_memory::{Bytes, GuestAddress};

use super::recording_session::{RecordedRequest, point};
use super::setup::{Device, Setup, run};
use super::{MAP, PAGE_SIZE, RAM};
use crate::recorded_requests::RecordedRequests;

const SHARE: ShareId = ShareId(3);

/// Two sessions of one mirrored device: the exporter has shared one object, which the importer
/// received.
struct Sharing {
    exporter: Setup,
    importer: Setup,
    object: u32,
    received: u32,
    released: RecordedRequests<ExportId>,
}

fn sessions() -> (Setup, Setup, RecordedRequests<ExportId>) {
    let device = Device::new();
    let released = RecordedRequests::default();
    let record = released.clone();
    let shares = Arc::new(Shares::new(Arc::new(move |export| record.push(export))));
    let exporter = device.session(Arc::new(Mirrored), SessionId(1), shares.clone());
    let importer = device.session(Arc::new(Mirrored), SessionId(2), shares);
    (exporter, importer, released)
}

/// Shares the object that `create` makes in the exporter.
fn sharing(create: impl FnOnce(&mut Setup) -> u32) -> Sharing {
    let (mut exporter, mut importer, released) = sessions();
    let object = create(&mut exporter);
    exporter.forget_seen();
    exporter.export(object, SHARE).unwrap();
    let received = importer.import(SHARE).unwrap();
    assert_eq!(exporter.seen(), [RecordedRequest::Export(object)]);
    assert_eq!(importer.seen(), [RecordedRequest::Import(ExportId(object))]);
    Sharing {
        exporter,
        importer,
        object,
        received,
        released,
    }
}

fn in_guest_ram(setup: &mut Setup) -> u32 {
    setup.create(&[run(RAM, 1)])
}

fn on_the_host(setup: &mut Setup) -> u32 {
    setup.create_in_vram(1)
}

/// Binds `object` in a VM of its own, and gives that VM.
fn bound(setup: &mut Setup, object: u32) -> u32 {
    let vm = setup.vm();
    setup.bind(vm, MAP, object, 0, PAGE_SIZE);
    setup.forget_seen();
    vm
}

/// Closes the session of `setup` with all its objects.
fn close_session(setup: Setup) {
    drop(setup);
}

#[test]
fn a_guest_change_that_one_session_wrote_to_the_host_is_not_written_again_by_the_other() {
    let Sharing {
        mut exporter,
        mut importer,
        object,
        received,
        ..
    } = sharing(in_guest_ram);
    let exporting_vm = bound(&mut exporter, object);
    let importing_vm = bound(&mut importer, received);
    exporter
        .memory
        .write_slice(&[3; 8], GuestAddress(RAM + 64))
        .unwrap();
    exporter.bind(exporting_vm, MAP, object, 0x10_0000, PAGE_SIZE);
    let written = RecordedRequest::Write(vec![(object, 64, vec![3; 8])]);
    assert_eq!(exporter.seen(), [written, RecordedRequest::Call(VM_BIND)]);
    importer.bind(importing_vm, MAP, received, 0x10_0000, PAGE_SIZE);
    assert_eq!(
        importer.seen(),
        [RecordedRequest::Call(VM_BIND)],
        "the host object already has the change"
    );
}

#[test]
fn a_gpu_change_that_one_session_read_back_is_no_guest_change_for_the_other() {
    let Sharing {
        mut exporter,
        mut importer,
        object,
        received,
        ..
    } = sharing(in_guest_ram);
    let exporting_vm = bound(&mut exporter, object);
    let importing_vm = bound(&mut importer, received);
    let queue = importer.queue(importing_vm);
    importer.exec(queue);
    importer.executor.change(received, (128, vec![9; 16]));
    importer.forget_seen();
    let signalled = [SessionEvent::FenceSignalled(point(1))];
    assert_eq!(importer.report(&signalled), signalled);
    assert_eq!(importer.guest(RAM + 128, 16), [9; 16]);
    exporter.bind(exporting_vm, MAP, object, 0x10_0000, PAGE_SIZE);
    assert_eq!(
        exporter.seen(),
        [RecordedRequest::Call(VM_BIND)],
        "the bytes of the GPU are no change of the guest"
    );
}

#[test]
fn a_mirror_whose_exporter_closed_writes_guest_changes_through_the_importer() {
    let Sharing {
        exporter,
        mut importer,
        received,
        released,
        ..
    } = sharing(in_guest_ram);
    close_session(exporter);
    assert_eq!(released.take(), [], "the share holds the export");
    let vm = bound(&mut importer, received);
    importer
        .memory
        .write_slice(&[4; 8], GuestAddress(RAM + 8))
        .unwrap();
    let queue = importer.queue(vm);
    importer.forget_seen();
    importer.exec(queue);
    let written = RecordedRequest::Write(vec![(received, 8, vec![4; 8])]);
    assert_eq!(importer.seen(), [written, RecordedRequest::Call(EXEC)]);
}

#[test]
fn a_host_object_whose_exporter_closed_maps_the_copy_that_the_exporter_made() {
    let Sharing {
        mut exporter,
        mut importer,
        object,
        received,
        ..
    } = sharing(on_the_host);
    let exporter_offset = exporter.map(object).unwrap();
    let len = u32::try_from(PAGE_SIZE).unwrap();
    assert_eq!(exporter.seen(), [RecordedRequest::Read(object, 0, len)]);
    let copy = exporter.frontend.mapped_file(exporter_offset);
    copy.write_all_at(&[6; 4], 32).unwrap();
    close_session(exporter);
    let importer_offset = importer.map(received).unwrap();
    assert_eq!(importer.seen(), [], "the importer reads no copy of its own");
    let mapped = importer.frontend.mapped_file(importer_offset);
    assert_eq!(
        mapped.metadata().unwrap().ino(),
        copy.metadata().unwrap().ino()
    );
    let mut bytes = [0; 8];
    mapped.read_exact_at(&mut bytes, 30).unwrap();
    assert_eq!(bytes, [5, 5, 6, 6, 6, 6, 5, 5]);
    let vm = importer.vm();
    importer.forget_seen();
    importer.bind(vm, MAP, received, 0, PAGE_SIZE);
    let written = RecordedRequest::Write(vec![(received, 32, vec![6; 4])]);
    assert_eq!(
        importer.seen(),
        [written, RecordedRequest::Call(VM_BIND)],
        "the change that the exporter left unwritten goes to the host through the importer"
    );
}

#[test]
fn a_change_to_a_shared_copy_is_written_to_the_host_once() {
    let Sharing {
        mut exporter,
        mut importer,
        object,
        received,
        ..
    } = sharing(on_the_host);
    let exporting_vm = bound(&mut exporter, object);
    let importing_vm = bound(&mut importer, received);
    let offset = importer.map(received).unwrap();
    importer.forget_seen();
    let copy = importer.frontend.mapped_file(offset);
    copy.write_all_at(&[7; 8], 4).unwrap();
    importer.bind(importing_vm, MAP, received, 0x10_0000, PAGE_SIZE);
    let written = RecordedRequest::Write(vec![(received, 4, vec![7; 8])]);
    assert_eq!(importer.seen(), [written, RecordedRequest::Call(VM_BIND)]);
    exporter.bind(exporting_vm, MAP, object, 0x10_0000, PAGE_SIZE);
    assert_eq!(exporter.seen(), [RecordedRequest::Call(VM_BIND)]);
}

/// The region holds a source in one range at a time, so a copy shared by two sessions maps for
/// one of them until that one closes its object.
#[test]
fn a_shared_copy_maps_into_the_region_for_one_session_at_a_time() {
    let Sharing {
        mut exporter,
        mut importer,
        object,
        received,
        ..
    } = sharing(on_the_host);
    let offset = importer.map(received).unwrap();
    assert!(matches!(
        exporter.map(object),
        Err(Failure::Call(CallError::Refused(Errno::EIO)))
    ));
    importer.close(received);
    assert_eq!(exporter.map(object).unwrap(), offset);
}

#[test]
fn an_object_that_the_session_lacks_is_not_shared() {
    let (mut exporter, mut importer, released) = sessions();
    let missing = exporter.export(9, SHARE);
    assert!(matches!(
        missing,
        Err(Failure::Call(CallError::Refused(Errno::ENOENT)))
    ));
    assert_eq!(exporter.seen(), []);
    assert!(matches!(
        importer.import(SHARE),
        Err(Failure::Call(CallError::Refused(Errno::ENOENT)))
    ));
    assert_eq!(importer.seen(), []);
    assert_eq!(released.take(), []);
}

#[test]
fn a_second_share_under_one_id_releases_its_export() {
    let Sharing {
        mut exporter,
        object,
        released,
        ..
    } = sharing(on_the_host);
    let refused = exporter.export(object, SHARE);
    assert!(matches!(
        refused,
        Err(Failure::Call(CallError::Refused(Errno::EEXIST)))
    ));
    assert_eq!(released.take(), [ExportId(object)]);
}
