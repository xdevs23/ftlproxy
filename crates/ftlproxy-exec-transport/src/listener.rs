// SPDX-License-Identifier: GPL-3.0-only

use std::fmt;
use std::fs;
use std::io;
use std::net::{SocketAddr, TcpListener};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixListener;
use std::path::{self, Path, PathBuf};

use ftlproxy_async_fd::RegisteredFd;
use rustix::fs::{Mode, fchmod};
use rustix::net::{
    AddressFamily, SocketAddrUnix, SocketFlags, SocketType, acceptfrom_with, bind, listen,
    socket_with,
};
use tokio::io::Interest;
use tokio::net::unix::UCred;
use vsock::{VMADDR_CID_ANY, VMADDR_CID_HOST, VsockAddr, VsockListener, VsockStream};

use crate::address::{Address, TcpAddress};
use crate::stream::Connection;

// listen(2) of the Linux man-pages: a backlog above /proc/sys/net/core/somaxconn is silently
// truncated to it, so this backlog takes the longest queue that the system allows.
// <https://man7.org/linux/man-pages/man2/listen.2.html>
const LONGEST_BACKLOG: i32 = i32::MAX;

const OWNER_READ_WRITE: u32 = 0o600;

pub struct Listener(Bound);

enum Bound {
    Tcp {
        listener: TcpListener,
        address: SocketAddr,
    },
    Unix {
        listener: UnixListener,
        file: SocketFile,
    },
    Vsock {
        listener: VsockListener,
        address: VsockAddr,
        allowed: Vec<u32>,
    },
}

struct SocketFile(PathBuf);

impl Drop for SocketFile {
    fn drop(&mut self) {
        match fs::remove_file(&self.0) {
            Ok(()) => {}
            Err(left_for_the_next_bind_to_name) => drop(left_for_the_next_bind_to_name),
        }
    }
}

impl Listener {
    /// # Errors
    ///
    /// Fails when the socket cannot be created or bound.
    pub fn tcp(address: SocketAddr) -> io::Result<Listener> {
        let listener = TcpListener::bind(address)?;
        let address = listener.local_addr()?;
        Ok(Listener(Bound::Tcp { listener, address }))
    }

    /// Listens at `path` on a socket that only the owner of this process may connect to, and
    /// removes the socket file once dropped. Its address names the socket by an absolute path, so
    /// that it reaches the socket from any directory.
    ///
    /// # Errors
    ///
    /// Fails when the socket cannot be created or bound, such as when a file exists at `path`.
    pub fn unix(path: &Path) -> io::Result<Listener> {
        let absolute = path::absolute(path)?;
        let socket = socket_with(
            AddressFamily::UNIX,
            SocketType::STREAM,
            SocketFlags::CLOEXEC,
            None,
        )?;
        fchmod(&socket, Mode::from_raw_mode(OWNER_READ_WRITE))?;
        bind(&socket, &SocketAddrUnix::new(path)?)?;
        let file = SocketFile(absolute);
        listen(&socket, LONGEST_BACKLOG)?;
        Ok(Listener(Bound::Unix {
            listener: UnixListener::from(socket),
            file,
        }))
    }

    /// # Errors
    ///
    /// Fails when the socket cannot be created or bound.
    pub fn vsock(port: u32, allowed: Vec<u32>) -> io::Result<Listener> {
        let listener = VsockListener::bind_with_cid_port(VMADDR_CID_ANY, port)?;
        let address = listener.local_addr()?;
        Ok(Listener(Bound::Vsock {
            listener,
            address,
            allowed,
        }))
    }

    #[must_use]
    pub fn address(&self) -> Address {
        match &self.0 {
            Bound::Tcp { address, .. } => Address::from(*address),
            Bound::Unix { file, .. } => Address::Unix(file.0.clone()),
            Bound::Vsock { address, .. } => Address::Vsock {
                cid: address.cid(),
                port: address.port(),
            },
        }
    }

    /// The address at which a peer reaches this listener, with `host` naming this machine where
    /// the listener is bound to every address.
    #[must_use]
    pub fn peer_address(&self, host: &str) -> Address {
        match &self.0 {
            Bound::Tcp { address, .. } if address.ip().is_unspecified() => {
                Address::Tcp(TcpAddress::Host {
                    host: host.to_owned(),
                    port: address.port(),
                })
            }
            Bound::Vsock { address, .. } if address.cid() == VMADDR_CID_ANY => Address::Vsock {
                cid: VMADDR_CID_HOST,
                port: address.port(),
            },
            Bound::Tcp { .. } | Bound::Unix { .. } | Bound::Vsock { .. } => self.address(),
        }
    }

    #[must_use]
    pub fn is_unauthenticated_remote(&self) -> bool {
        match &self.0 {
            Bound::Tcp { address, .. } => !address.ip().to_canonical().is_loopback(),
            Bound::Unix { .. } | Bound::Vsock { .. } => false,
        }
    }

    pub(crate) fn accepting(&self) -> io::Result<Accepting> {
        Ok(match &self.0 {
            Bound::Tcp { listener, .. } => {
                let listener = listener.try_clone()?;
                listener.set_nonblocking(true)?;
                Accepting::Tcp(tokio::net::TcpListener::from_std(listener)?)
            }
            Bound::Unix { listener, .. } => {
                let listener = listener.try_clone()?;
                listener.set_nonblocking(true)?;
                Accepting::Unix(tokio::net::UnixListener::from_std(listener)?)
            }
            Bound::Vsock {
                listener, allowed, ..
            } => {
                let listener = listener.try_clone()?;
                listener.set_nonblocking(true)?;
                Accepting::Vsock {
                    listener: RegisteredFd::register(OwnedFd::from(listener))?,
                    allowed: allowed.clone(),
                }
            }
        })
    }
}

impl fmt::Display for Listener {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Bound::Tcp { address, .. } if self.is_unauthenticated_remote() => {
                write!(
                    f,
                    "{} for every machine that reaches it",
                    Address::from(*address)
                )
            }
            Bound::Tcp { address, .. } => {
                write!(
                    f,
                    "{} for every process of this machine",
                    Address::from(*address)
                )
            }
            Bound::Unix { .. } => write!(f, "{} for the owner of this process", self.address()),
            Bound::Vsock {
                address, allowed, ..
            } => write!(
                f,
                "vsock port {} for the context ids {allowed:?}",
                address.port()
            ),
        }
    }
}

pub(crate) enum Accepting {
    Tcp(tokio::net::TcpListener),
    Unix(tokio::net::UnixListener),
    Vsock {
        listener: RegisteredFd,
        allowed: Vec<u32>,
    },
}

pub(crate) enum Accepted {
    Allowed {
        connection: Connection,
        peer: String,
    },
    Refused {
        peer: String,
    },
    Unusable(io::Error),
}

impl Accepting {
    pub(crate) async fn accept(&self) -> io::Result<Accepted> {
        let set_up = match self {
            Accepting::Tcp(listener) => {
                let (stream, peer) = listener.accept().await?;
                Connection::tcp(stream).map(|connection| Accepted::Allowed {
                    connection,
                    peer: peer.to_string(),
                })
            }
            Accepting::Unix(listener) => {
                let (stream, _) = listener.accept().await?;
                stream.peer_cred().map(|credentials| Accepted::Allowed {
                    peer: unix_peer(&credentials),
                    connection: Connection::unix(stream),
                })
            }
            Accepting::Vsock { listener, allowed } => {
                let (stream, _) = listener
                    .async_io(Interest::READABLE, |listener| {
                        Ok(acceptfrom_with(
                            listener,
                            SocketFlags::NONBLOCK | SocketFlags::CLOEXEC,
                        )?)
                    })
                    .await?;
                vsock_peer(VsockStream::from(stream), allowed)
            }
        };
        Ok(set_up.unwrap_or_else(Accepted::Unusable))
    }
}

fn vsock_peer(stream: VsockStream, allowed: &[u32]) -> io::Result<Accepted> {
    let peer = stream.peer_addr()?;
    if !allowed.contains(&peer.cid()) {
        let peer = peer.to_string();
        return Ok(Accepted::Refused { peer });
    }
    Ok(Accepted::Allowed {
        connection: Connection::vsock(OwnedFd::from(stream))?,
        peer: peer.to_string(),
    })
}

fn unix_peer(credentials: &UCred) -> String {
    match credentials.pid() {
        Some(pid) => format!("process {pid} of user {}", credentials.uid()),
        None => format!("a process of user {}", credentials.uid()),
    }
}

#[cfg(test)]
mod tests;
