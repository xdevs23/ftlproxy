// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use ftlproxy_uapi::linux;
use zerocopy::{FromBytes, Immutable, IntoBytes};

/// The length of the PCI configuration header: the standard header, which is the part of the
/// configuration space that sysfs gives an unprivileged reader.
pub const PCI_CONFIG_HEADER_LEN: usize = linux::PCI_STD_HEADER_SIZEOF as usize;

/// The PCI configuration header of a device, in the little-endian layout of the PCI
/// specification.
#[derive(Clone, Copy, Debug, PartialEq, Eq, FromBytes, IntoBytes, Immutable)]
#[repr(transparent)]
pub struct PciConfigHeader(pub [u8; PCI_CONFIG_HEADER_LEN]);

impl PciConfigHeader {
    /// The vendor ID.
    #[must_use]
    pub fn vendor(&self) -> u16 {
        self.u16_at(linux::PCI_VENDOR_ID)
    }

    /// The device ID.
    #[must_use]
    pub fn device(&self) -> u16 {
        self.u16_at(linux::PCI_DEVICE_ID)
    }

    /// The revision ID.
    #[must_use]
    pub fn revision(&self) -> u8 {
        self.0[linux::PCI_REVISION_ID as usize]
    }

    /// The class code: base class, subclass and programming interface, from the highest byte
    /// down.
    #[must_use]
    pub fn class(&self) -> u32 {
        let at = linux::PCI_CLASS_PROG as usize;
        u32::from_le_bytes([self.0[at], self.0[at + 1], self.0[at + 2], 0])
    }

    /// The subsystem vendor ID.
    #[must_use]
    pub fn subsystem_vendor(&self) -> u16 {
        self.u16_at(linux::PCI_SUBSYSTEM_VENDOR_ID)
    }

    /// The subsystem ID.
    #[must_use]
    pub fn subsystem(&self) -> u16 {
        self.u16_at(linux::PCI_SUBSYSTEM_ID)
    }

    /// The header with the identity of this one and nothing else: its vendor and device ID,
    /// revision, class code, subsystem vendor and subsystem ID, and every other byte 0.
    #[must_use]
    pub fn identity(&self) -> PciConfigHeader {
        let mut identity = PciConfigHeader([0; PCI_CONFIG_HEADER_LEN]);
        identity.set_u16_at(linux::PCI_VENDOR_ID, self.vendor());
        identity.set_u16_at(linux::PCI_DEVICE_ID, self.device());
        identity.0[linux::PCI_REVISION_ID as usize] = self.revision();
        let class = linux::PCI_CLASS_PROG as usize;
        identity.0[class..class + 3].copy_from_slice(&self.class().to_le_bytes()[..3]);
        identity.set_u16_at(linux::PCI_SUBSYSTEM_VENDOR_ID, self.subsystem_vendor());
        identity.set_u16_at(linux::PCI_SUBSYSTEM_ID, self.subsystem());
        identity
    }

    fn u16_at(&self, offset: u32) -> u16 {
        let at = offset as usize;
        u16::from_le_bytes([self.0[at], self.0[at + 1]])
    }

    fn set_u16_at(&mut self, offset: u32, value: u16) {
        let at = offset as usize;
        self.0[at..at + 2].copy_from_slice(&value.to_le_bytes());
    }
}

#[cfg(test)]
mod tests;
