// SPDX-License-Identifier: GPL-3.0-only

use std::ffi::CStr;
use std::fmt;
use std::rc::Rc;

use ftlproxy_levelzero::ze::{self, LevelZero};
use zerocopy::IntoBytes;

use super::{Structure, ZeError, check, list};

pub(crate) struct Device {
    pub(super) ze: Rc<LevelZero>,
    pub(super) driver: ze::ZeDriverHandle,
    pub(super) handle: ze::ZeDeviceHandle,
}

pub(crate) struct DeviceInfo {
    pub name: String,
    pub vendor_id: u32,
    pub device_id: u32,
    pub pci: PciAddress,
}

pub(crate) struct PciAddress(ze::ZePciAddressExt);

impl fmt::Display for PciAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let address = &self.0;
        write!(
            f,
            "{:04x}:{:02x}:{:02x}.{:x}",
            address.domain, address.bus, address.device, address.function
        )
    }
}

impl Device {
    pub(super) fn properties(&self) -> Result<ze::ZeDeviceProperties, ZeError> {
        let mut properties = ze::ZeDeviceProperties::typed();
        // SAFETY: Level Zero has no safe form of this C call. As `ze_api.h` requires, the loader
        // returned the device, and the properties live until the call returns.
        let result = unsafe {
            self.ze
                .ze_device_get_properties(ze::ZeDeviceGetPropertiesArguments {
                    h_device: self.handle,
                    p_device_properties: &raw mut properties,
                })
        };
        check(result).map_err(ZeError::Devices)?;
        Ok(properties)
    }

    pub(crate) fn info(&self) -> Result<DeviceInfo, ZeError> {
        let properties = self.properties()?;
        let name = CStr::from_bytes_until_nul(properties.name.as_bytes()).map_err(ZeError::Name)?;
        let mut pci = ze::ZePciExtProperties::typed();
        // SAFETY: Level Zero has no safe form of this C call. As `ze_api.h` requires, the loader
        // returned the device, and the properties live until the call returns.
        let result = unsafe {
            self.ze
                .ze_device_pci_get_properties_ext(ze::ZeDevicePciGetPropertiesExtArguments {
                    h_device: self.handle,
                    p_pci_properties: &raw mut pci,
                })
        };
        check(result).map_err(ZeError::Devices)?;
        Ok(DeviceInfo {
            name: name.to_string_lossy().into_owned(),
            vendor_id: properties.vendor_id,
            device_id: properties.device_id,
            pci: PciAddress(pci.address),
        })
    }

    pub(super) fn compute_group(&self) -> Result<u32, ZeError> {
        let groups = list(
            ze::ZeCommandQueueGroupProperties::typed(),
            |count, groups| {
                // SAFETY: Level Zero has no safe form of this C call. As `ze_api.h` requires, the
                // loader returned the device, and `list` passes a count with room for that many
                // properties, each with its structure type, or none to ask for the count.
                unsafe {
                    self.ze.ze_device_get_command_queue_group_properties(
                        ze::ZeDeviceGetCommandQueueGroupPropertiesArguments {
                            h_device: self.handle,
                            p_count: count,
                            p_command_queue_group_properties: groups,
                        },
                    )
                }
            },
        )
        .map_err(ZeError::QueueGroups)?;
        let compute = groups
            .iter()
            .position(|group| group.flags & ze::ZE_COMMAND_QUEUE_GROUP_PROPERTY_FLAG_COMPUTE != 0)
            .ok_or(ZeError::NoComputeGroup)?;
        Ok(u32::try_from(compute).expect("the ordinal came from a u32 count"))
    }
}
