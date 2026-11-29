// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::fs;
use std::io;
use std::num::ParseIntError;
use std::path::Path;

// max_mem_regions is a ushort of 64 by default; vhost_set_memory fails a larger table with E2BIG,
// and QEMU 11.1.2 only logs that failure (Linux 7.2.9, drivers/vhost/vhost.c,
// <https://git.kernel.org/pub/scm/linux/kernel/git/stable/linux.git/tree/drivers/vhost/vhost.c?h=v7.2.9#n37>
// and #n2003, read 2026-11-23).
const MAX_MEM_REGIONS: &str = "/sys/module/vhost/parameters/max_mem_regions";

pub trait KernelVhost: Send + Sync {
    /// # Errors
    ///
    /// Fails when the limit cannot be read.
    fn max_mem_regions(&self) -> Result<Option<u16>, MaxMemRegionsError>;
}

pub struct HostKernelVhost;

#[derive(Debug)]
pub enum MaxMemRegionsError {
    Read(io::Error),
    Parse(ParseIntError),
}

impl KernelVhost for HostKernelVhost {
    fn max_mem_regions(&self) -> Result<Option<u16>, MaxMemRegionsError> {
        read_max_mem_regions(Path::new(MAX_MEM_REGIONS))
    }
}

impl fmt::Display for MaxMemRegionsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MaxMemRegionsError::Read(_) => write!(f, "{MAX_MEM_REGIONS} cannot be read"),
            MaxMemRegionsError::Parse(_) => write!(f, "{MAX_MEM_REGIONS} is no number of regions"),
        }
    }
}

impl Error for MaxMemRegionsError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            MaxMemRegionsError::Read(error) => Some(error),
            MaxMemRegionsError::Parse(error) => Some(error),
        }
    }
}

fn read_max_mem_regions(path: &Path) -> Result<Option<u16>, MaxMemRegionsError> {
    match fs::read_to_string(path) {
        Ok(text) => text
            .trim_end()
            .parse()
            .map(Some)
            .map_err(MaxMemRegionsError::Parse),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(MaxMemRegionsError::Read(error)),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::{MaxMemRegionsError, read_max_mem_regions};

    #[test]
    fn a_kernel_without_the_vhost_module_has_no_limit() {
        let dir = tempfile::tempdir().unwrap();
        let read = read_max_mem_regions(&dir.path().join("max_mem_regions"));
        assert!(matches!(read, Ok(None)), "{read:?}");
    }

    #[test]
    fn the_parameter_gives_the_regions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("max_mem_regions");
        fs::write(&path, "64\n").unwrap();
        let read = read_max_mem_regions(&path);
        assert!(matches!(read, Ok(Some(64))), "{read:?}");
    }

    #[test]
    fn a_parameter_that_is_no_ushort_fails() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("max_mem_regions");
        for text in ["x\n", "65536\n"] {
            fs::write(&path, text).unwrap();
            let read = read_max_mem_regions(&path);
            assert!(
                matches!(read, Err(MaxMemRegionsError::Parse(_))),
                "{read:?}"
            );
        }
    }

    #[test]
    fn a_parameter_that_cannot_be_read_fails() {
        let dir = tempfile::tempdir().unwrap();
        let read = read_max_mem_regions(dir.path());
        assert!(matches!(read, Err(MaxMemRegionsError::Read(_))), "{read:?}");
    }
}
