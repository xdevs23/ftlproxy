// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

extern crate std;

use core::convert::Infallible;
use std::collections::HashSet;

use ftlproxy_core::driver::Driver;
use ftlproxy_core::walk::Registry;
use ftlproxy_uapi::drm::{DRM_COMMAND_BASE, DRM_COMMAND_END};
use ftlproxy_uapi::ioc_size;

use crate::Vendor;

#[test]
fn no_two_vendors_have_the_same_drm_name() {
    let mut names = HashSet::new();
    for vendor in Vendor::listed() {
        let name = vendor.drm_name();
        assert!(names.insert(name), "two vendors have the DRM name {name:?}");
    }
}

#[test]
fn every_vendor_is_chosen_by_its_drm_name() {
    for vendor in Vendor::listed() {
        let chosen = Vendor::from_drm_name(vendor.drm_name().as_bytes());
        assert_eq!(
            chosen.map(|chosen| chosen.drm_name()),
            Some(vendor.drm_name())
        );
    }
}

#[test]
fn the_table_of_a_vendor_is_indexed_from_the_command_base() {
    for vendor in Vendor::listed() {
        ftlproxy_uapi::assert_indexed_table(vendor.commands());
    }
}

#[test]
fn the_table_of_a_vendor_fits_the_range_of_driver_ioctls() {
    let range = usize::try_from(DRM_COMMAND_END - DRM_COMMAND_BASE).unwrap();
    for vendor in Vendor::listed() {
        let len = vendor.commands().len();
        assert!(
            len <= range,
            "the table of {:?} has {len} ioctls for a range of {range}",
            vendor.drm_name()
        );
    }
}

#[test]
fn every_forwarded_ioctl_is_registered_with_the_command_listed_for_the_vendor() {
    for vendor in Vendor::listed() {
        let forwarded = vendor.commands().iter().flatten();
        for listed in forwarded.filter(|listed| vendor.forwards(listed.nr)) {
            let registered = vendor.ioctl::<Infallible>(listed.nr);
            assert_eq!(
                registered.map(|registered| registered.command(ioc_size(listed.cmd))),
                Some(Ok(listed.cmd)),
                "{:?} of {:?}",
                listed.name,
                vendor.drm_name()
            );
        }
    }
}
