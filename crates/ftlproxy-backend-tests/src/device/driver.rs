// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;
use std::path::Path;

use vhost::VhostBackend;
use vhost::vhost_user::{Frontend, VhostUserFrontend};
use virtio_bindings::virtio_ring::VRING_DESC_F_INDIRECT;
use virtio_queue::desc::RawDescriptor;
use virtio_queue::desc::split::Descriptor as SplitDescriptor;
use vm_memory::{Address, Bytes, GuestAddress, GuestMemoryMmap};

use ftlproxy_host_driver::page_size;
use ftlproxy_uapi::narrow;
use ftlproxy_uapi_xe::{DRM_XE_GEM_CPU_CACHING_WC, DrmXeGemCreate};
use ftlproxy_vhost_test_frontend::{self as vhost_frontend, SplitQueue};
use ftlproxy_wire::session::{Executed, ObjectId};
use ftlproxy_wire::{Call, Called, Reply, Request, RequestId, SessionFile, SessionId};
use ftlproxy_xe::nr::GEM_CREATE;
use zerocopy::{FromBytes, IntoBytes};

use super::backend_channel::BackendRequests;
use super::reply;
use crate::no_extensions;

const BUFFERS: u64 = 0x1_0000;
pub(super) const REPLY_LEN: u32 = 4096;

pub(super) struct Driver {
    pub(super) memory: GuestMemoryMmap,
    pub(super) frontend: Frontend,
    pub(super) queues: [SplitQueue; 2],
    next_descriptor: [u16; 2],
    seen: [u16; 2],
    writable: [HashMap<u16, GuestAddress>; 2],
    next_buffer: u64,
    bases: [u32; 2],
    pub(super) backend_requests: Option<BackendRequests>,
}

impl Drop for Driver {
    fn drop(&mut self) {
        if let Some(requests) = self.backend_requests.take() {
            requests.end();
        }
    }
}

impl Driver {
    pub(super) fn connect(socket: &Path) -> Driver {
        let mut driver = Driver {
            memory: vhost_frontend::guest_memory(),
            frontend: vhost_frontend::connect(socket, 2),
            queues: [0, 1].map(SplitQueue::new),
            next_descriptor: [0; 2],
            seen: [0; 2],
            writable: [HashMap::new(), HashMap::new()],
            next_buffer: BUFFERS,
            bases: [0; 2],
            backend_requests: None,
        };
        driver.set_memory();
        driver.start_queues();
        driver
    }

    fn set_memory(&mut self) {
        vhost_frontend::set_memory(&mut self.frontend, &self.memory);
    }

    pub(super) fn start_queues(&mut self) {
        for index in [0, 1] {
            self.lay_out(index);
            self.set_up(index, 0);
        }
        for index in [0, 1] {
            self.frontend.set_vring_enable(index, true).unwrap();
        }
    }

    pub(super) fn start_queue(&mut self, index: usize) {
        self.lay_out(index);
        self.set_up(index, 0);
        self.frontend.set_vring_enable(index, true).unwrap();
    }

    fn lay_out(&mut self, index: usize) {
        self.queues[index].lay_out(&self.memory);
        self.next_descriptor[index] = 0;
        self.seen[index] = 0;
        self.writable[index].clear();
    }

    fn set_up(&mut self, index: usize, base: u16) {
        self.queues[index].set_up(&mut self.frontend, &self.memory, base);
    }

    pub(super) fn stop(&mut self) {
        for index in [0, 1] {
            self.frontend.set_vring_enable(index, false).unwrap();
        }
        for index in [0, 1] {
            self.bases[index] = self.frontend.get_vring_base(index).unwrap();
        }
    }

    pub(super) fn stop_queue(&mut self, index: usize) {
        self.frontend.set_vring_enable(index, false).unwrap();
        let _base_of_discarded_ring = self.frontend.get_vring_base(index).unwrap();
    }

    pub(super) fn resume(&mut self) {
        let features = self.frontend.get_features().unwrap();
        self.frontend.set_features(features).unwrap();
        for index in [0, 1] {
            let base = u16::try_from(self.bases[index]).unwrap();
            self.set_up(index, base);
        }
        for index in [0, 1] {
            self.frontend.set_vring_enable(index, true).unwrap();
        }
    }

    pub(super) fn restart(&mut self) {
        let features = self.frontend.get_features().unwrap();
        self.frontend.set_features(features).unwrap();
        self.set_memory();
        self.start_queues();
    }

    pub(super) fn reset(&mut self) {
        self.frontend.reset_device().unwrap();
        let features = self.frontend.get_features().unwrap();
        self.frontend.set_features(features).unwrap();
    }

    pub(super) fn buffer(&mut self, len: u32) -> GuestAddress {
        let address = GuestAddress(self.next_buffer);
        self.next_buffer += u64::from(len.next_multiple_of(64));
        address
    }

    pub(super) fn post(&mut self, index: usize, buffers: &[(GuestAddress, u32, bool)]) {
        let head = self.next_descriptor[index];
        vhost_frontend::write_descriptors(
            &self.memory,
            self.queues[index].descriptors(),
            head,
            buffers,
        );
        self.offer(index, head, buffers);
        self.next_descriptor[index] = head + u16::try_from(buffers.len()).unwrap();
    }

    pub(super) fn post_indirect(&mut self, index: usize, buffers: &[(GuestAddress, u32, bool)]) {
        let len = u32::try_from(16 * buffers.len()).unwrap();
        let table = self.buffer(len);
        vhost_frontend::write_descriptors(&self.memory, table, 0, buffers);
        let head = self.next_descriptor[index];
        let flags = u16::try_from(VRING_DESC_F_INDIRECT).unwrap();
        let descriptor = SplitDescriptor::new(table.0, len, flags, 0);
        let at = self.queues[index]
            .descriptors()
            .unchecked_add(16 * u64::from(head));
        self.memory
            .write_obj(RawDescriptor::from(descriptor), at)
            .unwrap();
        self.offer(index, head, buffers);
        self.next_descriptor[index] = head + 1;
    }

    fn offer(&mut self, index: usize, head: u16, buffers: &[(GuestAddress, u32, bool)]) {
        if let Some((address, ..)) = buffers.iter().find(|(.., writable)| *writable) {
            assert_eq!(self.writable[index].insert(head, *address), None);
        }
        self.queues[index].offer(&self.memory, head);
    }

    pub(super) fn used_count(&self, index: usize) -> u16 {
        self.queues[index].used_count(&self.memory)
    }

    pub(super) fn used(&mut self, index: usize) -> Vec<u8> {
        while self.used_count(index) == self.seen[index] {
            let _signal_count_superseded_by_used_ring = self.queues[index].call.read().unwrap();
        }
        let (head, len) = self.queues[index].used_entry(&self.memory, self.seen[index]);
        self.seen[index] += 1;
        let mut bytes = vec![0; len as usize];
        if let Some(buffer) = self.writable[index].get(&head) {
            self.memory.read_slice(&mut bytes, *buffer).unwrap();
        }
        bytes
    }

    pub(super) fn send_frame(&mut self, frame: &[u8], reply_len: u32) {
        let len = u32::try_from(frame.len()).unwrap();
        let out = self.buffer(len);
        self.memory.write_slice(frame, out).unwrap();
        let mut buffers = vec![(out, len, false)];
        if reply_len > 0 {
            buffers.push((self.buffer(reply_len), reply_len, true));
        }
        self.post(0, &buffers);
    }

    pub(super) fn send(&mut self, id: u64, request: &Request<&[u8]>) {
        let mut frame = Vec::new();
        request.encode(RequestId(id), &mut frame).unwrap();
        self.send_frame(&frame, REPLY_LEN);
    }

    pub(super) fn request(&mut self, id: u64, request: &Request<&[u8]>) -> Vec<u8> {
        self.send(id, request);
        self.used(0)
    }

    pub(super) fn open(&mut self, id: u64) -> SessionId {
        self.open_file(id, SessionFile::Render)
    }

    pub(super) fn open_file(&mut self, id: u64, file: SessionFile) -> SessionId {
        let mut frame = self.request(id, &Request::OpenSession { file });
        let Reply::SessionOpened { session } = reply(&mut frame, id) else {
            panic!("a session opens");
        };
        session
    }

    pub(super) fn open_unused_session(&mut self, id: u64) {
        let mut frame = self.request(
            id,
            &Request::OpenSession {
                file: SessionFile::Render,
            },
        );
        assert!(matches!(reply(&mut frame, id), Reply::SessionOpened { .. }));
    }

    pub(super) fn create_host_object(&mut self, id: u64, session: SessionId) -> ObjectId {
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
