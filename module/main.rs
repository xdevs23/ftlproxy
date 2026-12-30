// SPDX-License-Identifier: GPL-2.0-only

//! The ftlproxy module, which presents a GPU of the host in a virtual machine.

use ftlproxy_driver::{device, display_device, function};
use kernel::fs::File;
use kernel::miscdevice::{MiscDevice, MiscDeviceOptions, MiscDeviceRegistration};
use kernel::prelude::*;

module! {
    type: FtlProxy,
    name: "ftlproxy",
    authors: ["The ftlproxy contributors"],
    description: "Presents a GPU of the host in a virtual machine",
    license: "GPL",
}

const _: () = assert!(same_bytes(
    __LOG_PREFIX,
    function::DRIVER_NAME.to_bytes_with_nul()
));

const fn same_bytes(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut index = 0;
    while index < a.len() {
        if a[index] != b[index] {
            return false;
        }
        index += 1;
    }
    true
}

// modpost reads the device table by the form of this name,
// __mod_device_table__*__kmod_<modname>__<type>__<name> (`handle_moddevtable` in
// scripts/mod/file2alias.c of Linux 7.3.5, checked on 2026-11-28).
#[used]
#[export_name = "__mod_device_table__ftlproxy__kmod_ftlproxy__virtio__device_ids"]
static DEVICE_TABLE: device::VirtioDeviceTable = device::IDS;

struct DisplayDevice;

#[cfg(ftlproxy_linux_7_4)]
#[vtable]
impl MiscDevice for DisplayDevice {
    type File = Pin<KBox<display_device::DisplayFile>>;

    fn open(_file: &File, _misc: &MiscDeviceRegistration<Self>) -> Result<Self::File> {
        display_device::DisplayFile::open()
    }

    fn ioctl(
        me: Pin<&display_device::DisplayFile>,
        _file: &File,
        cmd: u32,
        arg: usize,
    ) -> Result<isize> {
        me.ioctl(cmd, arg)
    }
}

#[cfg(not(ftlproxy_linux_7_4))]
#[vtable]
impl MiscDevice for DisplayDevice {
    type Ptr = Pin<KBox<display_device::DisplayFile>>;

    fn open(_file: &File, _misc: &MiscDeviceRegistration<Self>) -> Result<Self::Ptr> {
        display_device::DisplayFile::open()
    }

    fn ioctl(
        me: Pin<&display_device::DisplayFile>,
        _file: &File,
        cmd: u32,
        arg: usize,
    ) -> Result<isize> {
        me.ioctl(cmd, arg)
    }
}

#[cfg(ftlproxy_linux_7_4)]
fn register_display_device() -> Result<Pin<KBox<MiscDeviceRegistration<DisplayDevice>>>> {
    // SAFETY: `FtlProxy` owns the returned registration and drops it on module unload, never
    // preventing its `Drop` implementation from running.
    let registration = unsafe {
        MiscDeviceRegistration::register(
            MiscDeviceOptions {
                name: display_device::DEVICE_NAME,
            },
            Ok(DisplayDevice),
        )
    };
    KBox::pin_init(registration, GFP_KERNEL)
}

#[cfg(not(ftlproxy_linux_7_4))]
fn register_display_device() -> Result<Pin<KBox<MiscDeviceRegistration<DisplayDevice>>>> {
    KBox::pin_init(
        MiscDeviceRegistration::register(MiscDeviceOptions {
            name: display_device::DEVICE_NAME,
        }),
        GFP_KERNEL,
    )
}

struct FtlProxy {
    _display: Pin<KBox<MiscDeviceRegistration<DisplayDevice>>>,
    _transport: device::Driver,
}

impl kernel::Module for FtlProxy {
    fn init(module: &'static ThisModule) -> Result<Self> {
        let transport = device::Driver::register(module)?;
        let display = register_display_device()?;
        Ok(FtlProxy {
            _display: display,
            _transport: transport,
        })
    }
}
