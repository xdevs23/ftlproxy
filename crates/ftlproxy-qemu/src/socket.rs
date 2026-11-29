// SPDX-License-Identifier: GPL-3.0-only

use std::fmt;
use std::io;
use std::os::unix::net::SocketAddr;
use std::path::{Path, PathBuf};

use crate::options::{CONFIG_LINE_LIMIT, QemuOption, UnfitConfigValue};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SocketPath(QemuOption);

impl SocketPath {
    /// # Errors
    ///
    /// Fails for an empty path, or one that a config line or a unix socket address cannot hold.
    pub fn new(path: PathBuf) -> Result<SocketPath, SocketPathError> {
        if path.as_os_str().is_empty() {
            return Err(SocketPathError::Empty);
        }
        let option = QemuOption::new("path", path);
        let path = Path::new(option.value());
        if let Err(unfit) = option.config_line() {
            return Err(SocketPathError::Unfit {
                path: path.to_owned(),
                unfit,
            });
        }
        let address = SocketAddr::from_pathname(path).map_err(|error| {
            SocketPathError::TooLongForSocketAddress {
                path: path.to_owned(),
                error,
            }
        });
        address.map(|_address| SocketPath(option))
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        Path::new(self.0.value())
    }

    pub(crate) fn option(&self) -> QemuOption {
        self.0.clone()
    }
}

#[derive(Debug)]
pub enum SocketPathError {
    Empty,
    Unfit {
        path: PathBuf,
        unfit: UnfitConfigValue,
    },
    TooLongForSocketAddress {
        path: PathBuf,
        error: io::Error,
    },
}

impl fmt::Display for SocketPathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SocketPathError::Empty => f.write_str("the socket path is empty: give a socket path"),
            SocketPathError::Unfit {
                path,
                unfit: UnfitConfigValue::NotUnicode,
            } => write!(
                f,
                "the socket path {} is not UTF-8: use a socket path in UTF-8",
                path.display()
            ),
            SocketPathError::Unfit {
                path,
                unfit: UnfitConfigValue::Quote,
            } => write!(
                f,
                "the socket path {} contains '\"', which ends a value in a QEMU config file: \
                 use a socket path without '\"'",
                path.display()
            ),
            SocketPathError::Unfit {
                path,
                unfit: UnfitConfigValue::ControlCharacter,
            } => write!(
                f,
                "the socket path {} contains a control character, which ends a line in a \
                 QEMU config file: use a socket path without control characters",
                path.display().to_string().escape_debug()
            ),
            SocketPathError::Unfit {
                path,
                unfit: UnfitConfigValue::TooLong { line_length },
            } => write!(
                f,
                "the socket path {} makes a line of {line_length} bytes in a QEMU config \
                 file, and QEMU reads at most {CONFIG_LINE_LIMIT}: use a shorter socket path",
                path.display()
            ),
            SocketPathError::TooLongForSocketAddress { path, .. } => write!(
                f,
                "the socket path {} is longer than the address of a unix socket holds: use a \
                 shorter socket path",
                path.display()
            ),
        }
    }
}

impl std::error::Error for SocketPathError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            SocketPathError::TooLongForSocketAddress { error, .. } => Some(error),
            SocketPathError::Empty | SocketPathError::Unfit { .. } => None,
        }
    }
}
