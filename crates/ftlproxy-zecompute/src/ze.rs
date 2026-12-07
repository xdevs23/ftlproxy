// SPDX-License-Identifier: GPL-3.0-only

mod buffer;
mod context;
mod device;
mod error;
mod module;
mod submission;

use std::ptr;
use std::rc::Rc;

use ftlproxy_levelzero::ze::{self, LevelZero};
use zerocopy::FromZeros;

use self::device::Device;
pub(crate) use self::device::DeviceInfo;
pub(crate) use self::error::ZeError;
use self::error::{ZeFailure, check};
pub(crate) use self::module::Argument;

const LOADER: &str = "libze_loader.so.1";

trait Structure {
    fn typed() -> Self;
}

macro_rules! structures {
    ($($structure:ident = $stype:ident,)*) => {
        $(impl Structure for ze::$structure {
            fn typed() -> Self {
                ze::$structure {
                    stype: ze::$stype,
                    ..FromZeros::new_zeroed()
                }
            }
        })*
    };
}

structures! {
    ZeInitDriverTypeDesc = ZE_STRUCTURE_TYPE_INIT_DRIVER_TYPE_DESC,
    ZeDeviceProperties = ZE_STRUCTURE_TYPE_DEVICE_PROPERTIES_1_2,
    ZePciExtProperties = ZE_STRUCTURE_TYPE_PCI_EXT_PROPERTIES,
    ZeCommandQueueGroupProperties = ZE_STRUCTURE_TYPE_COMMAND_QUEUE_GROUP_PROPERTIES,
    ZeContextDesc = ZE_STRUCTURE_TYPE_CONTEXT_DESC,
    ZeCommandQueueDesc = ZE_STRUCTURE_TYPE_COMMAND_QUEUE_DESC,
    ZeHostMemAllocDesc = ZE_STRUCTURE_TYPE_HOST_MEM_ALLOC_DESC,
    ZeDeviceMemAllocDesc = ZE_STRUCTURE_TYPE_DEVICE_MEM_ALLOC_DESC,
    ZeModuleDesc = ZE_STRUCTURE_TYPE_MODULE_DESC,
    ZeKernelDesc = ZE_STRUCTURE_TYPE_KERNEL_DESC,
}

fn list<T: Clone>(
    empty: T,
    mut call: impl FnMut(*mut u32, *mut T) -> ze::ZeResult,
) -> Result<Vec<T>, ZeFailure> {
    let mut count = 0;
    check(call(&raw mut count, ptr::null_mut()))?;
    let mut values = vec![empty; usize::try_from(count).expect("a u32 fits a usize")];
    check(call(&raw mut count, values.as_mut_ptr()))?;
    values.truncate(usize::try_from(count).expect("a u32 fits a usize"));
    Ok(values)
}

fn destroyed(what: &str, result: ze::ZeResult) {
    if let Err(result) = check(result) {
        eprintln!("destroying the {what} failed: {result}");
    }
}

pub(crate) struct Ze(Rc<LevelZero>);

impl Ze {
    pub(crate) fn load() -> Result<Ze, ZeError> {
        // SAFETY: libloading has no safe form of loading a library: it runs the initialization of
        // the library, and the table gives each symbol the type of its declaration in `ze_api.h`.
        // The library is the Level Zero loader of the `level-zero` package whose headers the
        // bindings were generated from, so the declarations are those of its symbols.
        let functions = unsafe { LevelZero::load(LOADER) }.map_err(ZeError::Load)?;
        Ok(Ze(Rc::new(functions)))
    }

    pub(crate) fn first_gpu(&self) -> Result<Device, ZeError> {
        let ze = &self.0;
        let mut desc = ze::ZeInitDriverTypeDesc {
            flags: ze::ZE_INIT_DRIVER_TYPE_FLAG_GPU,
            ..Structure::typed()
        };
        let drivers = list(ptr::null_mut(), |count, drivers| {
            // SAFETY: Level Zero has no safe form of this C call. As `ze_api.h` requires, the
            // description lives until the call returns, and `list` passes a count with room for
            // that many drivers, or no drivers to ask for the count.
            unsafe {
                ze.ze_init_drivers(ze::ZeInitDriversArguments {
                    p_count: count,
                    ph_drivers: drivers,
                    desc: &raw mut desc,
                })
            }
        })
        .map_err(ZeError::Drivers)?;
        for driver in drivers {
            let devices = list(ptr::null_mut(), |count, devices| {
                // SAFETY: Level Zero has no safe form of this C call. As `ze_api.h` requires, the
                // loader returned the driver, and `list` passes a count as above.
                unsafe {
                    ze.ze_device_get(ze::ZeDeviceGetArguments {
                        h_driver: driver,
                        p_count: count,
                        ph_devices: devices,
                    })
                }
            })
            .map_err(ZeError::Devices)?;
            for handle in devices {
                let device = Device {
                    ze: Rc::clone(ze),
                    driver,
                    handle,
                };
                if device.properties()?.type_ == ze::ZE_DEVICE_TYPE_GPU {
                    return Ok(device);
                }
            }
        }
        Err(ZeError::NoGpu)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_has_the_values_that_the_second_call_writes() {
        let mut calls = Vec::new();
        let listed = list(0, |count, values: *mut u32| {
            // SAFETY: the fake has the signature of the C call for which it stands, whose count is
            // a raw pointer, and `list` passes a count that lives until the call returns.
            let count = unsafe { &mut *count };
            calls.push(*count);
            if values.is_null() {
                *count = 3;
            } else {
                for index in 0..2 {
                    // SAFETY: `list` passes room for the count of the first call, which is 3.
                    let value = unsafe { values.add(index) };
                    // SAFETY: the fake writes through the raw pointer of the C call for which it
                    // stands, into the room that `list` passes.
                    unsafe { value.write(10 + u32::try_from(index).unwrap()) };
                }
                *count = 2;
            }
            ze::ZeResult(0)
        });
        assert_eq!(calls, [0, 3]);
        assert_eq!(listed, Ok(vec![10, 11]));
    }

    #[test]
    fn a_list_fails_with_the_result_of_the_first_call_that_fails() {
        let mut calls = 0;
        let listed = list(0, |_, _: *mut u32| {
            calls += 1;
            ze::ZeResult(0x7800_0001)
        });
        assert_eq!(listed, Err(ZeFailure(ze::ZeResult(0x7800_0001))));
        assert_eq!(calls, 1);
    }
}
