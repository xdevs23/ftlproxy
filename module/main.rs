// SPDX-License-Identifier: GPL-2.0-only

//! The ftlproxy module, which presents a GPU of the host in a virtual machine.

use ftlproxy_driver::{device, function};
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

struct FtlProxy {
    _transport: device::Driver,
}

impl kernel::Module for FtlProxy {
    fn init(module: &'static ThisModule) -> Result<Self> {
        Ok(FtlProxy {
            _transport: device::Driver::register(module)?,
        })
    }
}
