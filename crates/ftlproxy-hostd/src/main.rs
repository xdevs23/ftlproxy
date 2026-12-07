// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::{ArgGroup, Args, Parser, Subcommand};
use ftlproxy_exec::{Source, open_policed_local};
use ftlproxy_exec_local::WakeSignal;
use ftlproxy_exec_snapshot::{Origin, Snapshot};
use ftlproxy_exec_transport::{Listener, Server, Shutdown};
use ftlproxy_exec_wrappers::Logged;
use ftlproxy_host_driver::HostDriver;
use ftlproxy_log::{Event, Log, LogFile};
use ftlproxy_render_nodes::KernelDevices;
use ftlproxy_report::print_failure;
use ftlproxy_vendors_host::Vendor;
use time::OffsetDateTime;

use endpoint::Endpoint;
use failure::HostdFailed;
use startup::Startup;

mod endpoint;
mod failure;
mod startup;
#[cfg(test)]
mod tests;

const SERVICE_VERSION: u32 = 1;

#[derive(Parser)]
#[command(about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Serve the executor protocol on one or more listeners until SIGINT or SIGTERM.
    Serve(Serve),
    /// Capture device identity and `DEVICE_QUERY` responses under host policy to a snapshot file.
    Snapshot {
        /// Render node path (defaults to the machine's only render node).
        #[arg(long)]
        render: Option<PathBuf>,
        /// Output snapshot file path.
        #[arg(long)]
        out: PathBuf,
    },
}

#[derive(Args)]
#[command(group(
    ArgGroup::new("listeners")
        .required(true)
        .multiple(true)
        .args(["addr", "unix", "vsock"]),
))]
struct Serve {
    /// Render node path (defaults to the machine's only render node).
    #[arg(long)]
    render: Option<PathBuf>,
    /// Directory for structured JSONL logs (defaults to lifecycle events on stderr).
    #[arg(long)]
    log_dir: Option<PathBuf>,
    /// TCP bind address, e.g. 127.0.0.1:9900, 0.0.0.0:9900, or [::]:9900 (repeatable).
    #[arg(long, value_name = "SOCKET_ADDR")]
    addr: Vec<SocketAddr>,
    /// Unix socket path (owner-only 0600, repeatable).
    #[arg(long, value_name = "PATH")]
    unix: Vec<PathBuf>,
    /// Vsock port to listen on, paired with --allow-cid (repeatable).
    #[arg(long, value_name = "PORT", requires = "allow_cid")]
    vsock: Vec<u32>,
    /// Allowed vsock peer CID (repeatable, requires --vsock).
    #[arg(long, value_name = "CID", requires = "vsock")]
    allow_cid: Vec<u32>,
}

fn main() -> ExitCode {
    match run(Cli::parse().command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => {
            print_failure("ftlproxy-hostd", &failure);
            ExitCode::FAILURE
        }
    }
}

fn run(command: Command) -> Result<(), HostdFailed> {
    let wake = WakeSignal::install().map_err(HostdFailed::WakeHandlerNotInstalled)?;
    match command {
        Command::Serve(serve) => serve.run(wake),
        Command::Snapshot { render, out } => {
            let render = chosen_render(render)?;
            let executor = open_policed_local(render.clone(), wake, None, Vendor::from_drm_name)
                .map_err(|source| HostdFailed::RenderUnopened {
                    render: render.clone(),
                    source,
                })?;
            let vendor = executor.vendor();
            let origin = Origin::Captured {
                executor: Source::Node(render.clone()).to_string(),
                at: OffsetDateTime::now_utc(),
            };
            Snapshot::capture(&executor, origin, |call| vendor.sweep(call))
                .map_err(|source| HostdFailed::SnapshotUncaptured { render, source })?
                .write(&out)
                .map_err(|source| HostdFailed::SnapshotUnwritten { out, source })
        }
    }
}

impl Serve {
    fn run(self, wake: WakeSignal) -> Result<(), HostdFailed> {
        let log = match &self.log_dir {
            Some(dir) => LogFile::create(dir, "ftlproxy-hostd")
                .map_err(|source| HostdFailed::LogUncreated {
                    dir: dir.clone(),
                    source,
                })?
                .log()
                .clone(),
            None => Arc::new(Log::lifecycle_on_stderr()),
        };
        let listeners = self.listen()?;
        let render = chosen_render(self.render)?;
        let policed = open_policed_local(
            render.clone(),
            wake,
            Some(log.clone()),
            Vendor::from_drm_name,
        )
        .map_err(|source| HostdFailed::RenderUnopened {
            render: render.clone(),
            source,
        })?;
        let device =
            policed
                .inner()
                .device()
                .map_err(|source| HostdFailed::PciAddressUnresolved {
                    render: render.clone(),
                    source,
                })?;
        let vendor = policed.vendor();
        let executor = Logged::new(policed, log.clone(), vendor);
        let server = Server::new(Arc::new(executor), SERVICE_VERSION, log.clone());
        let listening = server
            .listen(&listeners)
            .map_err(HostdFailed::ServingFailed)?;
        let shutdown = Shutdown::on_termination_signal().map_err(HostdFailed::SignalsUnhandled)?;
        for listener in &listeners {
            log.write(Event::Serving {
                version: SERVICE_VERSION,
                render: render.clone(),
                device: device.clone(),
                listener: listener.to_string(),
            });
        }
        eprint!(
            "{}",
            Startup::new(&render, &device, vendor.drm_name(), &listeners)
        );
        listening
            .serve(shutdown)
            .map_err(HostdFailed::ServingFailed)?;
        log.write_failure()
            .map(HostdFailed::LogIncomplete)
            .map_or(Ok(()), Err)
    }

    fn endpoints(&self) -> impl Iterator<Item = Endpoint> + '_ {
        let tcp = self.addr.iter().copied().map(Endpoint::Tcp);
        let unix = self.unix.iter().cloned().map(Endpoint::Unix);
        let vsock = self.vsock.iter().map(|&port| Endpoint::Vsock { port });
        tcp.chain(unix).chain(vsock)
    }

    fn listen(&self) -> Result<Vec<Listener>, HostdFailed> {
        self.endpoints()
            .map(|endpoint| match endpoint.listen(&self.allow_cid) {
                Ok(listener) => Ok(listener),
                Err(source) => Err(HostdFailed::ListenerUnbound { endpoint, source }),
            })
            .collect()
    }
}

fn chosen_render(render: Option<PathBuf>) -> Result<PathBuf, HostdFailed> {
    match render {
        Some(render) => Ok(render),
        None => KernelDevices::running()
            .only_render_node()
            .map(|node| node.path().to_owned())
            .map_err(HostdFailed::RenderUnchosen),
    }
}
