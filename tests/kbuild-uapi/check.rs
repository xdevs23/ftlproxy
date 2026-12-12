// SPDX-License-Identifier: GPL-2.0-only

//! Links the uAPI crates into a module, which proves that they compile under kbuild.

use ftlproxy_uapi_xe::{arg, XE_IOCTLS};
use kernel::prelude::*;
use zerocopy::{FromZeros, IntoBytes};

module! {
    type: UapiCheck,
    name: "ftlproxy_uapi_check",
    authors: ["The ftlproxy contributors"],
    description: "Links the uAPI crates into a module",
    license: "GPL",
}

struct UapiCheck;

impl kernel::Module for UapiCheck {
    fn init(_module: &'static ThisModule) -> Result<Self> {
        let query = arg::DrmIoctlXeDeviceQuery::new_zeroed();
        pr_info!(
            "{} xe ioctls, device query argument of {} bytes\n",
            XE_IOCTLS.iter().flatten().count(),
            query.as_bytes().len()
        );
        for ioctl in XE_IOCTLS.iter().flatten() {
            pr_info!("{:#04x} {:#010x} {:?}\n", ioctl.nr, ioctl.cmd, ioctl.name);
        }
        Ok(UapiCheck)
    }
}
