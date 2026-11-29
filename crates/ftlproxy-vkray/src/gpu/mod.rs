// SPDX-License-Identifier: GPL-3.0-only

mod structures;
mod trace;

use std::ffi::CStr;
use std::fmt;

use ash::vk;
use ftlproxy_vulkan::{Access, Destroyer, Device, DeviceRequest, Physical, fail_vulkan_call};

use crate::report::{Failed, Step};

pub(crate) use structures::{BuildSizes, StructureSizes, Structures};
pub(crate) use trace::Tracer;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Extension {
    AccelerationStructure,
    DeferredHostOperations,
    RayQuery,
    RayTracingPipeline,
}

impl Extension {
    const ALL: [Extension; 4] = [
        Extension::AccelerationStructure,
        Extension::DeferredHostOperations,
        Extension::RayQuery,
        Extension::RayTracingPipeline,
    ];

    fn name(self) -> &'static CStr {
        match self {
            Extension::AccelerationStructure => ash::khr::acceleration_structure::NAME,
            Extension::DeferredHostOperations => ash::khr::deferred_host_operations::NAME,
            Extension::RayQuery => ash::khr::ray_query::NAME,
            Extension::RayTracingPipeline => ash::khr::ray_tracing_pipeline::NAME,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Feature {
    BufferDeviceAddress,
    AccelerationStructure,
    RayQuery,
    RayTracingPipeline,
}

impl Feature {
    const ALL: [Feature; 4] = [
        Feature::BufferDeviceAddress,
        Feature::AccelerationStructure,
        Feature::RayQuery,
        Feature::RayTracingPipeline,
    ];

    fn name(self) -> &'static str {
        match self {
            Feature::BufferDeviceAddress => "bufferDeviceAddress",
            Feature::AccelerationStructure => "accelerationStructure",
            Feature::RayQuery => "rayQuery",
            Feature::RayTracingPipeline => "rayTracingPipeline",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Capability {
    Extension(Extension),
    Feature(Feature),
}

impl fmt::Display for Capability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Capability::Extension(extension) => write!(f, "{}", extension.name().to_string_lossy()),
            Capability::Feature(feature) => write!(f, "the feature {}", feature.name()),
        }
    }
}

struct MissingCapabilities(Vec<Capability>);

impl fmt::Display for MissingCapabilities {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the device does not have ")?;
        for (index, capability) in self.0.iter().enumerate() {
            let separator = if index == 0 { "" } else { ", " };
            write!(f, "{separator}{capability}")?;
        }
        Ok(())
    }
}

#[derive(Default)]
struct Features {
    addresses: vk::PhysicalDeviceVulkan12Features<'static>,
    acceleration: vk::PhysicalDeviceAccelerationStructureFeaturesKHR<'static>,
    queries: vk::PhysicalDeviceRayQueryFeaturesKHR<'static>,
    tracing: vk::PhysicalDeviceRayTracingPipelineFeaturesKHR<'static>,
}

impl Features {
    fn required() -> Features {
        Features {
            addresses: vk::PhysicalDeviceVulkan12Features::default().buffer_device_address(true),
            acceleration: vk::PhysicalDeviceAccelerationStructureFeaturesKHR::default()
                .acceleration_structure(true),
            queries: vk::PhysicalDeviceRayQueryFeaturesKHR::default().ray_query(true),
            tracing: vk::PhysicalDeviceRayTracingPipelineFeaturesKHR::default()
                .ray_tracing_pipeline(true),
        }
    }

    fn has(&self, feature: Feature) -> bool {
        let on = match feature {
            Feature::BufferDeviceAddress => self.addresses.buffer_device_address,
            Feature::AccelerationStructure => self.acceleration.acceleration_structure,
            Feature::RayQuery => self.queries.ray_query,
            Feature::RayTracingPipeline => self.tracing.ray_tracing_pipeline,
        };
        on == vk::TRUE
    }

    fn chain(&mut self) -> vk::PhysicalDeviceFeatures2<'_> {
        vk::PhysicalDeviceFeatures2::default()
            .push_next(&mut self.addresses)
            .push_next(&mut self.acceleration)
            .push_next(&mut self.queries)
            .push_next(&mut self.tracing)
    }
}

fn missing_among(listed: &[&CStr], features: impl FnOnce() -> Features) -> Vec<Capability> {
    let extensions: Vec<_> = (Extension::ALL.into_iter())
        .filter(|extension| !listed.contains(&extension.name()))
        .map(Capability::Extension)
        .collect();
    if !extensions.is_empty() {
        return extensions;
    }
    let features = features();
    (Feature::ALL.into_iter())
        .filter(|&feature| !features.has(feature))
        .map(Capability::Feature)
        .collect()
}

fn find_missing_capabilities(physical: &Physical<'_>) -> Result<Vec<Capability>, Failed> {
    let (instance, handle) = (physical.instance().raw(), physical.handle());
    // SAFETY: ash declares vkEnumerateDeviceExtensionProperties only as an `unsafe fn`. As the
    // call requires, the instance lists the physical device, since `Physical` borrows the instance
    // that selected it.
    let listed = unsafe { instance.enumerate_device_extension_properties(handle) };
    let listed = listed.map_err(fail_vulkan_call(Step::Capabilities))?;
    let names: Vec<_> = (listed.iter())
        .filter_map(|extension| extension.extension_name_as_c_str().ok())
        .collect();
    Ok(missing_among(&names, || {
        let mut features = Features::default();
        let mut chain = features.chain();
        // SAFETY: ash declares vkGetPhysicalDeviceFeatures2 only as an `unsafe fn`. As the call
        // requires, the instance lists the physical device, which is of Vulkan 1.3 and has the
        // extension of each structure of the chain, and the chain is valid until the call returns.
        unsafe { instance.get_physical_device_features2(handle, &mut chain) };
        features
    }))
}

const BUFFER_USAGES: vk::BufferUsageFlags = vk::BufferUsageFlags::from_raw(
    vk::BufferUsageFlags::SHADER_DEVICE_ADDRESS.as_raw()
        | vk::BufferUsageFlags::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY_KHR.as_raw()
        | vk::BufferUsageFlags::ACCELERATION_STRUCTURE_STORAGE_KHR.as_raw()
        | vk::BufferUsageFlags::SHADER_BINDING_TABLE_KHR.as_raw(),
);

pub struct RayTracingDevice<'i> {
    core: Device<'i>,
    acceleration: ash::khr::acceleration_structure::Device,
    ray_tracing: ash::khr::ray_tracing_pipeline::Device,
    scratch_alignment: u64,
    handles: trace::Handles,
}

impl<'i> RayTracingDevice<'i> {
    pub fn new(physical: &Physical<'i>) -> Result<RayTracingDevice<'i>, Failed> {
        let missing = find_missing_capabilities(physical)?;
        if !missing.is_empty() {
            let missing = MissingCapabilities(missing);
            return Err(Failed::found(Step::Capabilities, &missing));
        }
        let instance = physical.instance().raw();
        let mut structures = vk::PhysicalDeviceAccelerationStructurePropertiesKHR::default();
        let mut pipelines = vk::PhysicalDeviceRayTracingPipelinePropertiesKHR::default();
        let mut properties = vk::PhysicalDeviceProperties2::default()
            .push_next(&mut structures)
            .push_next(&mut pipelines);
        // SAFETY: ash declares vkGetPhysicalDeviceProperties2 only as an `unsafe fn`. As the call
        // requires, the instance lists the physical device, which is of Vulkan 1.3 and has the
        // extensions of these properties, and the properties are valid until the call returns.
        unsafe { instance.get_physical_device_properties2(physical.handle(), &mut properties) };

        let extensions = Extension::ALL.map(Extension::name);
        let mut features = Features::required();
        let mut chain = features.chain();
        let request = DeviceRequest {
            extensions: &extensions,
            features: Some(&mut chain),
            buffer_usages: BUFFER_USAGES,
            ..DeviceRequest::default()
        };
        // SAFETY: `Device::with_request` is an `unsafe fn`. As it requires, the features are a
        // chain of the feature structures of Vulkan 1.2 and of the extensions of the request,
        // without those of Vulkan 1.3, and the buffer usages are those of buffer device addresses
        // and of those extensions. `find_missing_capabilities` checked that the physical device has
        // the extensions and the features.
        let core = unsafe { Device::with_request(physical, request) }?;
        Ok(RayTracingDevice {
            acceleration: ash::khr::acceleration_structure::Device::new(instance, core.raw()),
            ray_tracing: ash::khr::ray_tracing_pipeline::Device::new(instance, core.raw()),
            core,
            scratch_alignment: u64::from(
                structures.min_acceleration_structure_scratch_offset_alignment,
            ),
            handles: trace::Handles::of(&pipelines),
        })
    }
}

impl Destroyer for RayTracingDevice<'_> {
    fn device(&self) -> &Device<'_> {
        &self.core
    }
}

ftlproxy_vulkan::destroy! {
    RayTracingDevice<'i> {
        vk::AccelerationStructureKHR => acceleration.destroy_acceleration_structure,
    }
}

const BUILD_WRITE: Access = Access {
    stages: vk::PipelineStageFlags2::ACCELERATION_STRUCTURE_BUILD_KHR,
    access: vk::AccessFlags2::ACCELERATION_STRUCTURE_WRITE_KHR,
};

const BUILD_READ: Access = Access {
    stages: vk::PipelineStageFlags2::ACCELERATION_STRUCTURE_BUILD_KHR,
    access: vk::AccessFlags2::ACCELERATION_STRUCTURE_READ_KHR,
};

fn device_size(len: usize) -> vk::DeviceSize {
    vk::DeviceSize::try_from(len).expect("a usize fits a u64 on every target of Rust")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_lacks_each_extension_that_it_does_not_list_and_then_no_feature() {
        let all = Extension::ALL.map(Extension::name);
        let listed = [c"VK_KHR_swapchain", all[3], all[2], all[1], all[0]];
        let unread = || -> Features { panic!("the features are read only with every extension") };
        assert_eq!(
            missing_among(&[all[0], all[2]], unread),
            [
                Capability::Extension(Extension::DeferredHostOperations),
                Capability::Extension(Extension::RayTracingPipeline),
            ]
        );
        assert_eq!(missing_among(&listed, Features::required), []);
        let without_queries = || Features {
            queries: vk::PhysicalDeviceRayQueryFeaturesKHR::default(),
            ..Features::required()
        };
        assert_eq!(
            missing_among(&listed, without_queries),
            [Capability::Feature(Feature::RayQuery)]
        );
        assert_eq!(
            MissingCapabilities(missing_among(&[all[0]], unread)).to_string(),
            "the device does not have VK_KHR_deferred_host_operations, VK_KHR_ray_query, \
             VK_KHR_ray_tracing_pipeline"
        );
        let feature = Capability::Feature(Feature::BufferDeviceAddress);
        assert_eq!(feature.to_string(), "the feature bufferDeviceAddress");
    }
}
