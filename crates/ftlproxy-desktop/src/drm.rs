// SPDX-License-Identifier: GPL-3.0-only

use std::path::{Path, PathBuf};
use std::{error, fmt, fs, io};

use ftlproxy_compute::pci;
use rustix::fs::{Dev, major, minor, stat};
use serde::Serialize;

pub(crate) const SYSFS: &str = "/sys";

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct DrmDevice {
    pub pci_address: String,
    pub vendor_id: u16,
    pub device_id: u16,
}

impl DrmDevice {
    pub(crate) fn of_node(sysfs: &Path, node: &Path) -> Result<DrmDevice, DrmError> {
        let status = stat(node).map_err(|error| DrmError::Stat {
            path: node.to_owned(),
            source: error.into(),
        })?;
        DrmDevice::of(sysfs, status.st_rdev)
    }

    pub(crate) fn of(sysfs: &Path, dev: Dev) -> Result<DrmDevice, DrmError> {
        let link = sysfs.join(format!("dev/char/{}:{}/device", major(dev), minor(dev)));
        let function = fs::canonicalize(&link).map_err(|source| DrmError::Function {
            path: link.clone(),
            source,
        })?;
        let pci_address = (function.file_name())
            .and_then(|name| name.to_str())
            .ok_or_else(|| DrmError::Address {
                path: function.clone(),
            })?
            .to_owned();
        Ok(DrmDevice {
            pci_address,
            vendor_id: read_id(&function.join("vendor"))?,
            device_id: read_id(&function.join("device"))?,
        })
    }
}

fn read_id(path: &Path) -> Result<u16, DrmError> {
    pci::read_id(path).map_err(|source| DrmError::ReadId {
        path: path.to_owned(),
        source,
    })
}

#[derive(Debug)]
pub(crate) enum DrmError {
    Stat { path: PathBuf, source: io::Error },
    Function { path: PathBuf, source: io::Error },
    Address { path: PathBuf },
    ReadId { path: PathBuf, source: io::Error },
}

impl fmt::Display for DrmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DrmError::Stat { path, source } => write!(f, "stat {}: {source}", path.display()),
            DrmError::Function { path, source } => {
                write!(f, "resolve {}: {source}", path.display())
            }
            DrmError::Address { path } => {
                write!(f, "{} ends in a name that is not UTF-8", path.display())
            }
            DrmError::ReadId { path, source } => write!(f, "read {}: {source}", path.display()),
        }
    }
}

impl error::Error for DrmError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            DrmError::Stat { source, .. }
            | DrmError::Function { source, .. }
            | DrmError::ReadId { source, .. } => Some(source),
            DrmError::Address { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use rustix::fs::makedev;

    use super::*;

    #[test]
    fn a_device_number_leads_to_its_pci_function() {
        let sysfs = tempfile::tempdir().unwrap();
        let function = sysfs.path().join("devices/pci0000:00/0000:03:00.0");
        let node = function.join("drm/renderD128");
        fs::create_dir_all(&node).unwrap();
        fs::create_dir_all(sysfs.path().join("dev/char")).unwrap();
        symlink("../..", node.join("device")).unwrap();
        symlink(&node, sysfs.path().join("dev/char/226:128")).unwrap();
        fs::write(function.join("vendor"), "0x1234\n").unwrap();
        fs::write(function.join("device"), "0xabcd\n").unwrap();
        assert_eq!(
            DrmDevice::of(sysfs.path(), makedev(226, 128)).unwrap(),
            DrmDevice {
                pci_address: "0000:03:00.0".into(),
                vendor_id: 0x1234,
                device_id: 0xabcd,
            }
        );
        fs::write(function.join("device"), "abcd\n").unwrap();
        assert!(matches!(
            DrmDevice::of(sysfs.path(), makedev(226, 128)),
            Err(DrmError::ReadId { .. })
        ));
    }
}
