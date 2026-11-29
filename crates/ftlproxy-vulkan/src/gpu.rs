// SPDX-License-Identifier: GPL-3.0-only

use std::fmt;

use ash::vk;
use serde::{Serialize, Serializer};

use crate::instance::{DriverFacts, Physical};
use ftlproxy_compute::pci::PciAddress;

#[derive(Serialize)]
pub struct Gpu {
    pub name: String,
    pub vendor_id: u32,
    pub device_id: u32,
    pub device_type: DeviceType,
    pub pci_address: Option<PciAddress>,
    pub driver: Option<Driver>,
    pub queue_family: u32,
}

impl From<&Physical<'_>> for Gpu {
    fn from(physical: &Physical<'_>) -> Gpu {
        let facts = physical.facts();
        Gpu {
            name: facts.name.clone(),
            vendor_id: facts.vendor_id,
            device_id: facts.device_id,
            device_type: facts.device_type.into(),
            pci_address: facts.pci_address,
            driver: facts.driver.as_ref().map(Driver::from),
            queue_family: physical.family(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceType {
    Other,
    IntegratedGpu,
    DiscreteGpu,
    VirtualGpu,
    Cpu,
    Unknown(i32),
}

impl From<vk::PhysicalDeviceType> for DeviceType {
    fn from(device_type: vk::PhysicalDeviceType) -> DeviceType {
        match device_type {
            vk::PhysicalDeviceType::OTHER => DeviceType::Other,
            vk::PhysicalDeviceType::INTEGRATED_GPU => DeviceType::IntegratedGpu,
            vk::PhysicalDeviceType::DISCRETE_GPU => DeviceType::DiscreteGpu,
            vk::PhysicalDeviceType::VIRTUAL_GPU => DeviceType::VirtualGpu,
            vk::PhysicalDeviceType::CPU => DeviceType::Cpu,
            other => DeviceType::Unknown(other.as_raw()),
        }
    }
}

#[derive(Serialize)]
pub struct Driver {
    #[serde(serialize_with = "serialize_debug_text")]
    pub id: vk::DriverId,
    pub name: String,
    pub info: String,
}

impl From<&DriverFacts> for Driver {
    fn from(driver: &DriverFacts) -> Driver {
        Driver {
            id: driver.id,
            name: driver.name.clone(),
            info: driver.info.clone(),
        }
    }
}

fn serialize_debug_text<T: fmt::Debug, S: Serializer>(
    value: &T,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_str(&format_args!("{value:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_type_is_written_as_the_registry_names_it() {
        let written = |device_type: vk::PhysicalDeviceType| {
            serde_json::to_value(DeviceType::from(device_type)).unwrap()
        };
        assert_eq!(
            written(vk::PhysicalDeviceType::DISCRETE_GPU),
            "discrete_gpu"
        );
        assert_eq!(written(vk::PhysicalDeviceType::CPU), "cpu");
        assert_eq!(
            written(vk::PhysicalDeviceType::from_raw(9)),
            serde_json::json!({ "unknown": 9 })
        );
    }

    #[test]
    fn the_driver_shows_its_registry_name() {
        let driver = Driver {
            id: vk::DriverId::MESA_LLVMPIPE,
            name: "llvmpipe".into(),
            info: "Mesa 26.1.8".into(),
        };
        assert_eq!(
            serde_json::to_string(&driver).expect("JSON"),
            r#"{"id":"MESA_LLVMPIPE","name":"llvmpipe","info":"Mesa 26.1.8"}"#
        );
    }
}
