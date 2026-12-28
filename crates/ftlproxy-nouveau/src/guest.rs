// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The implementation of [`Driver`] for [`Nouveau`]. The guest forwards every nouveau ioctl of the
//! registry and handles none itself. A caller finds the mmap offset of an object in the reply of
//! `GEM_NEW` or `GEM_INFO`, and nouveau has no ioctl that maps memory of the caller.

use core::convert::Infallible;

use ftlproxy_core::driver::{Create, Driver, DriverState, GuestServices, Rewrite};
use ftlproxy_core::walk::{Operation, Registry};
use ftlproxy_uapi::drm::DRM_IOCTL_GEM_CLOSE;
use ftlproxy_uapi::ioc_nr;
use ftlproxy_uapi_nouveau::NOUVEAU_COMMANDS;
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::ObjectId;

use crate::Nouveau;

impl Driver for Nouveau {
    fn commands(&self) -> &'static [Option<ftlproxy_uapi::Ioctl>] {
        &NOUVEAU_COMMANDS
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

    /// Fails with `EOPNOTSUPP`: no walk of nouveau maps memory of the caller, so the guest never
    /// needs an object for it.
    fn create_memory_object(
        &self,
        _: u64,
        _: &mut DriverState,
        _: &mut Create<'_>,
    ) -> Result<ObjectId, Errno> {
        Err(Errno::EOPNOTSUPP)
    }
}
