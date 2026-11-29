// SPDX-License-Identifier: GPL-2.0-only

//! The `ftlproxy` PCI driver.

use core::marker::PhantomData;
use core::ptr;

use kernel::device::Device;
use kernel::error::to_result;
use kernel::prelude::*;
use kernel::types::Opaque;

use crate::function::{Host, DRIVER_NAME};
use crate::sys;

/// The payload of a function, which binds the function when the driver binds it.
pub trait Probe: Send + Sync + 'static {
    /// What a bound function has until it is unbound.
    type Bound: Send;

    /// # Safety
    ///
    /// `dev` is the valid device of a function that the PCI core binds.
    unsafe fn probe(&self, dev: *mut sys::device) -> Result<Self::Bound>;
}

/// The `ftlproxy` PCI driver for functions with a payload `P`, registered as long as it lives.
pub struct Driver<P>(KBox<Opaque<sys::pci_driver>>, PhantomData<P>);

// SAFETY: the PCI core serializes the use of a registered driver, and `drop` only unregisters it.
unsafe impl<P> Send for Driver<P> {}

// SAFETY: a shared driver gives no access to the PCI driver.
unsafe impl<P> Sync for Driver<P> {}

impl<P: Probe> Driver<P> {
    /// Registers the driver as a driver of `module`.
    pub fn register(module: &'static ThisModule) -> Result<Self> {
        let driver = KBox::new(
            Opaque::new(sys::pci_driver {
                name: DRIVER_NAME.as_ptr().cast(),
                probe: Some(probe::<P>),
                remove: Some(remove::<P>),
                ..Default::default()
            }),
            GFP_KERNEL,
        )?;
        // SAFETY: the driver is at its address until `drop` unregisters it. Only built-in
        // drivers, which have no owner, need the name of their module.
        to_result(unsafe {
            sys::__pci_register_driver(driver.get(), module.as_ptr(), ptr::null())
        })?;
        Ok(Self(driver, PhantomData))
    }
}

impl<P> Drop for Driver<P> {
    fn drop(&mut self) {
        // SAFETY: `register` registered the driver.
        unsafe { sys::pci_unregister_driver(self.0.get()) };
    }
}

unsafe extern "C" fn probe<P: Probe>(
    pdev: *mut sys::pci_dev,
    _id: *const sys::pci_device_id,
) -> c_int {
    // SAFETY: the PCI core passes a valid function, whose bus outlives the binding.
    let Some(payload) = (unsafe { Host::of((*pdev).bus) }).and_then(Host::payload::<P>) else {
        return ENODEV.to_errno();
    };
    // SAFETY: the function is valid.
    let dev = unsafe { &raw mut (*pdev).dev };
    // SAFETY: the device of the function is valid while the function is.
    let device: &Device = unsafe { Device::from_raw(dev) };
    // SAFETY: the PCI core read these registers into the function when it scanned the bus.
    let (vendor, id, revision, subvendor, subdevice) = unsafe {
        (
            (*pdev).vendor,
            (*pdev).device,
            (*pdev).revision,
            (*pdev).subsystem_vendor,
            (*pdev).subsystem_device,
        )
    };
    dev_info!(
        device,
        "presents {vendor:04x}:{id:04x} rev {revision:02x}, subsystem {subvendor:04x}:{subdevice:04x}\n"
    );
    // SAFETY: the device is that of a function being bound.
    let bound = unsafe { payload.probe(dev) }.and_then(|bound| Ok(KBox::new(bound, GFP_KERNEL)?));
    match bound {
        Ok(bound) => {
            // SAFETY: `remove` takes the bound value back.
            unsafe { sys::dev_set_drvdata(dev, KBox::into_raw(bound).cast()) };
            0
        }
        Err(error) => error.to_errno(),
    }
}

unsafe extern "C" fn remove<P: Probe>(pdev: *mut sys::pci_dev) {
    // SAFETY: `probe` stored the bound value as the driver data of the function.
    drop(unsafe { KBox::from_raw(sys::dev_get_drvdata(&raw mut (*pdev).dev).cast::<P::Bound>()) });
}
