// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use crate::{PCI_CONFIG_HEADER_LEN, PciConfigHeader};

#[test]
fn a_header_names_its_identity_registers() {
    let mut header = [0; PCI_CONFIG_HEADER_LEN];
    header[..12].copy_from_slice(&[0x34, 0x12, 0xcd, 0xab, 0, 0, 0, 0, 0x05, 0x01, 0x80, 0x03]);
    header[44..48].copy_from_slice(&[0x34, 0x12, 0x00, 0x11]);
    let header = PciConfigHeader(header);
    assert_eq!((header.vendor(), header.device()), (0x1234, 0xabcd));
    assert_eq!((header.revision(), header.class()), (5, 0x03_80_01));
    assert_eq!(
        (header.subsystem_vendor(), header.subsystem()),
        (0x1234, 0x1100)
    );
}

#[test]
fn the_identity_of_a_header_keeps_only_its_identity_registers() {
    let header = PciConfigHeader([0xa5; PCI_CONFIG_HEADER_LEN]);
    let identity = header.identity();
    assert_eq!((identity.vendor(), identity.device()), (0xa5a5, 0xa5a5));
    assert_eq!((identity.revision(), identity.class()), (0xa5, 0x00a5_a5a5));
    assert_eq!(
        (identity.subsystem_vendor(), identity.subsystem()),
        (0xa5a5, 0xa5a5)
    );
    let shown = identity.0.iter().filter(|&&byte| byte != 0).count();
    assert_eq!(
        shown, 12,
        "the ten bytes of the IDs and the revision, and the class code"
    );
}
