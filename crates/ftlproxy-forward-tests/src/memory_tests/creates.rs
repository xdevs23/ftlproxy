// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_guest::Wait;
use ftlproxy_uapi_xe::*;
use ftlproxy_wire::Errno;
use ftlproxy_wire::pages::PageRun;
use ftlproxy_xe::nr::GEM_CREATE;
use ftlproxy_xe::nr::GEM_MMAP_OFFSET;

use super::file::{PAGES, mmap_offset};
use super::{CREATOR, FIRST_ID, Setup, gem_create, id};

#[test]
fn a_write_back_object_in_system_memory_lives_in_guest_ram_under_a_handle() {
    let mut setup = Setup::new();
    let handle = setup.create(0x3000);
    let sent = setup.sent();
    assert_eq!(
        sent.pages,
        [vec![PageRun {
            addr: PAGES,
            len: 0x3000
        }]]
    );
    assert_eq!(sent.wait, Wait::Killable);
    let (object, size) = &setup.file.handles[&handle];
    assert_eq!((object.id(CREATOR), *size), (Ok(id(FIRST_ID)), 0x3000));
    assert_eq!(setup.file.serialized, 0, "a create changes no VM");
    assert_ne!(
        handle, FIRST_ID,
        "the id of the backend never reaches the caller"
    );
}

#[test]
fn host_objects_cross_without_pages() {
    let mut setup = Setup::new();
    let wb = DRM_XE_GEM_CPU_CACHING_WB;
    let wc = DRM_XE_GEM_CPU_CACHING_WC;
    for create in [
        gem_create(0x1000, 2, wc),
        gem_create(0x1000, 1, wc),
        gem_create(0x1000, 3, wb),
    ] {
        let mut create = create;
        setup.forward(GEM_CREATE, &mut create).unwrap();
        let sent = setup.sent();
        assert!(sent.pages.is_empty(), "a host object has no pages");
        assert_eq!(sent.wait, Wait::Killable);
    }
    assert_eq!(setup.file.handles.len(), 3);
}

#[test]
fn an_unaligned_object_in_guest_ram_is_refused_before_sending() {
    let mut setup = Setup::new();
    let wb = DRM_XE_GEM_CPU_CACHING_WB;
    let mut unaligned = gem_create(0x1001, 1, wb);
    assert_eq!(
        setup.forward(GEM_CREATE, &mut unaligned),
        Err(Errno::EINVAL)
    );
    assert!(setup.host.sent.is_empty());
}

#[test]
fn a_failed_create_leaves_no_handle() {
    let mut setup = Setup::new();
    setup.host.failure = Some(Errno::ENOMEM);
    let mut create = gem_create(0x1000, 1, DRM_XE_GEM_CPU_CACHING_WB);
    assert_eq!(setup.forward(GEM_CREATE, &mut create), Err(Errno::ENOMEM));
    assert_eq!(create.handle, 0);
    assert!(setup.file.handles.is_empty());
}

#[test]
fn the_offset_of_an_object_comes_from_the_guest_and_takes_no_flag() {
    let mut setup = Setup::new();
    let handle = setup.create(0x1000);
    let calls = setup.host.sent.len();
    let mut args = DrmXeGemMmapOffset {
        handle,
        ..Default::default()
    };
    setup.forward(GEM_MMAP_OFFSET, &mut args).unwrap();
    assert_eq!(args.offset, mmap_offset(handle));
    args.handle = handle + 1;
    assert_eq!(
        setup.forward(GEM_MMAP_OFFSET, &mut args),
        Err(Errno::ENOENT)
    );
    let barrier = DrmXeGemMmapOffset {
        handle,
        flags: DRM_XE_MMAP_OFFSET_FLAG_PCI_BARRIER,
        ..Default::default()
    };
    for mut refused in [
        barrier,
        DrmXeGemMmapOffset {
            handle,
            extensions: 1,
            ..Default::default()
        },
    ] {
        let found = setup.forward(GEM_MMAP_OFFSET, &mut refused);
        assert_eq!(found, Err(Errno::EINVAL));
    }
    assert_eq!(setup.host.sent.len(), calls);
}
