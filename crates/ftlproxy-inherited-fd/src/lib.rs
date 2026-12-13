// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::io;
use std::num::NonZeroI32;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::ptr;

use rustix::net::sockopt::{socket_acceptconn, socket_domain, socket_type};
use rustix::net::{AddressFamily, SocketType};

#[cfg(test)]
mod tests;

const FIRST_INHERITABLE_FD: RawFd = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListenerKind {
    Seqpacket,
    Stream,
}

impl ListenerKind {
    fn socket_type(self) -> SocketType {
        match self {
            ListenerKind::Seqpacket => SocketType::SEQPACKET,
            ListenerKind::Stream => SocketType::STREAM,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeerCredentials {
    pub pid: Option<NonZeroI32>,
    pub uid: u32,
    pub gid: u32,
}

#[derive(Debug)]
pub enum AdoptError {
    ReservedFd(RawFd),
    Duplicate {
        fd: RawFd,
        source: io::Error,
    },
    SocketOption {
        fd: RawFd,
        source: io::Error,
    },
    WrongFamily {
        fd: RawFd,
        family: AddressFamily,
    },
    WrongType {
        fd: RawFd,
        actual: SocketType,
        expected: SocketType,
    },
    NotListening(RawFd),
}

impl fmt::Display for AdoptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AdoptError::ReservedFd(fd) => {
                write!(f, "file descriptor {fd} is below {FIRST_INHERITABLE_FD}")
            }
            AdoptError::Duplicate { fd, .. } => {
                write!(f, "cannot duplicate file descriptor {fd} with FD_CLOEXEC")
            }
            AdoptError::SocketOption { fd, .. } => {
                write!(f, "cannot query socket options on file descriptor {fd}")
            }
            AdoptError::WrongFamily { fd, family } => write!(
                f,
                "file descriptor {fd} has address family {}, expected AF_UNIX",
                family.as_raw()
            ),
            AdoptError::WrongType {
                fd,
                actual,
                expected,
            } => write!(
                f,
                "file descriptor {fd} has socket type {}, expected {}",
                actual.as_raw(),
                expected.as_raw()
            ),
            AdoptError::NotListening(fd) => {
                write!(f, "file descriptor {fd} is not a listening socket")
            }
        }
    }
}

impl Error for AdoptError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            AdoptError::Duplicate { source, .. } | AdoptError::SocketOption { source, .. } => {
                Some(source)
            }
            AdoptError::ReservedFd(_)
            | AdoptError::WrongFamily { .. }
            | AdoptError::WrongType { .. }
            | AdoptError::NotListening(_) => None,
        }
    }
}

/// Duplicates an inherited listening `AF_UNIX` socket file descriptor with `F_DUPFD_CLOEXEC` and
/// validates that it is a listening Unix socket of `kind`.
///
/// Duplicating the descriptor guarantees exclusive ownership of the returned [`OwnedFd`] without
/// risking a double-close on `fd`, even if another handle still refers to `fd`. On validation
/// failure only the duplicate is closed and `fd` is left untouched.
///
/// # Errors
///
/// Fails with [`AdoptError`] if `fd < 3`, if `fd` is closed or cannot be duplicated, or if `fd` is
/// not a listening `AF_UNIX` socket of `kind`.
pub fn clone_unix_listener(fd: RawFd, kind: ListenerKind) -> Result<OwnedFd, AdoptError> {
    if fd < FIRST_INHERITABLE_FD {
        return Err(AdoptError::ReservedFd(fd));
    }
    let expected = kind.socket_type();

    // SAFETY: `fcntl(F_DUPFD_CLOEXEC)` accepts any integer descriptor and returns `-1` with
    // `EBADF` if `fd` is not open, without dereferencing memory or violating Rust's I/O safety
    // invariants.
    let dup = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, FIRST_INHERITABLE_FD) };
    if dup < 0 {
        return Err(AdoptError::Duplicate {
            fd,
            source: io::Error::last_os_error(),
        });
    }

    // SAFETY: `dup >= 0` is a brand-new exclusive file descriptor allocated by
    // `fcntl(F_DUPFD_CLOEXEC)` above, with `FD_CLOEXEC` already set, owned by nothing else in this
    // process.
    let owned = unsafe { OwnedFd::from_raw_fd(dup) };

    let family = socket_domain(&owned).map_err(|errno| AdoptError::SocketOption {
        fd,
        source: errno.into(),
    })?;
    if family != AddressFamily::UNIX {
        return Err(AdoptError::WrongFamily { fd, family });
    }

    let actual = socket_type(&owned).map_err(|errno| AdoptError::SocketOption {
        fd,
        source: errno.into(),
    })?;
    if actual != expected {
        return Err(AdoptError::WrongType {
            fd,
            actual,
            expected,
        });
    }

    let listening = socket_acceptconn(&owned).map_err(|errno| AdoptError::SocketOption {
        fd,
        source: errno.into(),
    })?;
    if !listening {
        return Err(AdoptError::NotListening(fd));
    }

    Ok(owned)
}

/// Reads the peer credentials of a connected `AF_UNIX` socket via `SO_PEERCRED`.
///
/// Unlike `rustix 1.1.6`'s `socket_peercred`, this maps `pid == 0` (which Linux returns when the
/// peer lies outside the caller's PID namespace) to `None` instead of constructing an invalid
/// `NonZeroI32`.
///
/// # Errors
///
/// Fails with the OS error from `getsockopt(SOL_SOCKET, SO_PEERCRED)` or `InvalidData` if the
/// kernel returns an unexpected credential struct length.
pub fn peer_credentials(fd: BorrowedFd<'_>) -> io::Result<PeerCredentials> {
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = libc::socklen_t::try_from(size_of::<libc::ucred>())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // SAFETY: `fd` borrows a live open descriptor, `cred` is a valid writable `libc::ucred` of
    // length `len`, and `getsockopt(SOL_SOCKET, SO_PEERCRED)` writes at most `len` bytes into it.
    let rc = unsafe {
        libc::getsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            ptr::from_mut(&mut cred).cast(),
            &raw mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    if usize::try_from(len) != Ok(size_of::<libc::ucred>()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "SO_PEERCRED returned unexpected length",
        ));
    }
    Ok(PeerCredentials {
        pid: NonZeroI32::new(cred.pid),
        uid: cred.uid,
        gid: cred.gid,
    })
}
