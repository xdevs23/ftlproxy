// SPDX-License-Identifier: GPL-2.0-only

//! Presents a synthetic DRM GPU through the ftlproxy driver crate, with the ioctls of xe and one
//! caller-sized ioctl of its own.

use core::ptr::NonNull;

use ftlproxy_driver::drm::{self, DrmFile, Files, Registration};
use ftlproxy_driver::function::Function;
use ftlproxy_driver::pci_driver::{Driver, Probe};
use ftlproxy_uapi::drm::{
    _IOC_READ, _IOC_WRITE, DRM_COMMAND_BASE, DRM_COMMAND_END, DRM_IOCTL_BASE,
};
use ftlproxy_uapi::{ioc, with_ioctl, Ioctl};
use ftlproxy_uapi_xe::XE_IOCTLS;
use ftlproxy_wire::{PciConfigHeader, PCI_CONFIG_HEADER_LEN};
use kernel::prelude::*;
use kernel::str::CString;

module! {
    type: Spike,
    name: "ftlproxy_spike",
    authors: ["The ftlproxy contributors"],
    description: "Presents a fixed Intel Arc B580 through the ftlproxy driver crate",
    license: "GPL",
}

const VENDOR_8086_DEVICE_E20B: [u8; 4] = [0x86, 0x80, 0x0b, 0xe2];
const COMMAND_MEMORY_AND_BUS_MASTER_STATUS_CAPABILITY_LIST: [u8; 4] = [0x06, 0x00, 0x10, 0x00];
const REVISION_00_MADE_UP_AND_CLASS_030000: [u8; 4] = [0x00, 0x00, 0x00, 0x03];
const CACHE_LINE_LATENCY_HEADER_TYPE_0_BIST: [u8; 4] = [0x00, 0x00, 0x00, 0x00];
const BAR0_MEMORY_64_BIT_LOW: [u8; 4] = [0x04, 0x00, 0x00, 0x80];
const BAR0_HIGH: [u8; 4] = [0x00, 0x00, 0x00, 0x00];
const BAR2_PREFETCHABLE_MEMORY_64_BIT_LOW: [u8; 4] = [0x0c, 0x00, 0x00, 0x00];
const BAR2_HIGH: [u8; 4] = [0x40, 0x00, 0x00, 0x00];
const BAR4: [u8; 4] = [0x00, 0x00, 0x00, 0x00];
const BAR5: [u8; 4] = [0x00, 0x00, 0x00, 0x00];
const CARDBUS_CIS_POINTER: [u8; 4] = [0x00, 0x00, 0x00, 0x00];
const MADE_UP_SUBSYSTEM_VENDOR_8086_SUBSYSTEM_0000: [u8; 4] = [0x86, 0x80, 0x00, 0x00];
const EXPANSION_ROM: [u8; 4] = [0x00, 0x00, 0x00, 0x00];
const CAPABILITY_LIST_AT_0X40: [u8; 4] = [0x40, 0x00, 0x00, 0x00];
const RESERVED: [u8; 4] = [0x00, 0x00, 0x00, 0x00];
const INTERRUPT_LINE_PIN_A_GRANTS: [u8; 4] = [0xff, 0x01, 0x00, 0x00];

const B580_HEADER: PciConfigHeader = PciConfigHeader(concatenated([
    VENDOR_8086_DEVICE_E20B,
    COMMAND_MEMORY_AND_BUS_MASTER_STATUS_CAPABILITY_LIST,
    REVISION_00_MADE_UP_AND_CLASS_030000,
    CACHE_LINE_LATENCY_HEADER_TYPE_0_BIST,
    BAR0_MEMORY_64_BIT_LOW,
    BAR0_HIGH,
    BAR2_PREFETCHABLE_MEMORY_64_BIT_LOW,
    BAR2_HIGH,
    BAR4,
    BAR5,
    CARDBUS_CIS_POINTER,
    MADE_UP_SUBSYSTEM_VENDOR_8086_SUBSYSTEM_0000,
    EXPANSION_ROM,
    CAPABILITY_LIST_AT_0X40,
    RESERVED,
    INTERRUPT_LINE_PIN_A_GRANTS,
]));

const fn concatenated(rows: [[u8; 4]; PCI_CONFIG_HEADER_LEN / 4]) -> [u8; PCI_CONFIG_HEADER_LEN] {
    let mut bytes = [0; PCI_CONFIG_HEADER_LEN];
    let mut index = 0;
    while index < bytes.len() {
        bytes[index] = rows[index / 4][index % 4];
        index += 1;
    }
    bytes
}

const LAST_DRIVER_IOCTL: u8 = {
    let [nr, 0, 0, 0] = (DRM_COMMAND_END - 1).to_le_bytes() else {
        panic!("a driver ioctl number beyond 8 bits");
    };
    nr
};

/// The caller-sized ioctl of the spike. Its callee reverses the argument bytes after the first
/// one, and then fails with `EIO` unless the first byte is 0.
const REVERSE: Ioctl = Ioctl::new(
    ioc(_IOC_READ | _IOC_WRITE, DRM_IOCTL_BASE, LAST_DRIVER_IOCTL, 1),
    c"SPIKE_REVERSE",
);

const DRIVER_IOCTLS: usize = (DRM_COMMAND_END - DRM_COMMAND_BASE) as usize;

const SPIKE_IOCTLS: [Option<Ioctl>; DRIVER_IOCTLS] = {
    let mut table = [None; DRIVER_IOCTLS];
    let mut index = 0;
    while index < XE_IOCTLS.len() {
        table[index] = XE_IOCTLS[index];
        index += 1;
    }
    with_ioctl(table, REVERSE)
};

struct Fixed(drm::Version);

impl Probe for Fixed {
    type Bound = Registration;

    unsafe fn probe(&self, dev: *mut kernel::bindings::device) -> Result<Registration> {
        // SAFETY: the caller passes a valid device.
        unsafe { Registration::new(dev, &self.0, Unforwarded, &SPIKE_IOCTLS) }
    }
}

struct Unforwarded;

impl Files for Unforwarded {
    type File = ();

    fn open(&self) -> impl PinInit<(), Error> {
        Ok(())
    }

    fn is_caller_sized(&self, nr: u32) -> bool {
        nr == REVERSE.nr
    }

    fn ioctl(&self, _file: &(), _drm_file: DrmFile<'_>, nr: u32, args: &mut [u8]) -> Result {
        if nr != REVERSE.nr {
            return Err(EINVAL);
        }
        let (first, rest) = args.split_first_mut().ok_or(EINVAL)?;
        rest.reverse();
        if *first == 0 {
            Ok(())
        } else {
            Err(EIO)
        }
    }

    fn exporting(&self, _file: &(), _drm_file: DrmFile<'_>, _handle: u32) -> Result {
        Err(ENOENT)
    }

    fn object_opened(
        &self,
        _file: &(),
        _drm_file: DrmFile<'_>,
        _object: NonNull<kernel::bindings::drm_gem_object>,
    ) -> Result {
        Err(EINVAL)
    }

    fn close(&self, _file: &()) {}
}

struct Spike {
    _function: Function<Fixed>,
    _driver: Driver<Fixed>,
}

impl kernel::Module for Spike {
    fn init(module: &'static ThisModule) -> Result<Self> {
        let driver = Driver::register(module)?;
        let version = drm::Version {
            name: CString::try_from(kernel::c_str!("xe"))?,
            desc: CString::try_from(kernel::c_str!("Intel Xe2 Graphics"))?,
            major: 1,
            minor: 1,
            patchlevel: 0,
        };
        let function = Function::new(&B580_HEADER, Fixed(version), &driver)?;
        Ok(Spike {
            _function: function,
            _driver: driver,
        })
    }
}
