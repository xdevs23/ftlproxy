// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use ftlproxy_qemu::{SocketPath, SocketPathError, TransportDevice};

// systemd removes only the socket file once it stops (`RemoveOnStop=` in systemd.socket(5) of
// systemd v262, checked on 2026-11-24), so the sockets lie in /run itself, not in a directory:
// <https://www.freedesktop.org/software/systemd/man/262/systemd.socket.html#RemoveOnStop=>
const SOCKET_PATH_START: &str = "/run/ftlproxy-";

#[derive(Clone, Debug)]
pub(crate) struct VmName {
    name: String,
    socket: SocketPath,
}

impl VmName {
    pub(crate) fn socket(&self) -> &SocketPath {
        &self.socket
    }

    pub(crate) fn display_socket(&self) -> Result<SocketPath, SocketPathError> {
        SocketPath::new(PathBuf::from(format!(
            "{SOCKET_PATH_START}{}.display.sock",
            self.name
        )))
    }

    pub(crate) fn transport_device(&self) -> TransportDevice {
        TransportDevice {
            socket: self.socket.clone(),
        }
    }
}

impl fmt::Display for VmName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name)
    }
}

impl FromStr for VmName {
    type Err = VmNameError;

    fn from_str(name: &str) -> Result<VmName, VmNameError> {
        let allowed = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
        if name.is_empty() || !name.chars().all(allowed) {
            return Err(VmNameError::Characters);
        }
        let socket = SocketPath::new(PathBuf::from(format!("{SOCKET_PATH_START}{name}.sock")))
            .map_err(VmNameError::SocketPath)?;
        Ok(VmName {
            name: name.to_owned(),
            socket,
        })
    }
}

#[derive(Debug)]
pub(crate) enum VmNameError {
    Characters,
    SocketPath(SocketPathError),
}

impl fmt::Display for VmNameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VmNameError::Characters => {
                f.write_str("a VM name is one or more letters, digits, '_' and '-'")
            }
            VmNameError::SocketPath(_) => f.write_str(
                "the VM name gives its socket a path longer than the address of a unix socket \
                 holds: use a shorter VM name",
            ),
        }
    }
}

impl Error for VmNameError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            VmNameError::Characters => None,
            VmNameError::SocketPath(error) => Some(error),
        }
    }
}
