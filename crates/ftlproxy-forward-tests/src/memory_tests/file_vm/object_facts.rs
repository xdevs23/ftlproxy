// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_core::walk::{Completion, Dir, FactObject, ObjectFact, Visitor, Walk};
use ftlproxy_file_vm_stand_in::uapi::{
    GEM_CREATE_HOST, GemCreate, GemInfo, IOCTL_GEM_CREATE, IOCTL_GEM_INFO,
};
use ftlproxy_guest::{Marshal, Pass};
use ftlproxy_wire::Errno;
use zerocopy::FromBytes;

use super::{FileVmSetup, HOST_GPU_PAGE};
use crate::memory_tests::file::mmap_offset;
use crate::memory_tests::{FIRST_ID, id};
use crate::tests::{BASE, GUEST_PAGE_SIZE, Guest};

fn host_create() -> GemCreate {
    GemCreate {
        size: GUEST_PAGE_SIZE.get(),
        flags: GEM_CREATE_HOST,
        ..GemCreate::default()
    }
}

#[test]
fn a_gem_create_call_returns_the_mmap_offset_and_the_size_from_the_guest_file() {
    let mut setup = FileVmSetup::new(Some(Completion::Syncobj));
    let mut create = host_create();
    setup.forward(IOCTL_GEM_CREATE, &mut create).unwrap();
    let sent = GemCreate::read_from_bytes(&setup.host.sent[0].args).unwrap();
    assert_eq!(
        sent.size,
        GUEST_PAGE_SIZE.get(),
        "the host gets the size that the caller passed"
    );
    assert!(GUEST_PAGE_SIZE.get() < HOST_GPU_PAGE);
    assert_eq!(create.size, GUEST_PAGE_SIZE.get());
    assert_eq!(create.map_offset, mmap_offset(create.handle));
}

#[test]
fn an_info_call_returns_the_mmap_offset_and_the_size_from_the_guest_file() {
    let mut setup = FileVmSetup::new(Some(Completion::Syncobj));
    let handle = setup.create(GEM_CREATE_HOST);
    let mut info = GemInfo {
        handle,
        ..GemInfo::default()
    };
    setup.forward(IOCTL_GEM_INFO, &mut info).unwrap();
    let guest = GemInfo {
        handle,
        pad: 0,
        size: GUEST_PAGE_SIZE.get(),
        map_offset: mmap_offset(handle),
    };
    assert_eq!(info, guest);
}

#[test]
fn a_failed_info_call_returns_the_values_that_the_caller_passed() {
    let mut setup = FileVmSetup::new(Some(Completion::Syncobj));
    let handle = setup.create(GEM_CREATE_HOST);
    setup.host.fail_next = Some(Errno::ENOENT);
    let passed = GemInfo {
        handle,
        pad: 0,
        size: 7,
        map_offset: 9,
    };
    let mut info = passed;
    assert_eq!(setup.forward(IOCTL_GEM_INFO, &mut info), Err(Errno::ENOENT));
    assert_eq!(info, passed);
}

#[test]
fn a_gem_create_call_fails_without_a_handle_when_the_guest_file_fails_to_return_an_object_fact() {
    let mut setup = FileVmSetup::new(Some(Completion::Syncobj));
    setup.file.fact_failure = Some(Errno::ENOMEM);
    let mut create = host_create();
    let created = setup.forward(IOCTL_GEM_CREATE, &mut create);
    assert_eq!(created, Err(Errno::ENOMEM));
    assert!(setup.file.handles.is_empty());
    assert_eq!(
        setup.file.created_without_handle(),
        Some(id(FIRST_ID)),
        "the object has its home on the backend, which releases the object when it goes"
    );
}

struct SizeOfNewObject;

impl Walk for SizeOfNewObject {
    type Struct = u64;

    fn walk<V: Visitor>(size: &mut u64, v: &mut V) -> Result<(), V::Error> {
        v.object_fact(size, FactObject::New, ObjectFact::Size)
    }
}

#[test]
fn a_fact_in_the_structs_of_an_array_fails_with_eio_before_the_call_is_sent() {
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
    assert_eq!(
        marshal.object_fact(&mut 0, FactObject::New, ObjectFact::Size),
        Ok(())
    );
    let mut sizes = BASE;
    assert_eq!(
        marshal.array::<SizeOfNewObject>(&mut sizes, 1, Dir::InOut),
        Err(Errno::EIO)
    );
}
