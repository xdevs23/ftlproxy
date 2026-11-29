// SPDX-License-Identifier: GPL-3.0-only

use std::ffi::CStr;
use std::ptr;
use std::rc::Rc;

use ftlproxy_levelzero::ze::{self, LevelZero};
use zerocopy::{Immutable, IntoBytes};

use super::buffer::Memory;
use super::context::{Context, ContextObject};
use super::{Structure, ZeError, check, destroyed};

impl Context {
    pub(crate) fn module(&self, spirv: &[u8]) -> Result<Module, ZeError> {
        let desc = ze::ZeModuleDesc {
            format: ze::ZE_MODULE_FORMAT_IL_SPIRV,
            input_size: spirv.len(),
            p_input_module: spirv.as_ptr(),
            ..Structure::typed()
        };
        let mut handle = ptr::null_mut();
        let mut log = ptr::null_mut();
        // SAFETY: Level Zero has no safe form of this C call. As `ze_api.h` requires, the context
        // and the device are valid, and the description and the SPIR-V live until the call returns.
        let result = unsafe {
            self.ze().ze_module_create(ze::ZeModuleCreateArguments {
                h_context: self.object.handle,
                h_device: self.device,
                desc: &raw const desc,
                ph_module: &raw mut handle,
                ph_build_log: &raw mut log,
            })
        };
        let log = self.take_build_log(log);
        check(result).map_err(|result| ZeError::Module { result, log })?;
        Ok(Module(Rc::new(ModuleObject {
            context: Rc::clone(&self.object),
            handle,
        })))
    }

    fn take_build_log(&self, log: ze::ZeModuleBuildLogHandle) -> Option<String> {
        if log.is_null() {
            return None;
        }
        let ze = self.ze();
        let text = read_build_log(ze, log);
        // SAFETY: Level Zero has no safe form of this C call. As `ze_api.h` requires, the loader
        // returned the log, and nothing uses it after this call.
        destroyed("build log", unsafe {
            ze.ze_module_build_log_destroy(ze::ZeModuleBuildLogDestroyArguments {
                h_module_build_log: log,
            })
        });
        text
    }
}

fn read_build_log(ze: &LevelZero, log: ze::ZeModuleBuildLogHandle) -> Option<String> {
    let mut size = 0;
    // SAFETY: Level Zero has no safe form of this C call. As `ze_api.h` requires, the loader
    // returned the log, and no text is asked for.
    let sized = unsafe {
        ze.ze_module_build_log_get_string(ze::ZeModuleBuildLogGetStringArguments {
            h_module_build_log: log,
            p_size: &raw mut size,
            p_build_log: ptr::null_mut(),
        })
    };
    check(sized).ok()?;
    let mut text = vec![0_u8; size];
    // SAFETY: Level Zero has no safe form of this C call. As `ze_api.h` requires, the loader
    // returned the log, and the text has room for `size` bytes.
    let read = unsafe {
        ze.ze_module_build_log_get_string(ze::ZeModuleBuildLogGetStringArguments {
            h_module_build_log: log,
            p_size: &raw mut size,
            p_build_log: text.as_mut_ptr().cast(),
        })
    };
    check(read).ok()?;
    let text = CStr::from_bytes_until_nul(&text).ok()?;
    Some(text.to_string_lossy().into_owned())
}

struct ModuleObject {
    context: Rc<ContextObject>,
    handle: ze::ZeModuleHandle,
}

impl Drop for ModuleObject {
    fn drop(&mut self) {
        // SAFETY: Level Zero has no safe form of this C call. As `ze_api.h` requires, every kernel
        // of the module owns a reference to it, so they are gone, and no work uses the module.
        let result = unsafe {
            self.context
                .ze
                .ze_module_destroy(ze::ZeModuleDestroyArguments {
                    h_module: self.handle,
                })
        };
        destroyed("module", result);
    }
}

pub(crate) struct Module(Rc<ModuleObject>);

impl Module {
    pub(crate) fn kernel(&self, name: &CStr) -> Result<Kernel, ZeError> {
        let desc = ze::ZeKernelDesc {
            p_kernel_name: name.as_ptr(),
            ..Structure::typed()
        };
        let mut handle = ptr::null_mut();
        // SAFETY: Level Zero has no safe form of this C call. As `ze_api.h` requires, the module is
        // valid, and the description and the name live until the call returns.
        let result = unsafe {
            (self.0.context.ze).ze_kernel_create(ze::ZeKernelCreateArguments {
                h_module: self.0.handle,
                desc: &raw const desc,
                ph_kernel: &raw mut handle,
            })
        };
        check(result).map_err(ZeError::Kernel)?;
        Ok(Kernel(Rc::new(KernelObject {
            module: Rc::clone(&self.0),
            handle,
        })))
    }
}

pub(super) struct KernelObject {
    module: Rc<ModuleObject>,
    pub(super) handle: ze::ZeKernelHandle,
}

impl KernelObject {
    pub(super) fn ze(&self) -> &LevelZero {
        &self.module.context.ze
    }
}

impl Drop for KernelObject {
    fn drop(&mut self) {
        // SAFETY: Level Zero has no safe form of this C call. As `ze_api.h` requires, the module
        // created the kernel, and no work uses it: a submission owns a reference to the kernel
        // until a wait for its commands succeeded.
        let result = unsafe {
            self.ze().ze_kernel_destroy(ze::ZeKernelDestroyArguments {
                h_kernel: self.handle,
            })
        };
        destroyed("kernel", result);
    }
}

pub(crate) struct Kernel(pub(super) Rc<KernelObject>);

pub(crate) enum Argument<'a> {
    Buffer(&'a dyn Memory),
    Value(&'a [u8]),
}

impl<'a> Argument<'a> {
    pub(crate) fn value(value: &'a (impl IntoBytes + Immutable)) -> Self {
        Argument::Value(value.as_bytes())
    }
}
