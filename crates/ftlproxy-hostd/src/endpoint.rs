// SPDX-License-Identifier: GPL-3.0-only

use std::fmt;
use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;

use ftlproxy_exec_transport::Listener;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Endpoint {
    Tcp(SocketAddr),
    Unix(PathBuf),
    Vsock { port: u32 },
}

impl Endpoint {
    pub(crate) fn listen(&self, allowed: &[u32]) -> io::Result<Listener> {
        match self {
            Endpoint::Tcp(address) => Listener::tcp(*address),
            Endpoint::Unix(path) => Listener::unix(path),
            Endpoint::Vsock { port } => Listener::vsock(*port, allowed.to_vec()),
        }
    }
}

impl fmt::Display for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Endpoint::Tcp(address) => write!(f, "the TCP address {address}"),
            Endpoint::Unix(path) => write!(f, "the Unix socket {}", path.display()),
            Endpoint::Vsock { port } => write!(f, "vsock port {port}"),
        }
    }
}
