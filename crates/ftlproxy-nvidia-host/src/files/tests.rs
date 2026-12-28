// SPDX-License-Identifier: GPL-3.0-only

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use ftlproxy_host_driver::character::CharacterFileUnknown;
use ftlproxy_render_nodes::KernelDevices;
use ftlproxy_wire::Errno;
use tempfile::TempDir;

use ftlproxy_nvidia::RELEASE;

use super::DriverFiles;

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// A device whose number stands in for that of a render node.
const RENDER: &str = "/dev/null";

const PCI_ADDRESS: &str = "0000:01:00.0";

struct Kernel {
    root: TempDir,
}

impl Kernel {
    fn new() -> Kernel {
        Kernel {
            root: tempfile::tempdir().unwrap(),
        }
    }

    fn path(&self, under: &str) -> PathBuf {
        self.root.path().join(under)
    }

    fn release(self, release: &str) -> Kernel {
        write(
            &self.path("sys/module/nvidia/version"),
            &format!("{release}\n"),
        );
        self
    }

    fn render_on_pci(self) -> Kernel {
        let device = fs::metadata(RENDER).unwrap().rdev();
        let uevent = self.with(|files| files.kernel.device_uevent(device));
        write(
            &uevent,
            &format!("DRIVER=nvidia\nPCI_SLOT_NAME={PCI_ADDRESS}\n"),
        );
        self
    }

    fn gpu_information(self, information: &str) -> Kernel {
        let path = format!("proc/driver/nvidia/gpus/{PCI_ADDRESS}/information");
        write(&self.path(&path), information);
        self
    }

    fn with<T>(&self, run: impl FnOnce(&DriverFiles<'_>) -> T) -> T {
        let (sysfs, nodes, procfs) = (self.path("sys"), self.path("dev"), self.path("proc"));
        run(&DriverFiles {
            kernel: KernelDevices {
                sysfs: &sysfs,
                nodes: &nodes,
            },
            procfs: &procfs,
        })
    }

    fn character_file(&self, index: u8) -> Result<PathBuf, CharacterFileUnknown> {
        self.with(|files| files.character_file(index, Path::new(RENDER)))
    }
}

/// The information of a GPU as `nv_procfs_read_gpu_info` in `kernel-open/nvidia/nv-procfs.c`
/// prints it.
fn information(minor: u32) -> String {
    format!(
        "Model: \t\t Test GPU\nBus Location: \t {PCI_ADDRESS}\n\
         Device Minor: \t {minor}\nGPU Excluded:\t No\n"
    )
}

#[test]
fn the_control_file_is_nvidiactl_and_the_file_of_the_gpu_carries_its_minor() {
    let kernel = Kernel::new()
        .release(RELEASE)
        .render_on_pci()
        .gpu_information(&information(2));
    assert_eq!(
        kernel.character_file(0).unwrap(),
        kernel.path("dev/nvidiactl")
    );
    assert_eq!(
        kernel.character_file(1).unwrap(),
        kernel.path("dev/nvidia2")
    );
    assert!(matches!(
        kernel.character_file(2),
        Err(CharacterFileUnknown::NoDevice(2))
    ));
}

#[test]
fn a_driver_of_another_release_has_no_file_that_the_vendor_knows() {
    let kernel = Kernel::new()
        .release("580.95.05")
        .render_on_pci()
        .gpu_information(&information(0));
    for index in [0, 1] {
        let refused = kernel.character_file(index).unwrap_err();
        assert_eq!(refused.errno(), Errno::ENODEV);
        assert!(matches!(
            refused,
            CharacterFileUnknown::OtherRelease { ref running, known, .. }
                if running == "580.95.05" && known == RELEASE
        ));
    }
}

#[test]
fn a_kernel_without_the_driver_has_no_file() {
    let kernel = Kernel::new();
    for index in [0, 1] {
        let unread = kernel.character_file(index).unwrap_err();
        assert!(matches!(
            unread,
            CharacterFileUnknown::Unread { ref path, .. }
                if *path == kernel.path("sys/module/nvidia/version")
        ));
        assert_eq!(unread.errno(), Errno::ENOENT);
    }
}

#[test]
fn the_file_of_a_gpu_whose_information_tells_no_minor_is_untold() {
    let kernel = Kernel::new()
        .release(RELEASE)
        .render_on_pci()
        .gpu_information("Model: \t\t Test GPU\n");
    assert!(matches!(
        kernel.character_file(1),
        Err(CharacterFileUnknown::Untold { .. })
    ));
    assert!(kernel.character_file(0).is_ok());
}

#[test]
fn the_file_of_a_gpu_whose_information_tells_a_minor_that_does_not_parse_is_unparsed() {
    let kernel = Kernel::new()
        .release(RELEASE)
        .render_on_pci()
        .gpu_information("Device Minor: \t two\n");
    assert!(matches!(
        kernel.character_file(1),
        Err(CharacterFileUnknown::Unparsed { .. })
    ));
}

#[test]
fn the_file_of_a_gpu_off_pci_is_untold() {
    let kernel = Kernel::new().release(RELEASE);
    let device = fs::metadata(RENDER).unwrap().rdev();
    let uevent = kernel.with(|files| files.kernel.device_uevent(device));
    write(&uevent, "DRIVER=nvidia\n");
    assert!(matches!(
        kernel.character_file(1),
        Err(CharacterFileUnknown::Untold { ref path }) if *path == uevent
    ));
}
