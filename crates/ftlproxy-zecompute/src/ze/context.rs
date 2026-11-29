// SPDX-License-Identifier: GPL-3.0-only

use std::ptr;
use std::rc::Rc;

use ftlproxy_levelzero::ze::{self, LevelZero};

use super::device::Device;
use super::{Structure, ZeError, check, destroyed};

impl Device {
    pub(crate) fn context(&self) -> Result<Context, ZeError> {
        let desc = ze::ZeContextDesc::typed();
        let mut handle = ptr::null_mut();
        // SAFETY: Level Zero has no safe form of this C call. As `ze_api.h` requires, the loader
        // returned the driver, and the description lives until the call returns.
        let result = unsafe {
            self.ze.ze_context_create(ze::ZeContextCreateArguments {
                h_driver: self.driver,
                desc: &raw const desc,
                ph_context: &raw mut handle,
            })
        };
        check(result).map_err(ZeError::Context)?;
        let object = ContextObject {
            ze: Rc::clone(&self.ze),
            handle,
        };
        Ok(Context {
            object: Rc::new(object),
            device: self.handle,
            compute_group: self.compute_group()?,
        })
    }
}

pub(super) struct ContextObject {
    pub(super) ze: Rc<LevelZero>,
    pub(super) handle: ze::ZeContextHandle,
}

impl Drop for ContextObject {
    fn drop(&mut self) {
        // SAFETY: Level Zero has no safe form of this C call. As `ze_api.h` requires, every object
        // of the context owns a reference to it, so they are gone, and no work uses them.
        destroyed("context", unsafe {
            self.ze.ze_context_destroy(ze::ZeContextDestroyArguments {
                h_context: self.handle,
            })
        });
    }
}

pub(crate) struct Context {
    pub(super) object: Rc<ContextObject>,
    pub(super) device: ze::ZeDeviceHandle,
    pub(super) compute_group: u32,
}

impl Context {
    pub(super) fn ze(&self) -> &LevelZero {
        &self.object.ze
    }
}
