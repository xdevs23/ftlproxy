// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

use std::error::Error;
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use ftlproxy_exec::{Source, open_policed_local};
use ftlproxy_exec_local::{LocalOpenError, WakeSignal};
use ftlproxy_exec_snapshot::{Origin, Snapshot};
use ftlproxy_exec_transport::{Listener, Server};
use ftlproxy_exec_wrappers::Logged;
use ftlproxy_host_driver::HostDriver;
use ftlproxy_log::{Event, LogFile};
use ftlproxy_report::{NextStep, print_failure};
use ftlproxy_vendors::Vendor;
use time::OffsetDateTime;

const SERVICE_VERSION: u32 = 1;

#[derive(Parser)]
#[command(about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Runs a server of the executor protocol on a stream socket.
    ServeStream {
        /// The render node.
        #[arg(long)]
        render: PathBuf,
        /// The directory of the log.
        #[arg(long)]
        log_dir: PathBuf,
        #[command(subcommand)]
        transport: Transport,
    },
    /// Writes the identity of the device and its reply to every `DEVICE_QUERY`, under the host
    /// policy, to a snapshot file.
    Snapshot {
        /// The render node.
        #[arg(long)]
        render: PathBuf,
        /// The snapshot file.
        #[arg(long)]
        out: PathBuf,
    },
}

#[derive(Subcommand)]
enum Transport {
    /// On a vsock port, from the machines that are allowed.
    Vsock {
        /// The port.
        #[arg(long)]
        port: u32,
        /// The context id of a machine that may connect. Repeatable.
        #[arg(long, required = true)]
        allow_cid: Vec<u32>,
    },
    /// On a TCP port of the loopback interface, from every process of this machine.
    Tcp {
        /// The port.
        #[arg(long)]
        port: u16,
    },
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

#[derive(Debug, PartialEq, Eq)]
enum Endpoint {
    Vsock { port: u32 },
    LoopbackTcp { port: u16 },
}

impl From<&Transport> for Endpoint {
    fn from(transport: &Transport) -> Endpoint {
        match *transport {
            Transport::Vsock { port, .. } => Endpoint::Vsock { port },
            Transport::Tcp { port } => Endpoint::LoopbackTcp { port },
        }
    }
}

impl fmt::Display for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Endpoint::Vsock { port } => write!(f, "vsock port {port}"),
            Endpoint::LoopbackTcp { port } => {
                write!(f, "TCP port {port} of the loopback interface")
            }
        }
    }
}

impl Transport {
    fn listen(self) -> io::Result<Listener> {
        match self {
            Transport::Vsock { port, allow_cid } => Listener::vsock(port, allow_cid),
            Transport::Tcp { port } => Listener::loopback_tcp(port),
        }
    }
}

#[derive(Debug)]
enum HostdFailed {
    WakeHandlerNotInstalled(io::Error),
    LogUncreated {
        dir: PathBuf,
        source: io::Error,
    },
    RenderUnopened {
        render: PathBuf,
        source: LocalOpenError,
    },
    PciAddressUnresolved {
        render: PathBuf,
        source: io::Error,
    },
    ListenerUnbound {
        endpoint: Endpoint,
        source: io::Error,
    },
    ListenerBroken {
        endpoint: Endpoint,
        source: io::Error,
    },
    SnapshotUncaptured {
        render: PathBuf,
        source: io::Error,
    },
    SnapshotUnwritten {
        out: PathBuf,
        source: io::Error,
    },
}

impl fmt::Display for HostdFailed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HostdFailed::WakeHandlerNotInstalled(_) => {
                f.write_str("cannot install the handler of SIGUSR1")
            }
            HostdFailed::LogUncreated { dir, .. } => {
                write!(f, "cannot create the log in {}", dir.display())
            }
            HostdFailed::RenderUnopened { render, .. } => {
                write!(f, "cannot open the executor of {}", render.display())
            }
            HostdFailed::PciAddressUnresolved { render, .. } => {
                write!(
                    f,
                    "cannot find the PCI address of the device of {}",
                    render.display()
                )
            }
            HostdFailed::ListenerUnbound { endpoint, .. } => {
                write!(f, "cannot listen on {endpoint}")
            }
            HostdFailed::ListenerBroken { endpoint, .. } => {
                write!(f, "cannot accept connections on {endpoint}")
            }
            HostdFailed::SnapshotUncaptured { render, .. } => {
                write!(f, "cannot capture the snapshot of {}", render.display())
            }
            HostdFailed::SnapshotUnwritten { out, .. } => {
                write!(f, "cannot write the snapshot {}", out.display())
            }
        }
    }
}

impl Error for HostdFailed {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            HostdFailed::WakeHandlerNotInstalled(source)
            | HostdFailed::LogUncreated { source, .. }
            | HostdFailed::PciAddressUnresolved { source, .. }
            | HostdFailed::ListenerUnbound { source, .. }
            | HostdFailed::ListenerBroken { source, .. }
            | HostdFailed::SnapshotUncaptured { source, .. }
            | HostdFailed::SnapshotUnwritten { source, .. } => Some(source),
            HostdFailed::RenderUnopened { source, .. } => Some(source),
        }
    }
}

impl NextStep for HostdFailed {
    fn next_step(&self) -> &'static str {
        match self {
            HostdFailed::WakeHandlerNotInstalled(_) => {
                "check that the service may install a signal handler"
            }
            HostdFailed::LogUncreated { .. } => {
                "check that the log directory and each directory above it can be created and written by the service"
            }
            HostdFailed::RenderUnopened { source, .. } => source.next_step(),
            HostdFailed::PciAddressUnresolved { .. } => {
                "check that the render node can still be opened and that sysfs describes it"
            }
            HostdFailed::ListenerUnbound {
                endpoint: Endpoint::Vsock { .. },
                ..
            } => {
                "check that no other process listens on the port and that the vsock driver of the kernel is loaded"
            }
            HostdFailed::ListenerUnbound {
                endpoint: Endpoint::LoopbackTcp { .. },
                ..
            } => {
                "check that no other process listens on the port and that the service may bind it on the loopback interface"
            }
            HostdFailed::ListenerBroken { .. } => {
                "check that nothing closed the listening socket and that its transport is still present, then restart the service"
            }
            HostdFailed::SnapshotUncaptured { .. } => {
                "check that the device answers its identity query and accepts a new session"
            }
            HostdFailed::SnapshotUnwritten { .. } => {
                "check that the directory of the snapshot file exists and is writable"
            }
        }
    }
}

fn run(command: Command) -> Result<(), HostdFailed> {
    let wake = WakeSignal::install().map_err(HostdFailed::WakeHandlerNotInstalled)?;
    match command {
        Command::ServeStream {
            render,
            log_dir,
            transport,
        } => {
            let log = LogFile::create(&log_dir, "ftlproxy-hostd")
                .map_err(|source| HostdFailed::LogUncreated {
                    dir: log_dir,
                    source,
                })?
                .log()
                .clone();
            let endpoint = Endpoint::from(&transport);
            let listener = match transport.listen() {
                Ok(listener) => listener,
                Err(source) => return Err(HostdFailed::ListenerUnbound { endpoint, source }),
            };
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
            log.write(Event::Serving {
                version: SERVICE_VERSION,
                render,
                device,
                listener: listener.to_string(),
            });
            let vendor = policed.vendor();
            let executor = Logged::new(policed, log.clone(), vendor);
            let source =
                Server::new(Arc::new(executor), SERVICE_VERSION, log.clone()).serve(&listener);
            Err(HostdFailed::ListenerBroken { endpoint, source })
        }
        Command::Snapshot { render, out } => {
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

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::ErrorKind;
    use std::net::{Ipv4Addr, TcpListener};

    use super::*;

    fn serve_tcp(render: PathBuf, log_dir: PathBuf, port: u16) -> Command {
        Command::ServeStream {
            render,
            log_dir,
            transport: Transport::Tcp { port },
        }
    }

    #[test]
    fn a_log_directory_below_a_file_is_named_as_uncreated() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        fs::write(&file, "").unwrap();
        let log_dir = file.join("log");
        let command = serve_tcp(dir.path().join("renderD128"), log_dir.clone(), 0);
        let error = run(command).unwrap_err();
        assert!(
            matches!(&error, HostdFailed::LogUncreated { dir, .. } if *dir == log_dir),
            "{error:?}"
        );
    }

    #[test]
    fn a_port_that_another_listener_holds_is_named_as_unbound() {
        let dir = tempfile::tempdir().unwrap();
        let holder = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = holder.local_addr().unwrap().port();
        let command = serve_tcp(dir.path().join("renderD128"), dir.path().join("log"), port);
        let error = run(command).unwrap_err();
        assert!(
            matches!(
                &error,
                HostdFailed::ListenerUnbound { endpoint, source }
                    if *endpoint == Endpoint::LoopbackTcp { port }
                        && source.kind() == ErrorKind::AddrInUse
            ),
            "{error:?}"
        );
    }

    #[test]
    fn a_missing_render_node_is_named_when_serving() {
        let dir = tempfile::tempdir().unwrap();
        let render = dir.path().join("renderD128");
        let error = run(serve_tcp(render.clone(), dir.path().join("log"), 0)).unwrap_err();
        assert!(
            matches!(
                &error,
                HostdFailed::RenderUnopened {
                    render: named,
                    source: LocalOpenError::NodeUnopened(_),
                } if *named == render
            ),
            "{error:?}"
        );
    }

    #[test]
    fn a_missing_render_node_is_named_when_taking_a_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let render = dir.path().join("renderD128");
        let error = run(Command::Snapshot {
            render: render.clone(),
            out: dir.path().join("snapshot.json"),
        })
        .unwrap_err();
        assert!(
            matches!(
                &error,
                HostdFailed::RenderUnopened {
                    render: named,
                    source: LocalOpenError::NodeUnopened(_),
                } if *named == render
            ),
            "{error:?}"
        );
    }

    #[test]
    fn an_unwritten_snapshot_names_its_file_and_keeps_the_error_of_the_system() {
        let error = HostdFailed::SnapshotUnwritten {
            out: "/out/snapshot.json".into(),
            source: ErrorKind::NotFound.into(),
        };
        assert_eq!(
            error.to_string(),
            "cannot write the snapshot /out/snapshot.json"
        );
        let source = error
            .source()
            .and_then(|cause| cause.downcast_ref::<io::Error>());
        assert_eq!(source.map(io::Error::kind), Some(ErrorKind::NotFound));
    }
}
