// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use ftlproxy_backend_region::SessionRegion;
use ftlproxy_core::host::HostVendor;
use ftlproxy_executor::Session;
use ftlproxy_residency::{New, Residency, Resident};
use ftlproxy_wire::session::ObjectId;

pub use bind::{Bind, BindContext, Rewritten};
pub use call::CallRefs;
pub use executor_sessions::{ExecutorSessions, Listed};
pub use failure::{Failure, MapRefusal};
pub use forward::{CallArgs, DrainTarget, Forwarded};
pub use guest::{Guest, HoldTimes};
pub use session::SessionOps;
pub use shares::{ReleaseExport, Shares};
pub use usage::Usage;
use watches::Watches;

mod bind;
mod call;
mod completions;
mod events;
mod executor_sessions;
mod failure;
mod forward;
mod guest;
mod guest_names;
mod guest_watches;
mod region;
mod session;
mod shares;
mod sharing;
mod sync;
mod usage;
mod watches;

pub struct ObjectsConfig {
    pub residency: Arc<dyn Residency>,
    pub bind: Option<Arc<dyn Bind>>,
}

/// What a session of a device has to do with the other sessions of the device: the shares of their
/// objects, and its place on the list of their executor sessions.
pub struct SessionPeers {
    pub shares: Arc<Shares>,
    pub listed: Listed,
}

pub struct Objects<R, S: SessionOps + ?Sized = dyn Session> {
    registry: R,
    residency: Arc<dyn Residency>,
    bind: Option<Arc<dyn Bind>>,
    region: Option<SessionRegion>,
    guest: Box<dyn Guest>,
    shares: Arc<Shares>,
    listed: Listed,
    residents: HashMap<ObjectId, Box<dyn Resident>>,
    file_mapped: bool,
    synced: usize,
    needs_session_events: Arc<AtomicBool>,
    next_object: u32,
    usage: Usage,
    watches: Watches,
    session: std::marker::PhantomData<fn() -> S>,
}

impl<R: HostVendor, S: SessionOps + ?Sized> Objects<R, S> {
    pub fn new(
        registry: R,
        residency: Arc<dyn Residency>,
        bind: Option<Arc<dyn Bind>>,
        region: Option<SessionRegion>,
        guest: Box<dyn Guest>,
        SessionPeers { shares, listed }: SessionPeers,
        needs_session_events: Arc<AtomicBool>,
    ) -> Objects<R, S> {
        needs_session_events.store(false, Ordering::Release);
        Objects {
            registry,
            residency,
            bind,
            region,
            guest,
            shares,
            listed,
            residents: HashMap::new(),
            file_mapped: false,
            synced: 0,
            needs_session_events,
            next_object: u32::MAX,
            usage: Usage::new(registry.file_vm()),
            watches: Watches::default(),
            session: std::marker::PhantomData,
        }
    }

    pub fn sync_event_routing(&self) {
        let needs = self.synced > 0 || self.usage.has_exec_records();
        self.needs_session_events.store(needs, Ordering::Release);
    }

    #[must_use]
    pub fn usage(&self) -> &Usage {
        &self.usage
    }
}

impl<R, S: SessionOps + ?Sized> Drop for Objects<R, S> {
    fn drop(&mut self) {
        if let Some(region) = &self.region {
            for &object in self.residents.keys() {
                region.unmap(object);
            }
        }
        self.unmap_file();
    }
}
