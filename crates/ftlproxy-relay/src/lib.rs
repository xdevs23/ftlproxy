// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

use std::convert::Infallible;
use std::error::Error;
use std::num::NonZeroU64;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::Args;
use ftlproxy_backend::{HelloReplies, Immediate};
use ftlproxy_causes::causes;
use ftlproxy_exec::{Opened, Source};
use ftlproxy_exec_wrappers::Logged;
use ftlproxy_executor::{CallError, Executor, InProcessExecutor, discard_events};
use ftlproxy_host_driver::HostDriver;
use ftlproxy_host_driver::region::RegionSizeError;
use ftlproxy_log::{Event, Level, Log, LogFile};
use ftlproxy_report::{NextStep, print_failure};
use ftlproxy_residency::ResidencyKind;
use ftlproxy_residency_direct::Direct;
use ftlproxy_residency_mirrored::Mirrored;
use ftlproxy_vendors_host::Vendor;
use ftlproxy_wire::Called;

use listener::listener;
use maybe_logged::MaybeLogged;
use relay_error::RelayError;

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
    let listener = listener().map_err(RelayError::Listener)?;
    match options.residency {
        ResidencyKind::Mirrored => run_mirrored(options, hooks, listener, log)?,
        ResidencyKind::Direct => run_direct(options, hooks, listener, log)?,
    }
    log.write_failure()
        .map(RelayError::LogIncomplete)
        .map_or(Ok(()), Err)
}

fn run_mirrored<H: Hooks>(
    options: &Options,
    hooks: &H,
    listener: UnixListener,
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
    ftlproxy_backend::serve(executor, vendor, residency, region, listener, log, hello)
        .map_err(RelayError::Serve)
}

fn run_direct<H: Hooks>(
    options: &Options,
    hooks: &H,
    listener: UnixListener,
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
    ftlproxy_backend::serve_in_process(executor, vendor, residency, region, listener, log, hello)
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
    let mut session = executor
        .open(discard_events())
        .map_err(RelayError::RegionSession)?;
    let mut stopped = None;
    let size = vendor.shared_region_size(&mut |nr, args, segments| match session
        .call(nr, args, segments)
    {
        Ok(executed) => Some(executed.called),
        Err(CallError::Refused(errno)) => Some(Called {
            result: Err(errno),
            args: args.to_vec(),
        }),
        Err(error) => {
            stopped = Some(error);
            None
        }
    });
    if let Some(error) = stopped {
        return Err(RelayError::RegionCall(error));
    }
    match size {
        Err(RegionSizeError::NoQuery(errno)) => {
            log.write(Event::SharedRegionAbsent { errno: errno.get() });
            Ok(None)
        }
        size => size.map_err(RelayError::Region),
    }
}
