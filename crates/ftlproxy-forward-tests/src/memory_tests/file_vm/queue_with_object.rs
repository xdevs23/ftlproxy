// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_core::walk::{Completion, DriverQueueState, Name, Residence, Visitor, VmRef};
use ftlproxy_file_vm_stand_in::uapi::{
    IOCTL_QUEUE_WITH_OBJECT_CREATE, QUEUE_OBJECT_SIZE, QueueWithObjectCreate,
};
use ftlproxy_guest::{Marshal, Pass};
use ftlproxy_wire::Errno;

use super::FileVmSetup;
use crate::memory_tests::{CREATOR, FIRST_ID, QUEUE, id, queue_id};
use crate::tests::{GUEST_PAGE_SIZE, Guest};

const NEW_OBJECT: Name = Name::NewObject {
    size: QUEUE_OBJECT_SIZE,
    residence: Residence::Host,
    vm: None,
    unknown: Errno::EINVAL,
    export_refused: None,
};

const NEW_VM: Name = Name::NewVm {
    completion: Completion::Syncobj,
};

const NEW_QUEUE: Name = Name::NewQueue {
    vm: VmRef::OfFile,
    unknown: Errno::EINVAL,
    state: DriverQueueState::new(0),
};

fn marshal_names(names: &[Name]) -> Result<(), Errno> {
    let mut setup = FileVmSetup::new(Some(Completion::Syncobj));
    let mut segments = Vec::new();
    let mut guest = Guest {
        now: 0,
        page_size: GUEST_PAGE_SIZE,
    };
    let mut marshal = Marshal::new(
        &mut setup.memory,
        &mut segments,
        &mut setup.file,
        &mut guest,
        Pass::Lengths,
    );
    names
        .iter()
        .try_for_each(|name| marshal.names(&mut 0, *name))
}

#[test]
fn a_call_that_creates_a_queue_and_an_object_gives_the_caller_both() {
    let mut setup = FileVmSetup::new(Some(Completion::Syncobj));
    let mut create = QueueWithObjectCreate::default();
    setup
        .forward(IOCTL_QUEUE_WITH_OBJECT_CREATE, &mut create)
        .unwrap();

    assert_eq!(create.queue, QUEUE);
    assert!(setup.file.queues.contains_key(&queue_id(QUEUE)));
    let (object, size) = &setup.file.handles[&create.object];
    assert_eq!(
        (object.id(CREATOR), *size),
        (Ok(id(FIRST_ID)), QUEUE_OBJECT_SIZE)
    );
    assert_ne!(
        create.object, FIRST_ID,
        "the id of the backend never reaches the caller"
    );
}

#[test]
fn a_failed_call_that_creates_a_queue_and_an_object_leaves_neither() {
    let mut setup = FileVmSetup::new(Some(Completion::Syncobj));
    setup.host.fail_next = Some(Errno::ENOMEM);
    let mut create = QueueWithObjectCreate::default();
    assert_eq!(
        setup.forward(IOCTL_QUEUE_WITH_OBJECT_CREATE, &mut create),
        Err(Errno::ENOMEM)
    );

    assert_eq!(create, QueueWithObjectCreate::default());
    assert!(setup.file.queues.is_empty());
    assert!(setup.file.handles.is_empty());
}

#[test]
fn a_call_creates_an_object_with_a_vm_or_a_queue() {
    assert_eq!(marshal_names(&[NEW_OBJECT, NEW_VM]), Ok(()));
    assert_eq!(marshal_names(&[NEW_QUEUE, NEW_OBJECT]), Ok(()));
}

#[test]
fn a_call_that_names_a_second_new_object_or_a_second_new_vm_or_queue_fails_with_eio() {
    let calls = [
        [NEW_OBJECT, NEW_OBJECT],
        [NEW_VM, NEW_VM],
        [NEW_QUEUE, NEW_QUEUE],
        [NEW_VM, NEW_QUEUE],
    ];
    for names in calls {
        assert_eq!(marshal_names(&names), Err(Errno::EIO), "{names:?}");
    }
}

#[test]
fn a_call_that_creates_a_queue_and_an_object_adds_no_queue_when_the_object_gets_no_handle() {
    let mut setup = FileVmSetup::new(Some(Completion::Syncobj));
    setup.file.handle_failure = Some(Errno::ENOMEM);
    let mut create = QueueWithObjectCreate::default();
    assert_eq!(
        setup.forward(IOCTL_QUEUE_WITH_OBJECT_CREATE, &mut create),
        Err(Errno::ENOMEM)
    );

    assert!(setup.file.queues.is_empty());
    assert_eq!(setup.file.created_without_handle(), Some(id(FIRST_ID)));
}
