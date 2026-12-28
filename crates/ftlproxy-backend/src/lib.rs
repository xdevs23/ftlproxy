// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

use std::io;
use std::num::NonZeroU64;
use std::os::unix::net::UnixListener;
use std::sync::Arc;
use std::thread;

use ftlproxy_backend_objects::{Bind, ObjectsConfig, SessionOps};
use ftlproxy_backend_region::Region;
use ftlproxy_core::host::HostVendor;
use ftlproxy_display_redeem::Server as RedeemServer;
use ftlproxy_executor::{Events, Executor, InProcessExecutor, Session, SessionGroup, io_error};
use ftlproxy_host_driver::{huge_page_size, page_size};
use ftlproxy_log::{Event as LogEvent, Log};
use ftlproxy_mutex_lock::lock;
use ftlproxy_residency::Residency;
use ftlproxy_wire::{Errno, Identity, PROTOCOL_VERSION, SessionFile};
use vhost::vhost_user::{Error as VhostUserError, Listener};
use vhost_user_backend::{Error as DaemonError, VhostUserBackend, VhostUserDaemon};

#[cfg(test)]
mod bench;
mod bind_worker;
mod delivery;
mod device;
mod display;
mod hello;
mod io_pool;
mod ring;
mod session;
mod shared;

use device::{Device, DeviceConfig};
use display::DisplayRedeemer;
pub use display::{DisplayConfig, DisplayLimits};
pub use hello::{Answer, HelloReplies, Immediate, Sent};

/// Optional features and configuration for serving a backend device.
pub struct ServeOptions {
    pub region: Option<NonZeroU64>,
    pub display: Option<DisplayConfig>,
    pub hello: Arc<dyn HelloReplies>,
}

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
    serve_with_options(
        executor,
        registry,
        residency,
        listener,
        log,
        ServeOptions {
            region,
            display: None,
            hello,
        },
    )
}

/// # Errors
///
/// As [`serve`] fails, or when starting or running the display redemption server fails.
pub fn serve_with_options<R: HostVendor>(
    executor: Arc<dyn Executor>,
    registry: R,
    residency: Arc<dyn Residency>,
    listener: UnixListener,
    log: &Arc<Log>,
    options: ServeOptions,
) -> io::Result<()> {
    let objects = ObjectsConfig {
        residency,
        bind: None,
    };
    serve_with(executor, registry, objects, listener, log, options)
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
    serve_in_process_with_options(
        executor,
        registry,
        residency,
        listener,
        log,
        ServeOptions {
            region,
            display: None,
            hello,
        },
    )
}

/// # Errors
///
/// As [`serve_with_options`] fails.
pub fn serve_in_process_with_options<R: HostVendor, B: Residency + Bind + 'static>(
    executor: Arc<dyn InProcessExecutor>,
    registry: R,
    residency: Arc<B>,
    listener: UnixListener,
    log: &Arc<Log>,
    options: ServeOptions,
) -> io::Result<()> {
    let bind: Arc<dyn Bind> = residency.clone();
    let objects = ObjectsConfig {
        residency,
        bind: Some(bind),
    };
    serve_with(executor, registry, objects, listener, log, options)
}

fn serve_with<R, E>(
    executor: Arc<E>,
    registry: R,
    objects: ObjectsConfig,
    listener: UnixListener,
    log: &Arc<Log>,
    options: ServeOptions,
) -> io::Result<()>
where
    R: HostVendor,
    E: DeviceExecutor + ?Sized + 'static,
{
    let identity = Identity {
        version: PROTOCOL_VERSION,
        device: executor.identity().map_err(io_error)?,
    };
    let region = options.region.map(|size| {
        Arc::new(Region::new(
            size,
            page_size(),
            huge_page_size(),
            log.clone(),
        ))
    });
    let (redeem_server, display_limits) = match options.display {
        Some(DisplayConfig { listener, limits }) => {
            let server = RedeemServer::new(listener).map_err(io::Error::other)?;
            (Some(server), limits)
        }
        None => (None, DisplayLimits::default()),
    };
    let display_enabled = redeem_server.is_some();
    let config = DeviceConfig {
        region,
        identity,
        hello: options.hello,
        display_enabled,
        display_limits,
    };
    let device = Arc::new(Device::new(
        executor,
        registry,
        objects,
        config,
        log.clone(),
    ));
    thread::scope(|scope| {
        let redeemer = DisplayRedeemer::new(device.executor(), device.display(), log.clone());
        let redeem_thread = match redeem_server {
            Some((server, shutdown)) => {
                let redeem_log = log.clone();
                let handle = thread::Builder::new()
                    .name("display-redeem".into())
                    .spawn_scoped(scope, move || {
                        let outcome = server.serve_with(&redeemer);
                        if let Err(error) = &outcome {
                            redeem_log.write(LogEvent::RequestFailed {
                                error: format!("display redeem server failed: {error}"),
                            });
                        }
                        outcome
                    })?;
                Some((handle, shutdown))
            }
            None => None,
        };
        let result = run_vhost_daemon(&device, listener, log);
        if let Some((handle, shutdown)) = redeem_thread {
            shutdown.stop();
            let redeem_result = match handle.join() {
                Ok(Ok(())) => Ok(()),
                Ok(Err(error)) => Err(io::Error::other(error)),
                Err(_) => {
                    log.write(LogEvent::RequestFailed {
                        error: "display redeem thread panicked".into(),
                    });
                    Err(io::Error::other("display redeem thread panicked"))
                }
            };
            result?;
            redeem_result?;
            return Ok(());
        }
        result
    })
}

fn run_vhost_daemon<R, E>(
    device: &Arc<Device<R, E>>,
    listener: UnixListener,
    log: &Arc<Log>,
) -> io::Result<()>
where
    R: HostVendor,
    E: DeviceExecutor + ?Sized + 'static,
{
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

    fn open_session(
        &self,
        group: SessionGroup,
        events: Events,
        file: SessionFile,
    ) -> Result<Box<Self::Session>, Errno>;
}

impl DeviceExecutor for dyn Executor {
    type Session = dyn Session;

    fn open_session(
        &self,
        group: SessionGroup,
        events: Events,
        file: SessionFile,
    ) -> Result<Box<Self::Session>, Errno> {
        self.open(group, events, file)
    }
}

impl DeviceExecutor for dyn InProcessExecutor {
    type Session = dyn ftlproxy_executor::InProcessSession;

    fn open_session(
        &self,
        group: SessionGroup,
        events: Events,
        file: SessionFile,
    ) -> Result<Box<Self::Session>, Errno> {
        self.open_in_process(group, events, file)
    }
}
