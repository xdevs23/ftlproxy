// SPDX-License-Identifier: GPL-3.0-only

use std::sync::Arc;

use ftlproxy_backend_objects::ObjectsConfig;
use ftlproxy_executor::{DisplayFiles, Events, Executor, Session, SessionGroup};
use ftlproxy_log::LogFile;
use ftlproxy_residency_mirrored::Mirrored;
use ftlproxy_wire::session::ExportId;
use ftlproxy_wire::{
    DeviceIdentity, Errno, Health, Identity, PROTOCOL_VERSION, QUEUE_SIZE, Queue, SessionFile,
};
use vhost_user_backend::{VhostUserBackend, VringT};
use virtio_bindings::virtio_ring::VRING_DESC_F_WRITE;
use virtio_queue::QueueOwnedT;
use virtio_queue::desc::RawDescriptor;
use virtio_queue::desc::split::Descriptor as SplitDescriptor;
use virtio_queue::mock::MockSplitQueue;
use vm_memory::{GuestAddress, GuestAddressSpace, GuestMemoryAtomic, GuestMemoryMmap};
use vmm_sys_util::epoll::EventSet;

use crate::device::DeviceConfig;
use crate::display::DisplayLimits;
use crate::ring::Ring;
use crate::shared::Chain;
use crate::{Device, Immediate};
use ftlproxy_backend_test_support::{NoIoctls, identity};

const MEMORY: u64 = 0x10_0000;
const QUEUE_LEN: u16 = 64;

struct Idle;

impl Executor for Idle {
    fn identity(&self) -> Result<DeviceIdentity<Vec<u8>>, Errno> {
        Ok(identity())
    }

    fn open(&self, _: SessionGroup, _: Events, _: SessionFile) -> Result<Box<dyn Session>, Errno> {
        unreachable!("no request reaches the device")
    }

    fn health(&self) -> Health {
        Health::Ok
    }

    fn replies(&self) -> bool {
        true
    }

    fn release_export(&self, _: ExportId) -> Result<(), Errno> {
        unreachable!("no request reaches the device")
    }

    fn display_files(&self) -> Option<&dyn DisplayFiles> {
        None
    }
}

pub(crate) struct Bench {
    pub(crate) device: Device<NoIoctls>,
    pub(crate) vrings: [Ring; 2],
    memory: GuestMemoryAtomic<GuestMemoryMmap>,
    pub(crate) log: LogFile,
    _dir: tempfile::TempDir,
}

impl Bench {
    pub(crate) fn new() -> Bench {
        let identity = Identity {
            version: PROTOCOL_VERSION,
            device: identity(),
        };
        let dir = tempfile::tempdir().unwrap();
        let log = LogFile::create(dir.path(), "test-backend").unwrap();
        let ranges = [(GuestAddress(0), usize::try_from(MEMORY).unwrap())];
        let memory = GuestMemoryAtomic::new(GuestMemoryMmap::from_ranges(&ranges).unwrap());
        let device = Device::new(
            Arc::new(Idle) as Arc<dyn Executor>,
            NoIoctls,
            ObjectsConfig {
                residency: Arc::new(Mirrored),
                bind: None,
            },
            DeviceConfig {
                region: None,
                identity,
                hello: Arc::new(Immediate),
                display_enabled: false,
                display_limits: DisplayLimits::default(),
            },
            log.log().clone(),
        );
        device.update_memory(memory.clone()).unwrap();
        let vrings = [0, 1].map(|_| Ring::new(memory.clone(), QUEUE_SIZE).unwrap());
        Bench {
            device,
            vrings,
            memory,
            log,
            _dir: dir,
        }
    }

    pub(crate) fn start(&self, index: usize, at: u64) {
        let memory = self.memory.memory();
        let rings = MockSplitQueue::create(&*memory, GuestAddress(at), QUEUE_LEN);
        let ring = &self.vrings[index];
        ring.set_queue_size(QUEUE_LEN);
        ring.set_queue_next_avail(0);
        let (descriptors, available, used) = (
            rings.desc_table_addr(),
            rings.avail_addr(),
            rings.used_addr(),
        );
        ring.set_queue_info(descriptors.0, available.0, used.0)
            .unwrap();
        ring.set_queue_next_used(0);
        ring.set_queue_ready(true);
        ring.set_enabled(true);
    }

    pub(crate) fn start_both(&self, at: u64) {
        self.start(0, at);
        self.start(1, at + 0x2000);
    }

    pub(crate) fn stop(&self) {
        for ring in &self.vrings {
            ring.set_enabled(false);
        }
        for ring in &self.vrings {
            ring.set_queue_ready(false);
        }
    }

    pub(crate) fn kick(&self) {
        let queue = Queue::Requests.index();
        (self.device)
            .handle_event(queue, EventSet::IN, &self.vrings, 0)
            .unwrap();
    }

    pub(crate) fn generation(&self) -> u64 {
        self.device.shared.generation()
    }

    pub(crate) fn request_chain(&self) -> Chain {
        let memory = self.memory.memory();
        let rings = MockSplitQueue::create(&*memory, GuestAddress(0), QUEUE_LEN);
        let descriptor = RawDescriptor::from(SplitDescriptor::new(
            0x1_0000,
            64,
            u16::try_from(VRING_DESC_F_WRITE).unwrap(),
            0,
        ));
        assert_eq!(
            rings.build_desc_chain(&[descriptor]).unwrap().head_index(),
            0
        );
        let ring = &self.vrings[0];
        ring.set_queue_size(QUEUE_LEN);
        ring.set_queue_next_avail(0);
        let (descriptors, available, used) = (
            rings.desc_table_addr(),
            rings.avail_addr(),
            rings.used_addr(),
        );
        ring.set_queue_info(descriptors.0, available.0, used.0)
            .unwrap();
        ring.set_queue_next_used(0);
        ring.set_queue_ready(true);
        ring.set_enabled(true);
        ring.get_mut()
            .get_queue_mut()
            .iter(self.memory.memory())
            .unwrap()
            .next()
            .unwrap()
    }
}
