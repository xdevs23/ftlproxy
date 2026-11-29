// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

mod shares;

use std::error::Error;
use std::fmt;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};

pub use shares::{GuestShares, Share};

pub const PLAN: &str = "plan.toml";

pub const MODULE: &str = "module.ko";

pub const KERNEL_LOG: &str = "dmesg";

pub static SHARES: GuestShares = include!(concat!(env!("OUT_DIR"), "/shares.rs"));

impl GuestShares {
    #[must_use]
    pub fn plan(&self) -> PathBuf {
        Path::new(self.input.mount_point).join(PLAN)
    }

    #[must_use]
    pub fn module(&self) -> PathBuf {
        Path::new(self.input.mount_point).join(MODULE)
    }

    /// # Errors
    ///
    /// Fails when the file cannot be created, or `dmesg` cannot start or ends with a failure.
    pub fn write_kernel_log(&self, dmesg: &Path) -> Result<(), KernelLogUnwritten> {
        let path = Path::new(self.output.mount_point).join(KERNEL_LOG);
        let log = File::create(&path).map_err(|source| KernelLogUnwritten::Create {
            path: path.clone(),
            source,
        })?;
        let status = Command::new(dmesg).stdout(log).status().map_err(|source| {
            KernelLogUnwritten::Start {
                program: dmesg.to_owned(),
                source,
            }
        })?;
        if status.success() {
            Ok(())
        } else {
            Err(KernelLogUnwritten::Failed {
                program: dmesg.to_owned(),
                status,
            })
        }
    }
}

#[derive(Debug)]
pub enum KernelLogUnwritten {
    Create {
        path: PathBuf,
        source: io::Error,
    },
    Start {
        program: PathBuf,
        source: io::Error,
    },
    Failed {
        program: PathBuf,
        status: ExitStatus,
    },
}

impl fmt::Display for KernelLogUnwritten {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            KernelLogUnwritten::Create { path, .. } => {
                write!(f, "cannot create the kernel log {}", path.display())
            }
            KernelLogUnwritten::Start { program, .. } => {
                write!(f, "cannot start {} for the kernel log", program.display())
            }
            KernelLogUnwritten::Failed { program, status } => write!(
                f,
                "{} ended with {status}, so the kernel log may be incomplete",
                program.display()
            ),
        }
    }
}

impl Error for KernelLogUnwritten {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            KernelLogUnwritten::Create { source, .. }
            | KernelLogUnwritten::Start { source, .. } => Some(source),
            KernelLogUnwritten::Failed { .. } => None,
        }
    }
}
