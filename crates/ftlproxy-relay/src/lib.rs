// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::convert::Infallible;
use std::error::Error;
use std::num::{NonZeroU64, NonZeroUsize};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::Args;
use ftlproxy_backend::{DisplayConfig, DisplayLimits, HelloReplies, Immediate, ServeOptions};
use ftlproxy_causes::causes;
use ftlproxy_exec::{Opened, Source};
use ftlproxy_exec_wrappers::Logged;
use ftlproxy_executor::{CallError, Executor, InProcessExecutor, SessionGroup, discard_events};
use ftlproxy_host_driver::HostDriver;
use ftlproxy_host_driver::region::RegionSizeError;
use ftlproxy_inherited_fd::{ListenerKind, clone_unix_listener};
use ftlproxy_log::{Event, Level, Log, LogFile};
use ftlproxy_report::{NextStep, print_failure};
use ftlproxy_residency::ResidencyKind;
use ftlproxy_residency_direct::Direct;
use ftlproxy_residency_mirrored::Mirrored;
use ftlproxy_vendors_host::Vendor;
use ftlproxy_wire::Called;

use display_socket::{DisplaySocketGuard, bind_display_socket};
use listener::{InheritedListeners, listeners};
use maybe_logged::MaybeLogged;
use relay_error::RelayError;

mod display_socket;
mod listener;
mod maybe_logged;
mod relay_error;

#[derive(Args)]
pub struct Options {
    /// The executor: the host service, vsock:<cid>:<port>, tcp:<host or ip>:<port> or
    /// unix:<path>, a snapshot file, snapshot:<file>, or a render node of this machine,
    /// node:<path>. The test relay also runs the emulation of objects, VMs and binds with the other
    /// replies of a snapshot file, emulated:<file>.
    #[arg(long)]
    executor: Source,
    /// Where the objects of the guest reside.
    #[arg(long, default_value_t = ResidencyKind::Mirrored)]
    residency: ResidencyKind,
    /// The directory of the log of every event, each call included. Without it, the relay writes
    /// only its lifecycle events, to standard error.
    #[arg(long)]
    log_dir: Option<PathBuf>,
    /// An inherited listening `AF_UNIX` `SOCK_SEQPACKET` file descriptor for host display
    /// redemption.
    #[arg(long, group = "display_export")]
    display_export_fd: Option<i32>,
    /// Bind a fresh `AF_UNIX` `SOCK_SEQPACKET` listening socket (mode 0600) at this path for host
    /// display redemption.
    #[arg(long, group = "display_export")]
    display_export_socket: Option<PathBuf>,
    /// Maximum number of simultaneously live display exports per device generation.
    #[arg(long)]
    display_max_exports: Option<NonZeroUsize>,
    /// Maximum total bytes across simultaneously live display buffer exports per device
    /// generation.
    #[arg(long)]
    display_max_bytes: Option<NonZeroU64>,
}

pub trait Hooks {
    type Error: Error + NextStep + 'static;

    fn hello_replies(&self) -> Arc<dyn HelloReplies> {
        Arc::new(Immediate)
    }

    /// # Errors
    ///
    /// Fails when the hook does not set up.
    fn executor<E: Executor + 'static>(
        &self,
        executor: E,
    ) -> Result<Arc<dyn Executor>, Self::Error> {
        Ok(Arc::new(executor))
    }

    /// # Errors
    ///
    /// Fails when the hook does not set up.
    fn in_process_executor<E: InProcessExecutor + 'static>(
        &self,
        executor: E,
    ) -> Result<Arc<dyn InProcessExecutor>, Self::Error> {
        Ok(Arc::new(executor))
    }
}

pub struct NoHooks;

impl Hooks for NoHooks {
    type Error = Infallible;
}

#[must_use]
pub fn run<H: Hooks>(options: &Options, hooks: &H) -> ExitCode {
    let served = if let Some(dir) = &options.log_dir {
        LogFile::create(dir, "ftlproxy-relay")
            .map_err(RelayError::CreateLog)
            .and_then(|file| serve(options, hooks, file.log()))
            .map_err(|error| print_failure("ftlproxy-relay", &error))
    } else {
        let log = Arc::new(Log::lifecycle_on_stderr());
        serve(options, hooks, &log).map_err(|error| {
            log.write(Event::RelayFailed {
                error: causes(&error),
                next_step: error.next_step().to_owned(),
            });
        })
    };
    if served.is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn serve<H: Hooks>(
    options: &Options,
    hooks: &H,
    log: &Arc<Log>,
) -> Result<(), RelayError<H::Error>> {
    let InheritedListeners {
        vhost_user,
        display_export,
    } = listeners().map_err(RelayError::Listener)?;
    let (display, display_guard) = open_display(options, display_export)?;
    match options.residency {
        ResidencyKind::Mirrored => run_mirrored(options, hooks, vhost_user, display, log)?,
        ResidencyKind::Direct => run_direct(options, hooks, vhost_user, display, log)?,
    }
    drop(display_guard);
    log.write_failure()
        .map(RelayError::LogIncomplete)
        .map_or(Ok(()), Err)
}

fn open_display<H>(
    options: &Options,
    inherited_display: Option<OwnedFd>,
) -> Result<(Option<DisplayConfig>, Option<DisplaySocketGuard>), RelayError<H>> {
    let has_cli_listener =
        options.display_export_fd.is_some() || options.display_export_socket.is_some();
    if inherited_display.is_some() && has_cli_listener {
        return Err(RelayError::DisplayListenerConflict);
    }
    let limits = DisplayLimits {
        max_exports: options.display_max_exports.map(NonZeroUsize::get),
        max_bytes: options.display_max_bytes.map(NonZeroU64::get),
    };
    if let Some(listener) = inherited_display {
        return Ok((Some(DisplayConfig { listener, limits }), None));
    }
    if let Some(fd) = options.display_export_fd {
        let listener = clone_unix_listener(fd, ListenerKind::Seqpacket)
            .map_err(RelayError::DisplayListener)?;
        return Ok((Some(DisplayConfig { listener, limits }), None));
    }
    if let Some(path) = &options.display_export_socket {
        let (listener, guard) = bind_display_socket(path).map_err(RelayError::DisplaySocket)?;
        return Ok((Some(DisplayConfig { listener, limits }), Some(guard)));
    }
    if options.display_max_exports.is_some() || options.display_max_bytes.is_some() {
        return Err(RelayError::DisplayLimitsWithoutListener);
    }
    Ok((None, None))
}

fn run_mirrored<H: Hooks>(
    options: &Options,
    hooks: &H,
    listener: UnixListener,
    display: Option<DisplayConfig>,
    log: &Arc<Log>,
) -> Result<(), RelayError<H::Error>> {
    let Opened { executor, vendor } = options
        .executor
        .open(Vendor::from_drm_name, Some(log.clone()))?;
    let Device {
        executor,
        hello,
        region,
    } = device(options, hooks, log, executor, vendor)?;
    let executor = hooks.executor(executor).map_err(RelayError::Hook)?;
    let residency = Arc::new(Mirrored);
    ftlproxy_backend::serve_with_options(
        executor,
        vendor,
        residency,
        listener,
        log,
        ServeOptions {
            region,
            display,
            hello,
        },
    )
    .map_err(RelayError::Serve)
}

fn run_direct<H: Hooks>(
    options: &Options,
    hooks: &H,
    listener: UnixListener,
    display: Option<DisplayConfig>,
    log: &Arc<Log>,
) -> Result<(), RelayError<H::Error>> {
    let Opened { executor, vendor } = options
        .executor
        .open_in_process(Vendor::from_drm_name, Some(log.clone()))?;
    let Device {
        executor,
        hello,
        region,
    } = device(options, hooks, log, executor, vendor)?;
    let executor = hooks
        .in_process_executor(executor)
        .map_err(RelayError::Hook)?;
    let residency = Arc::new(Direct::new(vendor));
    ftlproxy_backend::serve_in_process_with_options(
        executor,
        vendor,
        residency,
        listener,
        log,
        ServeOptions {
            region,
            display,
            hello,
        },
    )
    .map_err(RelayError::Serve)
}

struct Device<E> {
    executor: MaybeLogged<E>,
    hello: Arc<dyn HelloReplies>,
    region: Option<NonZeroU64>,
}

fn device<E: Executor, H: Hooks>(
    options: &Options,
    hooks: &H,
    log: &Arc<Log>,
    executor: E,
    vendor: Vendor,
) -> Result<Device<E>, RelayError<H::Error>> {
    relay_started(options, &executor, log)?;
    let hello = hooks.hello_replies();
    let executor = if log.keeps(Level::Trace) {
        MaybeLogged::Logged(Logged::new(executor, log.clone(), vendor))
    } else {
        MaybeLogged::Bare(executor)
    };
    let region = region_size(&executor, vendor, log)?;
    Ok(Device {
        executor,
        hello,
        region,
    })
}

fn relay_started<H>(
    options: &Options,
    executor: &impl Executor,
    log: &Log,
) -> Result<(), RelayError<H>> {
    let identity = executor.identity().map_err(RelayError::Identity)?;
    log.write(Event::Relay {
        executor: options.executor.to_string(),
        vendor: identity.pci_config.vendor(),
        device: identity.pci_config.device(),
        driver: String::from_utf8_lossy(&identity.drm.name).into_owned(),
    });
    Ok(())
}

fn region_size<H>(
    executor: &impl Executor,
    vendor: Vendor,
    log: &Log,
) -> Result<Option<NonZeroU64>, RelayError<H>> {
    let group = SessionGroup::distinct();
    let mut sessions = HashMap::new();
    let mut stopped = None;
    let size = vendor.shared_region_size(&mut |file, nr, args, segments| {
        let session = match sessions.entry(file) {
            Entry::Occupied(open) => open.into_mut(),
            Entry::Vacant(unopened) => match executor.open(group, discard_events(), file) {
                Ok(session) => unopened.insert(session),
                Err(errno) => {
                    stopped = Some(RelayError::RegionSession(errno));
                    return None;
                }
            },
        };
        match session.call(nr, args, segments) {
            Ok(executed) => Some(executed.called),
            Err(CallError::Refused(errno)) => Some(Called {
                result: Err(errno),
                args: args.to_vec(),
            }),
            Err(error) => {
                stopped = Some(RelayError::RegionCall(error));
                None
            }
        }
    });
    if let Some(error) = stopped {
        return Err(error);
    }
    match size {
        Err(RegionSizeError::NoQuery(errno)) => {
            log.write(Event::SharedRegionAbsent { errno: errno.get() });
            Ok(None)
        }
        size => size.map_err(RelayError::Region),
    }
}
