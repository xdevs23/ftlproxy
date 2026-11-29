// SPDX-License-Identifier: GPL-3.0-only

use std::fs;
use std::path::Path;

use ftlproxy_compute::pci;
use serde::Serialize;

use crate::error::GlTestError;

const DRM_CLASS: &str = "/sys/class/drm";

#[derive(Serialize)]
pub struct Function {
    pub(crate) pci_address: String,
    pub(crate) vendor_id: u16,
    pub(crate) device_id: u16,
}

/// # Errors
///
/// Fails when sysfs shows no PCI function for the node.
pub fn of_render_node(node: &Path) -> Result<Function, GlTestError> {
    function_in(Path::new(DRM_CLASS), node)
}

fn function_in(class: &Path, node: &Path) -> Result<Function, GlTestError> {
    let link = class
        .join(node.file_name().unwrap_or_default())
        .join("device");
    let device =
        fs::canonicalize(&link).map_err(|source| GlTestError::Sysfs { path: link, source })?;
    Ok(Function {
        pci_address: (device.file_name().unwrap_or(device.as_os_str()))
            .to_string_lossy()
            .into_owned(),
        vendor_id: read_id(&device.join("vendor"))?,
        device_id: read_id(&device.join("device"))?,
    })
}

fn read_id(path: &Path) -> Result<u16, GlTestError> {
    pci::read_id(path).map_err(|source| GlTestError::Sysfs {
        path: path.to_owned(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    #[test]
    fn a_render_node_shows_the_pci_function_of_its_device() {
        let sysfs = tempfile::tempdir().unwrap();
        let function = sysfs.path().join("devices/pci0000:00/0000:03:00.0");
        fs::create_dir_all(&function).unwrap();
        fs::write(function.join("vendor"), "0x1234\n").unwrap();
        fs::write(function.join("device"), "0xabcd\n").unwrap();
        let class = sysfs.path().join("class/drm");
        fs::create_dir_all(class.join("renderD128")).unwrap();
        symlink(&function, class.join("renderD128/device")).unwrap();

        let found = function_in(&class, Path::new("/dev/dri/renderD128")).unwrap();
        assert_eq!(found.pci_address, "0000:03:00.0");
        assert_eq!((found.vendor_id, found.device_id), (0x1234, 0xabcd));
        assert!(function_in(&class, Path::new("/dev/dri/renderD129")).is_err());
    }
}
