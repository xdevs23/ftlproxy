// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::io;
use std::num::ParseIntError;
use std::path::PathBuf;

use ftlproxy_wire::Errno;

use crate::wire_errno_from_io;

/// Why the host file of a character device of a vendor is unknown.
#[derive(Debug)]
pub enum CharacterFileUnknown {
    /// The vendor has no character device at this index.
    NoDevice(u8),
    /// The file from which the vendor reads which host file belongs to the GPU cannot be read.
    Unread {
        /// The file.
        path: PathBuf,
        /// Why it cannot be read.
        source: io::Error,
    },
    /// The file from which the vendor reads which host file belongs to the GPU does not tell it.
    Untold {
        /// The file.
        path: PathBuf,
    },
    /// The file from which the vendor reads which host file belongs to the GPU tells it in a form
    /// that does not parse.
    Unparsed {
        /// The file.
        path: PathBuf,
        /// Why the form does not parse.
        source: ParseIntError,
    },
    /// The driver of the host is of a release other than the one whose calls the vendor knows.
    OtherRelease {
        /// The file that names the release of the driver.
        path: PathBuf,
        /// The release of the driver.
        running: String,
        /// The release whose calls the vendor knows.
        known: &'static str,
    },
}

impl fmt::Display for CharacterFileUnknown {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoDevice(index) => write!(f, "the vendor has no character device {index}"),
            Self::Unread { path, .. } => write!(f, "cannot read {}", path.display()),
            Self::Untold { path } => write!(
                f,
                "{} does not tell which device file belongs to the GPU",
                path.display()
            ),
            Self::Unparsed { path, .. } => write!(
                f,
                "{} tells which device file belongs to the GPU in a form that does not parse",
                path.display()
            ),
            Self::OtherRelease {
                path,
                running,
                known,
            } => write!(
                f,
                "the driver runs release {running:?} ({}), and this build knows the calls of \
                 release {known:?} alone",
                path.display()
            ),
        }
    }
}

impl Error for CharacterFileUnknown {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Unread { source, .. } => Some(source),
            Self::Unparsed { source, .. } => Some(source),
            Self::NoDevice(_) | Self::Untold { .. } | Self::OtherRelease { .. } => None,
        }
    }
}

impl CharacterFileUnknown {
    /// The error number of a session that cannot open the file: the error of reading the file
    /// that tells it, or `ENODEV`.
    #[must_use]
    pub fn errno(&self) -> Errno {
        match self {
            Self::Unread { source, .. } => wire_errno_from_io(source),
            Self::NoDevice(_)
            | Self::Untold { .. }
            | Self::Unparsed { .. }
            | Self::OtherRelease { .. } => Errno::ENODEV,
        }
    }

    /// What the person who runs the host does about the error.
    #[must_use]
    pub fn next_step(&self) -> &'static str {
        match self {
            Self::NoDevice(_)
            | Self::Unread { .. }
            | Self::Untold { .. }
            | Self::Unparsed { .. } => {
                "check that the kernel driver of the GPU is loaded with its device files"
            }
            Self::OtherRelease { .. } => {
                "run ftlproxy built against the release of the driver that the host runs"
            }
        }
    }
}
