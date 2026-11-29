// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

use std::path::Path;
use std::sync::atomic::{Ordering, fence};

use ftlproxy_wire::QUEUE_SIZE;
use vhost::vhost_user::{Frontend, VhostUserFrontend};
use vhost::{VhostBackend, VhostUserMemoryRegionInfo, VringConfigData};
use virtio_bindings::virtio_ring::{VRING_DESC_F_NEXT, VRING_DESC_F_WRITE};
use virtio_queue::desc::RawDescriptor;
use virtio_queue::desc::split::Descriptor as SplitDescriptor;
use vm_memory::{Address, Bytes, FileOffset, GuestAddress, GuestMemoryBackend, GuestMemoryMmap};
use vmm_sys_util::eventfd::EventFd;

pub const MEMORY: u64 = 0x10_0000;

pub const QUEUE_LEN: u16 = 64;

const RINGS_LEN: usize = 0x2000;

/// # Panics
///
/// Panics when the file or the mapping cannot be made.
#[must_use]
pub fn guest_memory() -> GuestMemoryMmap {
    let file = tempfile::tempfile().unwrap();
    file.set_len(MEMORY).unwrap();
    GuestMemoryMmap::<()>::from_ranges_with_files(&[(
        GuestAddress(0),
        usize::try_from(MEMORY).unwrap(),
        Some(FileOffset::new(file, 0)),
    )])
    .unwrap()
}

/// # Panics
///
/// Panics when the device fails a message.
#[must_use]
pub fn connect(socket: &Path, queues: u64) -> Frontend {
    let mut frontend = Frontend::connect(socket, queues).unwrap();
    frontend.set_owner().unwrap();
    let features = frontend.get_features().unwrap();
    frontend.set_features(features).unwrap();
    let protocol = frontend.get_protocol_features().unwrap();
    frontend.set_protocol_features(protocol).unwrap();
    frontend
}

/// # Panics
///
/// Panics when the device fails the message.
pub fn set_memory(frontend: &mut Frontend, memory: &GuestMemoryMmap) {
    let region = memory.find_region(GuestAddress(0)).unwrap();
    let region = VhostUserMemoryRegionInfo::from_guest_region(region).unwrap();
    frontend.set_mem_table(&[region]).unwrap();
}

pub struct SplitQueue {
    index: usize,
    descriptors: GuestAddress,
    avail: GuestAddress,
    used: GuestAddress,
    pub kick: EventFd,
    pub call: EventFd,
}

impl SplitQueue {
    /// # Panics
    ///
    /// Panics when a notifier cannot be made.
    #[must_use]
    pub fn new(index: usize) -> SplitQueue {
        let descriptors = GuestAddress(RINGS_LEN as u64 * index as u64);
        let avail = descriptors.unchecked_add(16 * u64::from(QUEUE_LEN));
        let used = avail.unchecked_add((6 + 2 * u64::from(QUEUE_LEN)).next_multiple_of(4));
        SplitQueue {
            index,
            descriptors,
            avail,
            used,
            kick: EventFd::new(0).unwrap(),
            call: EventFd::new(0).unwrap(),
        }
    }

    #[must_use]
    pub fn descriptors(&self) -> GuestAddress {
        self.descriptors
    }

    /// # Panics
    ///
    /// Panics when the rings lie outside `memory`.
    pub fn lay_out(&self, memory: &GuestMemoryMmap) {
        memory
            .write_slice(&[0; RINGS_LEN], self.descriptors)
            .unwrap();
    }

    /// # Panics
    ///
    /// Panics when the device fails a message.
    pub fn set_up(&self, frontend: &mut Frontend, memory: &GuestMemoryMmap, base: u16) {
        let host = memory.get_host_address(GuestAddress(0)).unwrap() as u64;
        let config = VringConfigData {
            queue_max_size: QUEUE_SIZE,
            queue_size: QUEUE_LEN,
            flags: 0,
            desc_table_addr: host + self.descriptors.0,
            used_ring_addr: host + self.used.0,
            avail_ring_addr: host + self.avail.0,
            log_addr: None,
        };
        frontend.set_vring_num(self.index, QUEUE_LEN).unwrap();
        frontend.set_vring_base(self.index, base).unwrap();
        frontend.set_vring_addr(self.index, &config).unwrap();
        frontend.set_vring_kick(self.index, &self.kick).unwrap();
        frontend.set_vring_call(self.index, &self.call).unwrap();
    }

    /// # Panics
    ///
    /// Panics when the rings lie outside `memory` or the notifier fails.
    pub fn offer(&self, memory: &GuestMemoryMmap, head: u16) {
        let available: u16 = memory.read_obj(self.avail.unchecked_add(2)).unwrap();
        let slot = self
            .avail
            .unchecked_add(4 + 2 * u64::from(available % QUEUE_LEN));
        memory.write_obj(head, slot).unwrap();
        fence(Ordering::SeqCst);
        memory
            .write_obj(available.wrapping_add(1), self.avail.unchecked_add(2))
            .unwrap();
        self.kick.write(1).unwrap();
    }

    /// # Panics
    ///
    /// Panics when the rings lie outside `memory`.
    #[must_use]
    pub fn used_count(&self, memory: &GuestMemoryMmap) -> u16 {
        memory.read_obj(self.used.unchecked_add(2)).unwrap()
    }

    /// # Panics
    ///
    /// Panics when the rings lie outside `memory`.
    #[must_use]
    pub fn used_entry(&self, memory: &GuestMemoryMmap, entry: u16) -> (u16, u32) {
        fence(Ordering::SeqCst);
        let at = self
            .used
            .unchecked_add(4 + 8 * u64::from(entry % QUEUE_LEN));
        let head: u32 = memory.read_obj(at).unwrap();
        let len: u32 = memory.read_obj(at.unchecked_add(4)).unwrap();
        (u16::try_from(head).unwrap(), len)
    }
}

/// # Panics
///
/// Panics when the table lies outside `memory`, or the chain is longer than a table has entries.
pub fn write_descriptors(
    memory: &GuestMemoryMmap,
    table: GuestAddress,
    first: u16,
    buffers: &[(GuestAddress, u32, bool)],
) {
    for (offset, (address, len, writable)) in buffers.iter().enumerate() {
        let position = first + u16::try_from(offset).unwrap();
        let last = offset + 1 == buffers.len();
        let next = if last { 0 } else { VRING_DESC_F_NEXT };
        let write = if *writable { VRING_DESC_F_WRITE } else { 0 };
        let flags = u16::try_from(next | write).unwrap();
        let descriptor = SplitDescriptor::new(address.0, *len, flags, position + 1);
        let at = table.unchecked_add(16 * u64::from(position));
        memory
            .write_obj(RawDescriptor::from(descriptor), at)
            .unwrap();
    }
}
