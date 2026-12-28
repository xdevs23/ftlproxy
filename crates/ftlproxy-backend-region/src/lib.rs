// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

use std::num::NonZeroU64;
use std::sync::{Arc, Mutex};

use ftlproxy_log::{Event, Log, RegionStep};
use ftlproxy_mutex_lock::lock;
use ftlproxy_wire::{Errno, SessionId, SessionObject};
use vhost::vhost_user::message::VhostUserProtocolFeatures;
use vm_memory::{GuestMemoryBackend, GuestMemoryMmap, GuestMemoryRegion};

mod frontend;
mod guarded;
mod map;
mod map_error;
mod ranges;
mod removal;
mod reset;
mod session;
mod state;
mod table;

pub use frontend::Frontend;
use guarded::Guarded;
pub use reset::Reset;
pub use session::{SessionIds, SessionRegion};
use state::{Holder, State};
use table::source_of;

pub trait Queues: Send {
    fn release(&self, object: SessionObject);

    /// # Errors
    ///
    /// Fails with `ECANCELED` once the device is reset meanwhile.
    fn wait_running(&self) -> Result<Run, Errno>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Run(pub u64);

pub struct Region {
    size: u64,
    page: NonZeroU64,
    frontend: Mutex<Option<Arc<dyn Frontend>>>,
    log: Arc<Log>,
    state: Guarded,
}

impl Region {
    pub const PROTOCOL_FEATURES: VhostUserProtocolFeatures = VhostUserProtocolFeatures::BACKEND_REQ
        .union(VhostUserProtocolFeatures::BACKEND_SEND_FD)
        .union(VhostUserProtocolFeatures::SHMEM)
        .union(VhostUserProtocolFeatures::CONFIGURE_MEM_SLOTS);

    pub fn new(
        size: NonZeroU64,
        page: NonZeroU64,
        huge_page: Option<NonZeroU64>,
        log: Arc<Log>,
    ) -> Region {
        let huge_page = huge_page.filter(|huge_page| {
            huge_page.get() > page.get()
                && huge_page.get().is_multiple_of(page.get())
                && huge_page.get().is_power_of_two()
        });
        Region {
            size: size.get(),
            page,
            frontend: Mutex::new(None),
            log,
            state: Guarded::new(State::new(size.get(), huge_page)),
        }
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn connect(&self, frontend: Arc<dyn Frontend>) {
        *lock(&self.frontend) = Some(frontend);
    }

    /// # Panics
    ///
    /// Panics if `memory` lacks a range that it lists, which a memory table never does.
    pub fn update(&self, memory: Arc<GuestMemoryMmap>) -> GuestMemoryMmap {
        let mut state = self.state.lock();
        let mapped = state.mapped_sources();
        let excluded = memory.iter().filter(|range| {
            range.file_offset().is_some()
                && source_of(range).is_none_or(|source| mapped.contains(&source))
        });
        let excluded: Vec<_> = excluded
            .map(|range| (range.start_addr(), range.len()))
            .collect();
        let mut ram = memory.as_ref().clone();
        for (addr, len) in excluded {
            ram = ram
                .remove_region(addr, len)
                .expect("a range of the memory table exists")
                .0;
        }
        state.change(|state| state.replace_table(memory));
        ram
    }

    pub fn reset(&self, generation: u64, reset: Reset) {
        self.state
            .lock()
            .change(|state| state.reset(generation, reset));
    }

    fn log_step(&self, executor: SessionId, holder: Holder, step: RegionStep) {
        let session = executor.0;
        self.log.write(match holder {
            Holder::Object(object) => Event::Region {
                session,
                object: object.object.get(),
                step,
            },
            Holder::File(_) => Event::FileRegion { session, step },
        });
    }
}

#[cfg(test)]
extern crate self as ftlproxy_backend_region;
#[cfg(test)]
#[path = "../../ftlproxy-backend-region-fake/src/lib.rs"]
pub mod fake;
#[cfg(test)]
mod setup;
#[cfg(test)]
mod tests;
