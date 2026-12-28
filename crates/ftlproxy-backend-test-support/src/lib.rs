// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

use ftlproxy_core::character::FileRegistry;
use ftlproxy_core::policy::{HostRewrite, Policy, UseDenied};
use ftlproxy_core::walk::{Feature, Ioctl, Operation, Registry, Visitor};
use ftlproxy_wire::{
    CharacterMinors, DeviceIdentity, DrmVersion, PCI_CONFIG_HEADER_LEN, PciConfigHeader,
};

#[derive(Clone, Copy, Debug)]
pub struct NoIoctls;

impl Registry for NoIoctls {
    fn ioctl<V: Visitor>(&self, _: u32) -> Option<Ioctl<V>> {
        None
    }
}

impl FileRegistry for NoIoctls {}

impl Policy for NoIoctls {
    fn check_use(&self, _: &dyn Feature) -> Result<(), UseDenied> {
        Ok(())
    }

    fn host_rewrite(&self, _: Operation) -> Option<HostRewrite> {
        None
    }
}

#[must_use]
pub fn identity() -> DeviceIdentity<Vec<u8>> {
    DeviceIdentity {
        pci_config: PciConfigHeader([0; PCI_CONFIG_HEADER_LEN]),
        drm: DrmVersion {
            major: 1,
            minor: 1,
            patch: 0,
            name: b"fake".to_vec(),
            date: b"0".to_vec(),
            desc: b"fake".to_vec(),
        },
        character_minors: CharacterMinors::from_minors([]),
    }
}
