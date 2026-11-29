// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;
use std::fs::File;
use std::num::NonZeroU64;
use std::os::fd::AsRawFd;
use std::sync::Arc;
use std::sync::mpsc::Receiver;

use ftlproxy_host_driver::page_size;
use ftlproxy_uapi::narrow;
use ftlproxy_uapi_xe::{DRM_XE_GEM_CPU_CACHING_WC, DrmXeGemCreate};
use ftlproxy_wire::SessionObject;
use ftlproxy_wire::session::{Executed, ObjectId};
use vhost::VhostUserMemoryRegionInfo;
use vhost::vhost_user::VhostUserFrontend;
use vhost::vhost_user::message::VhostUserProtocolFeatures;
use zerocopy::{FromBytes, IntoBytes};

use ftlproxy_backend::Immediate;
use ftlproxy_wire::{Call, Called, Errno, Event, Reply, Request, SessionId};
use ftlproxy_xe::testing::GEM_CREATE;

use super::backend_channel::Shmem;
use super::driver::Driver;
use super::fake::{BLOCK, ECHO, gated_executor};
use super::{call, echoed, failed, reply, serve, serve_with};
use crate::{XE, no_extensions};

const REGION: u64 = 1 << 40;

impl Driver {
    fn range(offset: u64, len: u64, file: &File) -> VhostUserMemoryRegionInfo {
        VhostUserMemoryRegionInfo {
            guest_phys_addr: REGION + offset,
            memory_size: len,
            userspace_addr: REGION + offset,
            mmap_offset: 0,
            mmap_handle: file.as_raw_fd(),
        }
    }

    fn commit_map(&mut self, message: Shmem) -> (u64, File) {
        let Shmem::Map { offset, len, file } = message else {
            panic!("{message:?} is not a map");
        };
        let range = Driver::range(offset, len, &file);
        self.frontend.add_mem_region(&range).unwrap();
        (offset, file)
    }

    fn map(&mut self, shmem: &Receiver<Shmem>, id: u64, object: SessionObject) -> (u64, File) {
        self.send(id, &Request::MapRegion(object));
        let (offset, file) = self.commit_map(shmem.recv().unwrap());
        let mut frame = self.used(0);
        assert!(matches!(reply(&mut frame, id), Reply::Mapped { offset: at } if at == offset));
        (offset, file)
    }

    fn create_host_object(&mut self, id: u64, session: SessionId) -> ObjectId {
        let create = DrmXeGemCreate {
            size: page_size().get(),
            placement: 2,
            cpu_caching: const { narrow(DRM_XE_GEM_CPU_CACHING_WC) },
            ..Default::default()
        };
        let no_extensions = no_extensions();
        let request = Request::Call(Call {
            session,
            nr: GEM_CREATE,
            args: create.as_bytes(),
            segments: &no_extensions,
            pages: &[],
        });
        let mut frame = self.request(id, &request);
        let Reply::Called(Executed {
            called: Called {
                result: Ok(_),
                args,
            },
            ..
        }) = reply(&mut frame, id)
        else {
            panic!("the object is created");
        };
        let handle = DrmXeGemCreate::read_from_bytes(args).unwrap().handle;
        ObjectId::new(handle).unwrap()
    }
}

#[test]
fn a_host_object_maps_into_the_region_and_is_released_for_another() {
    let (mut driver, _served) = serve_with(
        gated_executor().0,
        XE,
        NonZeroU64::new(2 * page_size().get()),
        Arc::new(Immediate),
    );
    let shmem = driver.backend_channel();
    let session = driver.open(1);
    let event = driver.buffer(64);
    driver.post(1, &[(event, 64, true)]);
    let objects = [2, 3, 4].map(|id| SessionObject {
        session,
        object: driver.create_host_object(id, session),
    });
    let (first, file) = driver.map(&shmem, 5, objects[0]);
    let (second, _) = driver.map(&shmem, 6, objects[1]);
    assert_eq!((first, second), (0, page_size().get()));

    driver.send(7, &Request::MapRegion(objects[2]));
    let released = Event::decode(&mut driver.used(1));
    assert_eq!(released, Ok(Event::Release(objects[0])), "the oldest goes");
    let mut frame = driver.request(8, &Request::ReleaseAck(objects[0]));
    assert!(matches!(reply(&mut frame, 8), Reply::Released));
    let Ok(Shmem::Unmap { offset: 0, len }) = shmem.recv() else {
        panic!("the released object is unmapped");
    };
    let range = Driver::range(0, len, &file);
    driver.frontend.remove_mem_region(&range).unwrap();
    let (third, _) = driver.commit_map(shmem.recv().unwrap());
    let mut frame = driver.used(0);
    assert!(matches!(reply(&mut frame, 7), Reply::Mapped { offset } if offset == third));
    assert_eq!(third, 0, "in the room of the released object");
}

#[test]
fn a_stop_and_continue_keeps_the_mappings_of_the_region() {
    let (mut driver, _served) = serve_with(
        gated_executor().0,
        XE,
        NonZeroU64::new(2 * page_size().get()),
        Arc::new(Immediate),
    );
    let shmem = driver.backend_channel();
    let session = driver.open(1);
    let object = SessionObject {
        session,
        object: driver.create_host_object(2, session),
    };
    let (offset, _file) = driver.map(&shmem, 3, object);
    driver.stop();
    driver.resume();
    let mut frame = driver.request(4, &Request::MapRegion(object));
    assert!(matches!(reply(&mut frame, 4), Reply::Mapped { offset: at } if at == offset));
    assert!(shmem.try_recv().is_err(), "the mapping remains as it was");
}

#[test]
fn a_map_that_the_device_takes_while_stopped_completes_once_it_continues() {
    let (executor, gate) = gated_executor();
    let (mut driver, _served) = serve_with(
        executor,
        XE,
        NonZeroU64::new(2 * page_size().get()),
        Arc::new(Immediate),
    );
    let shmem = driver.backend_channel();
    let (session, other) = (driver.open(1), driver.open(2));
    let object = SessionObject {
        session,
        object: driver.create_host_object(3, session),
    };
    driver.send(4, &call(session, BLOCK));
    driver.send(5, &Request::MapRegion(object));
    gate.entered.recv().unwrap();
    assert!(echoed(&mut driver.request(6, &call(other, ECHO)), 6));
    driver.stop();
    gate.release.send(()).unwrap();
    driver.resume();
    let (offset, _file) = driver.commit_map(shmem.recv().unwrap());
    assert!(echoed(&mut driver.used(0), 4));
    let mut frame = driver.used(0);
    assert!(matches!(reply(&mut frame, 5), Reply::Mapped { offset: at } if at == offset));
}

#[test]
fn a_reset_frees_the_range_of_a_mapping_once_the_frontend_no_longer_maps_it() {
    let (mut driver, _served) = serve_with(
        gated_executor().0,
        XE,
        Some(page_size()),
        Arc::new(Immediate),
    );
    let shmem = driver.backend_channel();
    let session = driver.open(1);
    let object = SessionObject {
        session,
        object: driver.create_host_object(2, session),
    };
    let (offset, _file) = driver.map(&shmem, 3, object);
    driver.stop();
    driver.restart();
    let session = driver.open(4);
    let object = SessionObject {
        session,
        object: driver.create_host_object(5, session),
    };
    driver.send(6, &Request::MapRegion(object));
    let Ok(Shmem::Unmap {
        offset: unmapped, ..
    }) = shmem.recv()
    else {
        panic!("the mapping of the earlier session goes first");
    };
    assert_eq!(unmapped, offset);
    let (again, _) = driver.commit_map(shmem.recv().unwrap());
    let mut frame = driver.used(0);
    assert!(matches!(reply(&mut frame, 6), Reply::Mapped { offset: at } if at == again));
    assert_eq!(again, offset, "in the range of the earlier mapping");
}

#[test]
fn a_release_of_the_region_ends_the_sessions_and_replies_once_the_frontend_maps_nothing() {
    let (mut driver, _served) = serve_with(
        gated_executor().0,
        XE,
        NonZeroU64::new(2 * page_size().get()),
        Arc::new(Immediate),
    );
    let shmem = driver.backend_channel();
    let session = driver.open(1);
    let objects = [2, 3].map(|id| SessionObject {
        session,
        object: driver.create_host_object(id, session),
    });
    let mut mapped: HashMap<u64, File> = [4, 5]
        .into_iter()
        .zip(objects)
        .map(|(id, object)| driver.map(&shmem, id, object))
        .collect();
    driver.send(6, &Request::ReleaseRegion);
    while !mapped.is_empty() {
        let Ok(Shmem::Unmap { offset, len }) = shmem.recv() else {
            panic!("every mapping is unmapped");
        };
        assert_eq!(
            driver.used_count(0),
            5,
            "no reply while the frontend maps one"
        );
        let file = mapped.remove(&offset).unwrap();
        let range = Driver::range(offset, len, &file);
        driver.frontend.remove_mem_region(&range).unwrap();
    }
    let mut frame = driver.used(0);
    assert!(matches!(reply(&mut frame, 6), Reply::Released));
    let mut frame = driver.request(7, &call(session, ECHO));
    assert_eq!(
        failed(&mut frame, 7),
        Some(Errno::EINVAL),
        "the session ended"
    );
}

#[test]
fn a_device_offers_the_channel_of_the_backend_and_the_shared_memory_only_with_a_region() {
    let base = VhostUserProtocolFeatures::RESET_DEVICE
        | VhostUserProtocolFeatures::REPLY_ACK
        | VhostUserProtocolFeatures::CONFIGURE_MEM_SLOTS;
    let (mut without, _served) = serve(gated_executor().0);
    assert_eq!(without.frontend.get_protocol_features().unwrap(), base);
    let (mut with, _served) = serve_with(
        gated_executor().0,
        XE,
        NonZeroU64::new(2 * page_size().get()),
        Arc::new(Immediate),
    );
    let region = VhostUserProtocolFeatures::BACKEND_REQ
        | VhostUserProtocolFeatures::BACKEND_SEND_FD
        | VhostUserProtocolFeatures::SHMEM;
    assert_eq!(
        with.frontend.get_protocol_features().unwrap(),
        base | region
    );
}
