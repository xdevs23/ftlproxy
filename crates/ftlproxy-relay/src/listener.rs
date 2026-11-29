// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixListener;

use rustix::net::sockopt::{socket_acceptconn, socket_domain, socket_type};
use rustix::net::{AddressFamily, SocketType};

#[cfg(test)]
mod tests;

#[derive(Debug)]
pub(crate) enum ListenerError {
    Call(io::Error),
    Family(AddressFamily),
    Type(SocketType),
    NotListening,
}

impl From<rustix::io::Errno> for ListenerError {
    fn from(errno: rustix::io::Errno) -> ListenerError {
        ListenerError::Call(errno.into())
    }
}

impl fmt::Display for ListenerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ListenerError::Call(_) => f.write_str("a call on the socket fails"),
            ListenerError::Family(family) => {
                write!(f, "the socket has the address family {}", family.as_raw())
            }
            ListenerError::Type(kind) => write!(f, "the socket has the type {}", kind.as_raw()),
            ListenerError::NotListening => f.write_str("the socket is not listening"),
        }
    }
}

impl Error for ListenerError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            ListenerError::Call(error) => Some(error),
            ListenerError::Family(_) | ListenerError::Type(_) | ListenerError::NotListening => None,
        }
    }
}

pub(crate) fn listener() -> Result<UnixListener, ListenerError> {
    let socket = io::stdin()
        .as_fd()
        .try_clone_to_owned()
        .map_err(ListenerError::Call)?;
    unix_listener(socket)
}

fn unix_listener(socket: OwnedFd) -> Result<UnixListener, ListenerError> {
    let family = socket_domain(&socket)?;
    if family != AddressFamily::UNIX {
        return Err(ListenerError::Family(family));
    }
    let kind = socket_type(&socket)?;
    if kind != SocketType::STREAM {
        return Err(ListenerError::Type(kind));
    }
    if !socket_acceptconn(&socket)? {
        return Err(ListenerError::NotListening);
    }
    Ok(UnixListener::from(socket))
}
