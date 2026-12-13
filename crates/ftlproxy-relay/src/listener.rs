// SPDX-License-Identifier: GPL-3.0-only

use std::env;
use std::error::Error;
use std::ffi::OsStr;
use std::fmt;
use std::io;
use std::os::fd::{AsFd, OwnedFd, RawFd};
use std::os::unix::net::UnixListener;
use std::process;

use ftlproxy_inherited_fd::{AdoptError, ListenerKind, clone_unix_listener};
use rustix::net::sockopt::{socket_acceptconn, socket_domain, socket_type};
use rustix::net::{AddressFamily, SocketType};

#[cfg(test)]
mod tests;

const FIRST_LISTEN_FD: RawFd = 3;
pub(crate) const VHOST_USER_FD_NAME: &str = "vhost-user";
pub(crate) const DISPLAY_EXPORT_FD_NAME: &str = "display-export";

pub(crate) struct InheritedListeners {
    pub(crate) vhost_user: UnixListener,
    pub(crate) display_export: Option<OwnedFd>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ActivatedFds {
    Named {
        vhost_user: RawFd,
        display_export: Option<RawFd>,
    },
    SingleSocketUnit {
        unit: String,
        fds: Vec<RawFd>,
    },
}

#[derive(Debug)]
pub(crate) enum ListenerError {
    Call(io::Error),
    Family(AddressFamily),
    Type(SocketType),
    NotListening,
    InvalidListenFds(String),
    MissingListenFdNames,
    FdNameCountMismatch { expected: usize, actual: usize },
    UnknownFdName(String),
    DuplicateFdName(&'static str),
    DuplicateSocketType(SocketType),
    MissingVhostUserSocket,
    Adopt { name: String, source: AdoptError },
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
            ListenerError::InvalidListenFds(value) => {
                write!(
                    f,
                    "LISTEN_FDS is not a positive descriptor count: {value:?}"
                )
            }
            ListenerError::MissingListenFdNames => {
                f.write_str("LISTEN_FDS is set without a valid UTF-8 LISTEN_FDNAMES")
            }
            ListenerError::FdNameCountMismatch { expected, actual } => write!(
                f,
                "LISTEN_FDNAMES has {actual} entries, expected {expected} from LISTEN_FDS"
            ),
            ListenerError::UnknownFdName(name) => {
                write!(f, "LISTEN_FDNAMES contains unknown socket name {name:?}")
            }
            ListenerError::DuplicateFdName(name) => {
                write!(f, "LISTEN_FDNAMES names {name:?} more than once")
            }
            ListenerError::DuplicateSocketType(kind) => write!(
                f,
                "the inherited socket unit passed more than one socket of type {}",
                kind.as_raw()
            ),
            ListenerError::MissingVhostUserSocket => {
                f.write_str("the inherited sockets do not include a vhost-user stream listener")
            }
            ListenerError::Adopt { name, .. } => {
                write!(f, "inherited listening socket {name:?} is not usable")
            }
        }
    }
}

impl Error for ListenerError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            ListenerError::Call(error) => Some(error),
            ListenerError::Adopt { source, .. } => Some(source),
            ListenerError::Family(_)
            | ListenerError::Type(_)
            | ListenerError::NotListening
            | ListenerError::InvalidListenFds(_)
            | ListenerError::MissingListenFdNames
            | ListenerError::FdNameCountMismatch { .. }
            | ListenerError::UnknownFdName(_)
            | ListenerError::DuplicateFdName(_)
            | ListenerError::DuplicateSocketType(_)
            | ListenerError::MissingVhostUserSocket => None,
        }
    }
}

pub(crate) fn listeners() -> Result<InheritedListeners, ListenerError> {
    let listen_pid = env::var_os("LISTEN_PID");
    let listen_fds = env::var_os("LISTEN_FDS");
    let listen_fdnames = env::var_os("LISTEN_FDNAMES");
    if let Some(activated) = parse_listen_env(
        process::id(),
        listen_pid.as_deref(),
        listen_fds.as_deref(),
        listen_fdnames.as_deref(),
    )? {
        return adopt_activated(activated);
    }
    let socket = io::stdin()
        .as_fd()
        .try_clone_to_owned()
        .map_err(ListenerError::Call)?;
    Ok(InheritedListeners {
        vhost_user: unix_listener(socket)?,
        display_export: None,
    })
}

fn adopt_activated(activated: ActivatedFds) -> Result<InheritedListeners, ListenerError> {
    match activated {
        ActivatedFds::Named {
            vhost_user,
            display_export,
        } => {
            let vhost_fd =
                clone_unix_listener(vhost_user, ListenerKind::Stream).map_err(|source| {
                    ListenerError::Adopt {
                        name: VHOST_USER_FD_NAME.to_owned(),
                        source,
                    }
                })?;
            let display_export = display_export
                .map(|fd| {
                    clone_unix_listener(fd, ListenerKind::Seqpacket).map_err(|source| {
                        ListenerError::Adopt {
                            name: DISPLAY_EXPORT_FD_NAME.to_owned(),
                            source,
                        }
                    })
                })
                .transpose()?;
            Ok(InheritedListeners {
                vhost_user: UnixListener::from(vhost_fd),
                display_export,
            })
        }
        ActivatedFds::SingleSocketUnit { unit, fds } => adopt_by_socket_type(&unit, &fds),
    }
}

fn adopt_by_socket_type(unit: &str, fds: &[RawFd]) -> Result<InheritedListeners, ListenerError> {
    let mut vhost_user = None;
    let mut display_export = None;
    for &fd in fds {
        match clone_unix_listener(fd, ListenerKind::Stream) {
            Ok(owned) => {
                if vhost_user.replace(UnixListener::from(owned)).is_some() {
                    return Err(ListenerError::DuplicateSocketType(SocketType::STREAM));
                }
            }
            Err(AdoptError::WrongType { actual, .. }) if actual == SocketType::SEQPACKET => {
                let owned = clone_unix_listener(fd, ListenerKind::Seqpacket).map_err(|source| {
                    ListenerError::Adopt {
                        name: unit.to_owned(),
                        source,
                    }
                })?;
                if display_export.replace(owned).is_some() {
                    return Err(ListenerError::DuplicateSocketType(SocketType::SEQPACKET));
                }
            }
            Err(source) => {
                return Err(ListenerError::Adopt {
                    name: unit.to_owned(),
                    source,
                });
            }
        }
    }
    let vhost_user = vhost_user.ok_or(ListenerError::MissingVhostUserSocket)?;
    Ok(InheritedListeners {
        vhost_user,
        display_export,
    })
}

fn is_socket_unit_name(name: &str) -> bool {
    name.strip_suffix(".socket")
        .is_some_and(|stem| !stem.is_empty())
}

fn parse_listen_env(
    current_pid: u32,
    listen_pid: Option<&OsStr>,
    listen_fds: Option<&OsStr>,
    listen_fdnames: Option<&OsStr>,
) -> Result<Option<ActivatedFds>, ListenerError> {
    let Some(raw_fds) = listen_fds else {
        return Ok(None);
    };
    let pid_matches = listen_pid
        .and_then(OsStr::to_str)
        .and_then(|value| value.parse::<u32>().ok())
        == Some(current_pid);
    if !pid_matches {
        return Ok(None);
    }

    let fds_text = raw_fds
        .to_str()
        .ok_or_else(|| ListenerError::InvalidListenFds(raw_fds.to_string_lossy().into_owned()))?;
    let count: usize = fds_text
        .parse()
        .ok()
        .filter(|&count| count > 0)
        .filter(|&count| {
            RawFd::try_from(count)
                .ok()
                .and_then(|n| FIRST_LISTEN_FD.checked_add(n))
                .is_some()
        })
        .ok_or_else(|| ListenerError::InvalidListenFds(fds_text.to_owned()))?;

    let names_text = listen_fdnames
        .and_then(OsStr::to_str)
        .ok_or(ListenerError::MissingListenFdNames)?;
    let names: Vec<&str> = names_text.split(':').collect();
    if names.len() != count {
        return Err(ListenerError::FdNameCountMismatch {
            expected: count,
            actual: names.len(),
        });
    }

    let fds: Vec<RawFd> = (0..count)
        .map(|index| {
            let offset = RawFd::try_from(index)
                .map_err(|_| ListenerError::InvalidListenFds(fds_text.to_owned()))?;
            FIRST_LISTEN_FD
                .checked_add(offset)
                .ok_or_else(|| ListenerError::InvalidListenFds(fds_text.to_owned()))
        })
        .collect::<Result<_, _>>()?;

    if let Some(&first) = names.first()
        && is_socket_unit_name(first)
        && names.iter().all(|&name| name == first)
    {
        return Ok(Some(ActivatedFds::SingleSocketUnit {
            unit: first.to_owned(),
            fds,
        }));
    }

    let mut vhost_user = None;
    let mut display_export = None;
    for (fd, name) in fds.into_iter().zip(names) {
        match name {
            VHOST_USER_FD_NAME => {
                if vhost_user.replace(fd).is_some() {
                    return Err(ListenerError::DuplicateFdName(VHOST_USER_FD_NAME));
                }
            }
            DISPLAY_EXPORT_FD_NAME => {
                if display_export.replace(fd).is_some() {
                    return Err(ListenerError::DuplicateFdName(DISPLAY_EXPORT_FD_NAME));
                }
            }
            other => return Err(ListenerError::UnknownFdName(other.to_owned())),
        }
    }

    let vhost_user = vhost_user.ok_or(ListenerError::MissingVhostUserSocket)?;
    Ok(Some(ActivatedFds::Named {
        vhost_user,
        display_export,
    }))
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
