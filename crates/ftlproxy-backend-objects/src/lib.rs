// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::sync::Arc;

use ftlproxy_backend_region::SessionRegion;
use ftlproxy_core::host::HostVendor;
use ftlproxy_executor::Session;
use ftlproxy_residency::{New, Residency, Resident};
use ftlproxy_wire::session::ObjectId;

pub use bind::{Bind, BindContext, Rewritten};
pub use failure::{Failure, MapRefusal};
pub use forward::Forwarded;
pub use guest::{Guest, HoldTimes};
pub use session::SessionOps;
pub use shares::{ReleaseExport, Shares};
pub use usage::Usage;
use watches::Watches;

mod bind;
mod call;
mod completions;
mod events;
mod failure;
mod forward;
mod guest;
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

pub struct Objects<R, S: SessionOps + ?Sized = dyn Session> {
    registry: R,
    residency: Arc<dyn Residency>,
    bind: Option<Arc<dyn Bind>>,
    region: Option<SessionRegion>,
    guest: Box<dyn Guest>,
    shares: Arc<Shares>,
    residents: HashMap<ObjectId, Box<dyn Resident>>,
    synced: usize,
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
        shares: Arc<Shares>,
    ) -> Objects<R, S> {
        Objects {
            registry,
            residency,
            bind,
            region,
            guest,
            shares,
            residents: HashMap::new(),
            synced: 0,
            next_object: u32::MAX,
            usage: Usage::new(registry.file_vm()),
            watches: Watches::default(),
            session: std::marker::PhantomData,
        }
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
    }
}
