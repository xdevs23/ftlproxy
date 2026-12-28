// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The implementations of [`Driver`] for [`Nvidia`] and [`ResourceManager`]. The guest forwards
//! the ioctls of both registries, and no walk maps memory of the caller.

use core::convert::Infallible;

use ftlproxy_core::driver::{Create, Driver, DriverState, GuestServices, Rewrite};
use ftlproxy_core::walk::{Operation, Registry};
use ftlproxy_uapi::drm::DRM_IOCTL_GEM_CLOSE;
use ftlproxy_uapi::ioc_nr;
use ftlproxy_uapi_nvidia::NVIDIA_IOCTLS;
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::ObjectId;

use crate::{Nvidia, ResourceManager};

impl Driver for Nvidia {
    fn commands(&self) -> &'static [Option<ftlproxy_uapi::Ioctl>] {
        &NVIDIA_IOCTLS
    }

    fn forwards(&self, nr: u32) -> bool {
        nr != ioc_nr(DRM_IOCTL_GEM_CLOSE) && self.ioctl::<Infallible>(nr).is_some()
    }

    fn local(&self, _: u32, _: &mut [u8], _: &mut dyn GuestServices) -> Option<Result<(), Errno>> {
        None
    }

    fn rewrite(&self, _: Operation) -> Option<&'static Rewrite> {
        None
    }

    /// Fails with `EOPNOTSUPP`: no walk maps memory of the caller.
    fn create_memory_object(
        &self,
        _: u64,
        _: &mut DriverState,
        _: &mut Create<'_>,
    ) -> Result<ObjectId, Errno> {
        Err(Errno::EOPNOTSUPP)
    }
}

impl Driver for ResourceManager {
    /// None: the escapes are ioctls of a character device, which has no DRM ioctl table.
    fn commands(&self) -> &'static [Option<ftlproxy_uapi::Ioctl>] {
        &[]
    }

    fn forwards(&self, nr: u32) -> bool {
        self.ioctl::<Infallible>(nr).is_some()
    }

    fn local(&self, _: u32, _: &mut [u8], _: &mut dyn GuestServices) -> Option<Result<(), Errno>> {
        None
    }

    fn rewrite(&self, _: Operation) -> Option<&'static Rewrite> {
        None
    }

    /// Fails with `EOPNOTSUPP`: no walk maps memory of the caller.
    fn create_memory_object(
        &self,
        _: u64,
        _: &mut DriverState,
        _: &mut Create<'_>,
    ) -> Result<ObjectId, Errno> {
        Err(Errno::EOPNOTSUPP)
    }
}
