// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_backend_objects::Failure;
use ftlproxy_uapi::narrow;
use ftlproxy_uapi_xe::*;
use ftlproxy_wire::Errno;
use ftlproxy_wire::pages::PageRun;
use ftlproxy_xe::testing::{EXEC, GEM_CREATE, VM_BIND};
use vm_memory::{Bytes, GuestAddress};

use super::recording_session::RecordedRequest;
use super::setup::{Setup, run};
use super::{MAP, PAGE_SIZE, RAM, RAM_LEN};
use crate::no_extensions;

#[test]
fn a_bind_writes_the_bytes_that_changed_in_its_object_before_it_runs() {
    let mut setup = Setup::new();
    let object = setup.create(&[run(RAM + 0x3000, 1), run(RAM + 0x1000, 1)]);
    let vm = setup.vm();
    setup
        .memory
        .write_slice(&[0xab; 8], GuestAddress(RAM + 0x1000 + 16))
        .unwrap();
    setup.forget_seen();

    setup.bind(vm, MAP, object, 0x10_0000, 2 * PAGE_SIZE);
    let written = RecordedRequest::Write(vec![(object, PAGE_SIZE + 16, vec![0xab; 8])]);
    assert_eq!(setup.seen(), [written, RecordedRequest::Call(VM_BIND)]);

    setup.bind(vm, MAP, object, 0x20_0000, PAGE_SIZE);
    assert_eq!(
        setup.seen(),
        [RecordedRequest::Call(VM_BIND)],
        "nothing changed since"
    );
}

#[test]
fn a_bind_writes_the_objects_that_it_maps_and_no_other() {
    let mut setup = Setup::new();
    let (one, two) = (
        setup.create(&[run(RAM, 1)]),
        setup.create(&[run(RAM + 0x1000, 1)]),
    );
    let vm = setup.vm();
    setup.bind(vm, MAP, one, 0, PAGE_SIZE);
    setup
        .memory
        .write_slice(&[1; 4096], GuestAddress(RAM))
        .unwrap();
    setup.forget_seen();

    setup.bind(vm, MAP, two, PAGE_SIZE, PAGE_SIZE);
    let message = format!("{one} changed, but the bind maps {two} alone");
    assert_eq!(setup.seen(), [RecordedRequest::Call(VM_BIND)], "{message}");

    setup.bind(vm, DRM_XE_VM_BIND_OP_UNMAP, 0, 0, PAGE_SIZE);
    assert_eq!(
        setup.seen(),
        [RecordedRequest::Call(VM_BIND)],
        "an unmap maps nothing"
    );
    setup.bind(vm, MAP, one, 0x10_0000, PAGE_SIZE);
    let written = RecordedRequest::Write(vec![(one, 0, vec![1; 4096])]);
    assert_eq!(setup.seen(), [written, RecordedRequest::Call(VM_BIND)]);
}

#[test]
fn a_closed_object_gets_no_more_writes() {
    let mut setup = Setup::new();
    let object = setup.create(&[run(RAM, 1)]);
    let vm = setup.vm();
    setup.bind(vm, MAP, object, 0, PAGE_SIZE);
    setup.close(object);
    setup
        .memory
        .write_slice(&[9; 4096], GuestAddress(RAM))
        .unwrap();
    setup.forget_seen();
    let other = setup.create(&[run(RAM + 0x1000, 1)]);
    setup.bind(vm, MAP, other, PAGE_SIZE, PAGE_SIZE);
    assert_eq!(
        setup.seen(),
        [
            RecordedRequest::Call(GEM_CREATE),
            RecordedRequest::Call(VM_BIND)
        ]
    );
}

#[test]
fn pages_outside_guest_ram_or_of_another_size_never_reach_the_executor() {
    let mut setup = Setup::new();
    let create = DrmXeGemCreate {
        size: 2 * PAGE_SIZE,
        placement: 1,
        cpu_caching: const { narrow(DRM_XE_GEM_CPU_CACHING_WB) },
        ..Default::default()
    };
    let no_extensions = no_extensions();
    let outside = [run(RAM + RAM_LEN as u64 - PAGE_SIZE, 2)];
    let short = [run(RAM, 1)];
    let unaligned = [PageRun {
        addr: RAM + 8,
        len: 2 * PAGE_SIZE,
    }];
    for runs in [&outside[..], &short, &unaligned] {
        let created = setup.call(GEM_CREATE, &create, &no_extensions, Some(runs));
        assert!(matches!(
            created,
            Err(Failure::Refused {
                errno: Errno::EINVAL,
                ..
            })
        ));
    }
    assert_eq!(setup.seen(), []);
}

#[test]
fn an_exec_writes_the_objects_that_the_vm_of_its_queue_maps() {
    let mut setup = Setup::new();
    let (bound, unbound) = (
        setup.create(&[run(RAM, 1)]),
        setup.create(&[run(RAM + 0x1000, 1)]),
    );
    let vm = setup.vm();
    setup.bind(vm, MAP, bound, 0, PAGE_SIZE);
    let queue = setup.queue(vm);
    for addr in [RAM, RAM + 0x1000] {
        setup
            .memory
            .write_slice(&[3; 4096], GuestAddress(addr))
            .unwrap();
    }
    setup.forget_seen();

    setup.exec(queue);
    let written = RecordedRequest::Write(vec![(bound, 0, vec![3; 4096])]);
    assert_eq!(
        setup.seen(),
        [written, RecordedRequest::Call(EXEC)],
        "{unbound} is not bound"
    );

    setup.bind(vm, DRM_XE_VM_BIND_OP_UNMAP, 0, 0, PAGE_SIZE);
    setup
        .memory
        .write_slice(&[4; 4096], GuestAddress(RAM))
        .unwrap();
    setup.forget_seen();
    setup.exec(queue);
    assert_eq!(
        setup.seen(),
        [RecordedRequest::Call(EXEC)],
        "the unmap ended the binding"
    );
}

#[test]
fn an_exec_writes_every_object_of_its_vm_in_one_write() {
    let mut setup = Setup::new();
    let (first, second) = (
        setup.create(&[run(RAM, 1)]),
        setup.create(&[run(RAM + 0x1000, 1)]),
    );
    let vm = setup.vm();
    setup.bind(vm, MAP, first, 0, PAGE_SIZE);
    setup.bind(vm, MAP, second, PAGE_SIZE, PAGE_SIZE);
    let queue = setup.queue(vm);
    setup
        .memory
        .write_slice(&[1; 8], GuestAddress(RAM + 8))
        .unwrap();
    setup
        .memory
        .write_slice(&[2; 4], GuestAddress(RAM + 0x1000))
        .unwrap();
    setup.forget_seen();

    setup.exec(queue);
    let written = RecordedRequest::Write(vec![(first, 8, vec![1; 8]), (second, 0, vec![2; 4])]);
    assert_eq!(setup.seen(), [written, RecordedRequest::Call(EXEC)]);
}
