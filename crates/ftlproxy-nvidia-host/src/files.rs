// SPDX-License-Identifier: GPL-3.0-only

//! The host files of the character devices of nvidia-open for the GPU of a render node. The
//! kernel names the release of the driver in `/sys/module/nvidia/version` and the minor of the
//! device file of a GPU in the `Device Minor` line of `/proc/driver/nvidia/gpus/<PCI address>/
//! information` (`nv_procfs_read_gpu_info` in `kernel-open/nvidia/nv-procfs.c`), which no other
//! file tells.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use ftlproxy_core::character::{CharacterDevices, Minor};
use ftlproxy_host_driver::character::CharacterFileUnknown;
use ftlproxy_nvidia::{Nvidia, RELEASE};
use ftlproxy_render_nodes::KernelDevices;

const DEVICE_MINOR_LINE_START: &str = "Device Minor:";

/// Where the kernel describes the devices and the driver.
pub(crate) struct DriverFiles<'a> {
    kernel: KernelDevices<'a>,
    procfs: &'a Path,
}

impl DriverFiles<'_> {
    pub(crate) fn running() -> DriverFiles<'static> {
        DriverFiles {
            kernel: KernelDevices::running(),
            procfs: Path::new("/proc"),
        }
    }

    /// The host file of the character device `index` for the GPU of the render node `render`.
    pub(crate) fn character_file(
        &self,
        index: u8,
        render: &Path,
    ) -> Result<PathBuf, CharacterFileUnknown> {
        let node = (Nvidia::CHARACTER_DEVICES.get(usize::from(index)))
            .ok_or(CharacterFileUnknown::NoDevice(index))?
            .node;
        self.check_release()?;
        let mut name = OsString::from(OsStr::from_bytes(node.name.to_bytes()));
        match node.minor {
            Minor::Fixed(_) => {}
            Minor::OfHostFile => name.push(self.gpu_minor(render)?.to_string()),
        }
        Ok(self.kernel.nodes.join(name))
    }

    pub(crate) fn check_release(&self) -> Result<(), CharacterFileUnknown> {
        let path = self.kernel.sysfs.join("module/nvidia/version");
        let running = fs::read(&path).map_err(|source| CharacterFileUnknown::Unread {
            path: path.clone(),
            source,
        })?;
        let running = running.trim_ascii_end();
        if running == RELEASE.as_bytes() {
            return Ok(());
        }
        Err(CharacterFileUnknown::OtherRelease {
            path,
            running: String::from_utf8_lossy(running).into_owned(),
            known: RELEASE,
        })
    }

    fn gpu_minor(&self, render: &Path) -> Result<u32, CharacterFileUnknown> {
        let unread = |path: &Path| {
            let path = path.to_owned();
            move |source| CharacterFileUnknown::Unread { path, source }
        };
        let device = fs::metadata(render).map_err(unread(render))?.rdev();
        let uevent = self.kernel.device_uevent(device);
        let pci_address = (self.kernel.pci_address(device).map_err(unread(&uevent))?)
            .ok_or(CharacterFileUnknown::Untold { path: uevent })?;
        let information = (self.procfs.join("driver/nvidia/gpus"))
            .join(pci_address)
            .join("information");
        let text = fs::read_to_string(&information).map_err(unread(&information))?;
        let Some(minor) =
            (text.lines()).find_map(|line| line.strip_prefix(DEVICE_MINOR_LINE_START))
        else {
            return Err(CharacterFileUnknown::Untold { path: information });
        };
        (minor.trim_ascii().parse()).map_err(|source| CharacterFileUnknown::Unparsed {
            path: information,
            source,
        })
    }
}

#[cfg(test)]
mod tests;
