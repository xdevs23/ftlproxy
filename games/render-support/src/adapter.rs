// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_causes::print_failure;
use serde::Serialize;

use crate::backend::Backend;
use crate::render_node::{self, PciIds, RenderNodeError};

#[derive(Serialize)]
pub struct Adapter {
    name: String,
    #[serde(flatten)]
    ids: Option<PciIds>,
    device_type: DeviceType,
    driver: String,
    driver_info: String,
    backend: Option<Backend>,
}

impl Adapter {
    #[must_use]
    pub fn of(info: &wgpu::AdapterInfo, ids: Option<PciIds>) -> Adapter {
        Adapter {
            name: info.name.clone(),
            ids,
            device_type: info.device_type.into(),
            driver: info.driver.clone(),
            driver_info: info.driver_info.clone(),
            backend: Backend::try_from(info.backend).ok(),
        }
    }

    #[must_use]
    pub fn detect(info: &wgpu::AdapterInfo, program: &str) -> Adapter {
        let ids = pci_ids(info).inspect_err(|error| print_failure(program, error));
        Adapter::of(info, ids.ok())
    }
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum DeviceType {
    Other,
    IntegratedGpu,
    DiscreteGpu,
    VirtualGpu,
    Cpu,
}

impl From<wgpu::DeviceType> for DeviceType {
    fn from(device_type: wgpu::DeviceType) -> DeviceType {
        match device_type {
            wgpu::DeviceType::Other => DeviceType::Other,
            wgpu::DeviceType::IntegratedGpu => DeviceType::IntegratedGpu,
            wgpu::DeviceType::DiscreteGpu => DeviceType::DiscreteGpu,
            wgpu::DeviceType::VirtualGpu => DeviceType::VirtualGpu,
            wgpu::DeviceType::Cpu => DeviceType::Cpu,
        }
    }
}

/// # Errors
///
/// Fails on OpenGL when the render node of the context or its IDs cannot be read.
pub fn pci_ids(info: &wgpu::AdapterInfo) -> Result<PciIds, RenderNodeError> {
    if info.backend == wgpu::Backend::Gl {
        return render_node::open_render_node_ids();
    }
    Ok(PciIds {
        vendor: info.vendor,
        device: info.device,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b580(backend: wgpu::Backend) -> wgpu::AdapterInfo {
        let mut info = wgpu::AdapterInfo::new(wgpu::DeviceType::DiscreteGpu, backend);
        info.name = "Intel(R) Arc(tm) B580 Graphics (BMG G21)".to_owned();
        info.vendor = 0x8086;
        info.device = 0xe20b;
        info.driver = "Intel open-source Mesa driver".to_owned();
        info.driver_info = "Mesa 26.2.5".to_owned();
        info
    }

    #[test]
    fn an_adapter_is_reported_as_in_the_report_of_orbit_yard() {
        let ids = PciIds {
            vendor: 0x8086,
            device: 0xe20b,
        };
        let vulkan = Adapter::of(&b580(wgpu::Backend::Vulkan), Some(ids));
        assert_eq!(
            serde_json::to_string(&vulkan).unwrap(),
            r#"{"name":"Intel(R) Arc(tm) B580 Graphics (BMG G21)","vendor":32902,"device":57867,"device_type":"discrete_gpu","driver":"Intel open-source Mesa driver","driver_info":"Mesa 26.2.5","backend":"vulkan"}"#
        );
        let gl = Adapter::of(&b580(wgpu::Backend::Gl), None);
        assert_eq!(
            serde_json::to_string(&gl).unwrap(),
            r#"{"name":"Intel(R) Arc(tm) B580 Graphics (BMG G21)","device_type":"discrete_gpu","driver":"Intel open-source Mesa driver","driver_info":"Mesa 26.2.5","backend":"gl"}"#
        );
        let mut software = wgpu::AdapterInfo::new(wgpu::DeviceType::Cpu, wgpu::Backend::Metal);
        software.name = "llvmpipe (LLVM 21.1.8, 256 bits)".to_owned();
        assert_eq!(
            serde_json::to_string(&Adapter::of(&software, None)).unwrap(),
            r#"{"name":"llvmpipe (LLVM 21.1.8, 256 bits)","device_type":"cpu","driver":"","driver_info":"","backend":null}"#
        );
    }

    #[test]
    fn the_ids_of_an_adapter_outside_opengl_are_those_reported_by_wgpu() {
        let ids = pci_ids(&b580(wgpu::Backend::Vulkan)).unwrap();
        assert_eq!(
            ids,
            PciIds {
                vendor: 0x8086,
                device: 0xe20b
            }
        );
    }
}
