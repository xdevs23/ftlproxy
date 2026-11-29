// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

use std::io;
use std::num::NonZeroU64;
use std::os::unix::net::UnixListener;
use std::sync::Arc;

use ftlproxy_backend_objects::{Bind, ObjectsConfig, SessionOps};
use ftlproxy_backend_region::{HostKernelVhost, Region};
use ftlproxy_core::host::HostVendor;
use ftlproxy_executor::{Events, Executor, InProcessExecutor, Session, io_error};
use ftlproxy_host_driver::page_size;
use ftlproxy_log::{Event as LogEvent, Log};
use ftlproxy_mutex_lock::lock;
use ftlproxy_residency::Residency;
use ftlproxy_wire::{Errno, Identity, PROTOCOL_VERSION};
use vhost::vhost_user::{Error as VhostUserError, Listener};
use vhost_user_backend::{Error as DaemonError, VhostUserBackend, VhostUserDaemon};

#[cfg(test)]
mod bench;
mod delivery;
mod device;
mod hello;
mod ring;
mod session;
mod shared;
#[cfg(any(test, feature = "testing"))]
pub mod testing;

use device::Device;
pub use hello::{Answer, HelloReplies, Immediate, Sent};

/// # Errors
///
/// Fails when the executor gives no identity, or when accepting the frontend or running the device
/// fails.
pub fn serve<R: HostVendor>(
    executor: Arc<dyn Executor>,
    registry: R,
    residency: Arc<dyn Residency>,
    region: Option<NonZeroU64>,
    listener: UnixListener,
    log: &Arc<Log>,
    hello: Arc<dyn HelloReplies>,
) -> io::Result<()> {
    let objects = ObjectsConfig {
        residency,
        bind: None,
    };
    serve_with(executor, registry, objects, region, listener, log, hello)
}

/// # Errors
///
/// As [`serve`] fails.
pub fn serve_in_process<R: HostVendor, B: Residency + Bind + 'static>(
    executor: Arc<dyn InProcessExecutor>,
    registry: R,
    residency: Arc<B>,
    region: Option<NonZeroU64>,
    listener: UnixListener,
    log: &Arc<Log>,
    hello: Arc<dyn HelloReplies>,
) -> io::Result<()> {
    let bind: Arc<dyn Bind> = residency.clone();
    let objects = ObjectsConfig {
        residency,
        bind: Some(bind),
    };
    serve_with(executor, registry, objects, region, listener, log, hello)
}

fn serve_with<R, E>(
    executor: Arc<E>,
    registry: R,
    objects: ObjectsConfig,
    region: Option<NonZeroU64>,
    listener: UnixListener,
    log: &Arc<Log>,
    hello: Arc<dyn HelloReplies>,
) -> io::Result<()>
where
    R: HostVendor,
    E: DeviceExecutor + ?Sized + 'static,
{
    let identity = Identity {
        version: PROTOCOL_VERSION,
        device: executor.identity().map_err(io_error)?,
    };
    let region = region.map(|size| {
        let kernel_vhost = Arc::new(HostKernelVhost);
        Arc::new(Region::new(size, page_size(), log.clone(), kernel_vhost))
    });
    let device = Device::new(
        executor,
        registry,
        objects,
        region,
        identity,
        hello,
        log.clone(),
    );
    let device = Arc::new(device);
    let memory = lock(&device.shared.memory).clone();
    let mut daemon = VhostUserDaemon::new("ftlproxy".into(), device.clone(), memory)
        .map_err(|error| daemon_error(&error))?;
    daemon
        .start(&mut Listener::from(listener))
        .map_err(|error| daemon_error(&error))?;
    log.write(LogEvent::FrontendConnected);
    let ended = daemon.wait();
    log.write(LogEvent::FrontendGone);
    device.reset_device();
    device.join_sessions();
    match ended {
        Err(DaemonError::HandleRequest(
            VhostUserError::Disconnected | VhostUserError::PartialMessage,
        )) => Ok(()),
        ended => ended.map_err(|error| daemon_error(&error)),
    }
}

fn daemon_error(error: &DaemonError) -> io::Error {
    io::Error::other(format!("{error:?}"))
}

trait DeviceExecutor: Executor + Send + Sync {
    type Session: SessionOps + ?Sized;

    fn open_session(&self, events: Events) -> Result<Box<Self::Session>, Errno>;
}

impl DeviceExecutor for dyn Executor {
    type Session = dyn Session;

    fn open_session(&self, events: Events) -> Result<Box<Self::Session>, Errno> {
        self.open(events)
    }
}

impl DeviceExecutor for dyn InProcessExecutor {
    type Session = dyn ftlproxy_executor::InProcessSession;

    fn open_session(&self, events: Events) -> Result<Box<Self::Session>, Errno> {
        self.open_in_process(events)
    }
}
