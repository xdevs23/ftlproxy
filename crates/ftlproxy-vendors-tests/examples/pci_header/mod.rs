// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_uapi::linux::{
    PCI_CLASS_PROG, PCI_DEVICE_ID, PCI_SUBSYSTEM_ID, PCI_SUBSYSTEM_VENDOR_ID, PCI_VENDOR_ID,
};
use ftlproxy_wire::PciConfigHeader;

pub(crate) const VGA_CONTROLLER: u32 = 0x03_00_00;

pub(crate) struct PciIds {
    pub(crate) vendor: u16,
    pub(crate) device: u16,
    pub(crate) subsystem_vendor: u16,
    pub(crate) subsystem: u16,
}

/// The configuration header of a VGA controller with `ids`, zero elsewhere.
pub(crate) fn vga_controller(ids: &PciIds) -> PciConfigHeader {
    let mut header = PciConfigHeader([0; _]);
    let mut put = |offset: u32, bytes: &[u8]| {
        let at = usize::try_from(offset).unwrap();
        header.0[at..at + bytes.len()].copy_from_slice(bytes);
    };
    put(PCI_VENDOR_ID, &ids.vendor.to_le_bytes());
    put(PCI_DEVICE_ID, &ids.device.to_le_bytes());
    put(PCI_CLASS_PROG, &VGA_CONTROLLER.to_le_bytes()[..3]);
    put(PCI_SUBSYSTEM_VENDOR_ID, &ids.subsystem_vendor.to_le_bytes());
    put(PCI_SUBSYSTEM_ID, &ids.subsystem.to_le_bytes());
    header
}
