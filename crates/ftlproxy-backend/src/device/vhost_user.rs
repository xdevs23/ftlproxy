// SPDX-License-Identifier: GPL-3.0-only

use std::io;
use std::sync::Arc;

use ftlproxy_backend_region::{Region, Reset};
use ftlproxy_core::host::HostVendor;
use ftlproxy_mutex_lock::lock;
use ftlproxy_wire::{QUEUE_SIZE, Queue};
use vhost::vhost_user::Backend;
use vhost::vhost_user::message::{
    VhostUserProtocolFeatures, VhostUserShMemConfig, VhostUserVirtioFeatures,
};
use vhost_user_backend::VhostUserBackend;
use virtio_bindings::virtio_config::VIRTIO_F_VERSION_1;
use virtio_bindings::virtio_ring::VIRTIO_RING_F_INDIRECT_DESC;
use vm_memory::{GuestAddressSpace, GuestMemoryAtomic, GuestMemoryMmap};
use vmm_sys_util::epoll::EventSet;
use vmm_sys_util::event::{
    EventConsumer, EventFlag, EventNotifier, new_event_consumer_and_notifier,
};

use super::Device;
use crate::DeviceExecutor;
use crate::delivery::Rings;
use crate::ring::Ring;

const NO_REGION: &str = "the frontend sent a message for the shared memory region to a device without one, which offers no feature that the region needs";

impl<R, E> VhostUserBackend for Device<R, E>
where
    R: HostVendor,
    E: DeviceExecutor + ?Sized + 'static,
{
    type Bitmap = ();
    type Vring = Ring;

    fn num_queues(&self) -> usize {
        Queue::ALL.len()
    }

    fn max_queue_size(&self) -> usize {
        QUEUE_SIZE.into()
    }

    fn features(&self) -> u64 {
        1 << VIRTIO_F_VERSION_1
            | 1 << VIRTIO_RING_F_INDIRECT_DESC
            | VhostUserVirtioFeatures::PROTOCOL_FEATURES.bits()
    }

    fn protocol_features(&self) -> VhostUserProtocolFeatures {
        let device = VhostUserProtocolFeatures::RESET_DEVICE
            | VhostUserProtocolFeatures::REPLY_ACK
            | VhostUserProtocolFeatures::CONFIGURE_MEM_SLOTS;
        (self.region.as_ref()).map_or(device, |_| device | Region::PROTOCOL_FEATURES)
    }

    fn get_shmem_config(&self) -> io::Result<VhostUserShMemConfig> {
        let region = (self.region.as_ref()).ok_or_else(|| io::Error::other(NO_REGION))?;
        Ok(VhostUserShMemConfig::new(1, &[region.size()]))
    }

    fn set_backend_req_fd(&self, backend: Backend) {
        match &self.region {
            Some(region) => region.connect(Arc::new(backend)),
            None => self.shared.report(NO_REGION),
        }
    }

    fn set_event_idx(&self, _: bool) {}

    fn exit_event(&self, _: usize) -> Option<(EventConsumer, EventNotifier)> {
        new_event_consumer_and_notifier(EventFlag::empty())
            .map_err(|error| {
                self.shared
                    .report(format!("no exit event for the worker: {error}"));
            })
            .ok()
    }

    fn update_memory(&self, memory: GuestMemoryAtomic<GuestMemoryMmap>) -> io::Result<()> {
        let table = memory.memory().into_inner();
        let ram = match &self.region {
            Some(region) => region.update(table),
            None => table.as_ref().clone(),
        };
        *lock(&self.shared.ram) = GuestMemoryAtomic::new(ram);
        *lock(&self.shared.memory) = memory;
        Ok(())
    }

    fn reset_device(&self) {
        let restart = self.restart(&mut lock(&self.shared.waiting_replies), Reset::DeviceReset);
        let _generation_unused_after_a_reset = restart.finish();
    }

    fn handle_event(
        &self,
        queue: u16,
        events: EventSet,
        vrings: &[Ring],
        _: usize,
    ) -> io::Result<()> {
        if events != EventSet::IN {
            return Err(io::Error::other(format!("unexpected events {events:?}")));
        }
        if !Queue::ALL.iter().any(|known| known.index() == queue) {
            return Err(io::Error::other(format!("no queue {queue}")));
        }
        let rings = Rings::new(vrings, &self.shared);
        for (queue, ring) in Queue::ALL.iter().zip(rings.all()) {
            if let Some(error) = ring.failed_kick() {
                let error = format!("queue {}: no kick after its start: {error}", queue.index());
                self.shared.report(error);
            }
        }
        let resumed = self.settle_start(&rings).is_some();
        if resumed {
            self.pass_waiting_answers(&rings);
        }
        if resumed || queue == Queue::Requests.index() {
            self.requests(&rings)?;
        }
        if resumed || queue == Queue::Events.index() {
            let generation = self.shared.generation();
            self.shared.post(None, generation, &rings.events);
        }
        Ok(())
    }
}
