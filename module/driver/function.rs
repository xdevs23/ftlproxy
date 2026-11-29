// SPDX-License-Identifier: GPL-2.0-only

//! The PCI function that presents the host GPU in the guest.

use core::any::TypeId;
use core::ffi::CStr;
use core::ptr::{self, NonNull};

use ftlproxy_wire::{PciConfigHeader, PCI_CONFIG_HEADER_LEN};
use kernel::error::to_result;
use kernel::prelude::*;

use crate::pci_driver::{Driver, Probe};
use crate::sys;

/// The highest domain of a function: a higher one makes the by-path link of its render node longer
/// than for every lower one. See `pci_setup_device` in `drivers/pci/probe.c` of Linux and
/// `builtin_path_id` in `src/udev/udev-builtin-path_id.c` of systemd, read 2026-11-27.
pub const MAX_DOMAIN: c_int = 0xffff;

/// The name of the PCI driver.
pub const DRIVER_NAME: &CStr = c"ftlproxy";

/// A PCI function that presents a host GPU, with a payload `P`.
pub struct Function<P> {
    bridge: NonNull<sys::pci_host_bridge>,
    _payload: KBox<P>,
}

// SAFETY: the bridge is only used by `new` and `drop`, which take the rescan lock of the PCI core.
unsafe impl<P: Send> Send for Function<P> {}

// SAFETY: a shared function gives no access to the bridge or the payload.
unsafe impl<P: Sync> Sync for Function<P> {}

impl<P: Probe> Function<P> {
    /// Creates the function that shows the identity in `header`, with `payload`.
    pub fn new(header: &PciConfigHeader, payload: P, _driver: &Driver<P>) -> Result<Self> {
        let payload = KBox::new(payload, GFP_KERNEL)?;
        // SAFETY: allocating a host bridge has no precondition.
        let bridge =
            NonNull::new(unsafe { sys::pci_alloc_host_bridge(size_of::<Host>()) }).ok_or(ENOMEM)?;
        let added = {
            let _rescan = RescanLock::new();
            // SAFETY: the rescan lock is taken and the bridge is new. The function owns the
            // payload and removes the bus before it drops the payload.
            unsafe {
                add(
                    bridge.as_ptr(),
                    header.identity().0,
                    Payload {
                        data: NonNull::from(&*payload).cast(),
                        type_id: TypeId::of::<P>(),
                    },
                )
            }
        };
        if let Err(error) = added {
            // SAFETY: the bridge has no bus, so the reference of the allocation is the last.
            unsafe { sys::pci_free_host_bridge(bridge.as_ptr()) };
            return Err(error);
        }
        Ok(Self {
            bridge,
            _payload: payload,
        })
    }
}

impl<P> Drop for Function<P> {
    fn drop(&mut self) {
        let bridge = self.bridge.as_ptr();
        {
            let _rescan = RescanLock::new();
            // SAFETY: `new` registered the bus of the bridge, and nothing else removes it.
            unsafe { remove_bus((*bridge).bus) };
        }
        // SAFETY: the bus is removed. The memory of the bridge is freed only once the bus, the
        // function and this reference are gone.
        unsafe { sys::pci_free_host_bridge(bridge) };
    }
}

/// # Safety
///
/// The caller has taken the rescan lock.
unsafe fn free_domain() -> Result<c_int> {
    let mut taken = KVec::new();
    let mut bus = ptr::null_mut();
    loop {
        // SAFETY: the lookup takes the semaphore of the bus list itself. The PCI core removes a
        // root bus only under the rescan lock, which the caller has taken, so the bus is valid
        // for the next lookup.
        bus = unsafe { sys::pci_find_next_bus(bus) };
        if bus.is_null() {
            break;
        }
        // SAFETY: the bus is valid.
        taken.push(unsafe { sys::ftlproxy_pci_domain_nr(bus) }, GFP_KERNEL)?;
    }
    (1..=MAX_DOMAIN)
        .find(|domain| !taken.contains(domain))
        .ok_or(EBUSY)
}

/// # Safety
///
/// The caller has taken the rescan lock. `bridge` is newly allocated with room for a [`Host`] in
/// its private area, and the data of `payload` is valid until the bus is removed.
unsafe fn add(
    bridge: *mut sys::pci_host_bridge,
    config: [u8; PCI_CONFIG_HEADER_LEN],
    payload: Payload,
) -> Result {
    // SAFETY: the caller has taken the rescan lock.
    let domain = unsafe { free_domain() }?;
    // SAFETY: the private area of the bridge has room for a host, aligned to a cache line.
    unsafe {
        let host = (*bridge).private.as_mut_ptr().cast::<Host>();
        host.write(Host {
            sysdata: sys::pci_sysdata {
                domain,
                node: sys::NUMA_NO_NODE,
                ..Default::default()
            },
            config,
            payload,
        });
        (*bridge).sysdata = host.cast();
        (*bridge).ops = ptr::from_ref(&OPS).cast_mut();
    }
    // SAFETY: the bridge is complete.
    to_result(unsafe { sys::pci_scan_root_bus_bridge(bridge) })?;
    // SAFETY: the scan registered the bus of the bridge, whose devices are not added yet.
    unsafe {
        let bus = (*bridge).bus;
        let bound = set_driver_override(bus).and_then(|()| {
            sys::pci_bus_add_devices(bus);
            bound(bus)
        });
        if bound.is_err() {
            remove_bus(bus);
        }
        bound
    }
}

/// # Safety
///
/// The caller has taken the rescan lock, and `bus` is a registered root bus.
unsafe fn remove_bus(bus: *mut sys::pci_bus) {
    // SAFETY: the caller passes a registered root bus.
    unsafe {
        sys::pci_stop_root_bus(bus);
        sys::pci_remove_root_bus(bus);
    }
}

/// # Safety
///
/// `bus` is a registered bus whose devices are not added yet, so no driver is bound.
unsafe fn set_driver_override(bus: *mut sys::pci_bus) -> Result {
    // SAFETY: the bus is valid.
    unsafe {
        with_function(bus, |pdev| {
            to_result(sys::__device_set_driver_override(
                &raw mut (*pdev).dev,
                DRIVER_NAME.as_ptr().cast(),
                DRIVER_NAME.count_bytes(),
            ))
        })
    }
}

/// # Safety
///
/// `bus` is a registered bus whose devices are added.
unsafe fn bound(bus: *mut sys::pci_bus) -> Result {
    // SAFETY: the bus is valid.
    unsafe {
        with_function(bus, |pdev| {
            if (*pdev).dev.driver.is_null() {
                Err(ENODEV)
            } else {
                Ok(())
            }
        })
    }
}

/// # Safety
///
/// `bus` is a registered bus.
unsafe fn with_function(
    bus: *mut sys::pci_bus,
    f: impl FnOnce(*mut sys::pci_dev) -> Result,
) -> Result {
    // SAFETY: the bus is valid. The lookup takes a reference of the function, put below.
    let pdev = unsafe { sys::pci_get_slot(bus, 0) };
    if pdev.is_null() {
        return Err(ENODEV);
    }
    let result = f(pdev);
    // SAFETY: the lookup took this reference.
    unsafe { sys::pci_dev_put(pdev) };
    result
}

#[repr(C)]
pub(crate) struct Host {
    sysdata: sys::pci_sysdata,
    config: [u8; PCI_CONFIG_HEADER_LEN],
    payload: Payload,
}

const _: () = assert!(core::mem::offset_of!(Host, sysdata) == 0);

struct Payload {
    data: NonNull<c_void>,
    type_id: TypeId,
}

impl Host {
    /// # Safety
    ///
    /// `bus` is valid. The host is valid as long as the bus.
    pub(crate) unsafe fn of<'a>(bus: *const sys::pci_bus) -> Option<&'a Self> {
        // SAFETY: the bus is valid, and the sysdata of a bus with these accessors is a host.
        unsafe { ptr::eq((*bus).ops, &OPS).then(|| &*(*bus).sysdata.cast::<Self>()) }
    }

    pub(crate) fn payload<P: 'static>(&self) -> Option<&P> {
        // SAFETY: the payload has the type it records, and lives as long as the bus, which
        // outlives the host.
        (self.payload.type_id == TypeId::of::<P>())
            .then(|| unsafe { self.payload.data.cast::<P>().as_ref() })
    }
}

static OPS: sys::pci_ops = sys::pci_ops {
    read: Some(read_config),
    write: Some(write_config),
    ..pin_init::zeroed()
};

unsafe extern "C" fn read_config(
    bus: *mut sys::pci_bus,
    devfn: c_uint,
    offset: c_int,
    size: c_int,
    value: *mut u32,
) -> c_int {
    // SAFETY: the PCI core calls these accessors with a bus that has them.
    let Some(host) = (unsafe { Host::of(bus) }).filter(|_| devfn == 0) else {
        // SAFETY: the PCI core passes a valid pointer for the value.
        unsafe { *value = !0 };
        return sys::PCIBIOS_DEVICE_NOT_FOUND as c_int;
    };
    let (Ok(offset), Ok(size)) = (usize::try_from(offset), usize::try_from(size)) else {
        return sys::PCIBIOS_BAD_REGISTER_NUMBER as c_int;
    };
    let mut bytes = [0; size_of::<u32>()];
    for (index, byte) in bytes.iter_mut().take(size).enumerate() {
        *byte = host.config.get(offset + index).copied().unwrap_or(0);
    }
    // SAFETY: the PCI core passes a valid pointer for the value.
    unsafe { *value = u32::from_le_bytes(bytes) };
    sys::PCIBIOS_SUCCESSFUL as c_int
}

unsafe extern "C" fn write_config(
    _bus: *mut sys::pci_bus,
    devfn: c_uint,
    _offset: c_int,
    _size: c_int,
    _value: u32,
) -> c_int {
    if devfn == 0 {
        sys::PCIBIOS_SUCCESSFUL as c_int
    } else {
        sys::PCIBIOS_DEVICE_NOT_FOUND as c_int
    }
}

struct RescanLock;

impl RescanLock {
    fn new() -> Self {
        // SAFETY: `drop` releases the lock.
        unsafe { sys::pci_lock_rescan_remove() };
        Self
    }
}

impl Drop for RescanLock {
    fn drop(&mut self) {
        // SAFETY: `new` took the lock.
        unsafe { sys::pci_unlock_rescan_remove() };
    }
}
