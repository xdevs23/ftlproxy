// SPDX-License-Identifier: GPL-3.0-only

use std::num::NonZeroU64;

use ash::vk;
use ftlproxy_compute::ELEMENTS;
use ftlproxy_vulkan::{
    Access, Buffer, Device, HOST_COHERENT, MappedBuffer, Memory, Owned, VulkanError,
    fail_vulkan_call, find_memory_type,
};
use zerocopy::IntoBytes;

use crate::report::{Failed, Step};

static SHADER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/complement.comp.spv"));

// Every device takes 128 invocations in a workgroup and 65535 workgroups in a dispatch, as
// `maxComputeWorkGroupInvocations` and `maxComputeWorkGroupCount` are at least that in the table of
// required limits,
// <https://registry.khronos.org/vulkan/specs/latest/html/vkspec.html#limits-required> (checked
// 2026-10-27).
const LOCAL_SIZE: usize = 64;
const _: () = assert!(
    ELEMENTS.is_multiple_of(LOCAL_SIZE),
    "the dispatch covers every element"
);

const GROUPS: usize = ELEMENTS / LOCAL_SIZE;
const _: () = assert!(GROUPS <= 65_535, "every device takes the workgroups");

const USAGE: vk::BufferUsageFlags = vk::BufferUsageFlags::STORAGE_BUFFER;

const BUFFER_SIZE: NonZeroU64 = NonZeroU64::new((ELEMENTS * size_of::<u32>()) as u64)
    .expect("a buffer of the run has elements");

pub(crate) fn buffer_memory_types(device: &Device<'_>) -> Result<u32, VulkanError> {
    Buffer::memory_types(device, BUFFER_SIZE, USAGE)
}

pub(crate) fn host_coherent_types(
    properties: &vk::PhysicalDeviceMemoryProperties,
    allowed: u32,
) -> Vec<(u32, vk::MemoryType)> {
    let coherent = |device_local: bool| {
        move |flags: vk::MemoryPropertyFlags| {
            flags.contains(HOST_COHERENT)
                && flags.contains(vk::MemoryPropertyFlags::DEVICE_LOCAL) == device_local
        }
    };
    [false, true]
        .into_iter()
        .filter_map(|device_local| find_memory_type(properties, allowed, coherent(device_local)))
        .map(|index| (index, properties.memory_types[index as usize]))
        .collect()
}

pub(crate) fn create_buffer<'d>(
    device: &'d Device<'d>,
    type_index: u32,
    values: &[u32],
) -> Result<MappedBuffer<'d>, VulkanError> {
    MappedBuffer::with_bytes(device, values.as_bytes(), USAGE, Memory::Type(type_index))
}

pub(crate) struct ComputePipeline<'d> {
    device: &'d Device<'d>,
    pipeline: Owned<'d, vk::Pipeline>,
    layout: Owned<'d, vk::PipelineLayout>,
    set_layout: Owned<'d, vk::DescriptorSetLayout>,
    _shader: Owned<'d, vk::ShaderModule>,
}

impl<'d> ComputePipeline<'d> {
    pub(crate) fn new(device: &'d Device<'d>) -> Result<ComputePipeline<'d>, Failed> {
        let raw = device.raw();
        let shader = device.create_shader(Step::Pipeline, SHADER)?;
        let bindings = [vk::DescriptorSetLayoutBinding::default()
            .binding(0)
            .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::COMPUTE)];
        let set_layout = vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings);
        // SAFETY: ash declares vkCreateDescriptorSetLayout only as an `unsafe fn`. As the call
        // requires, the info and what it points to are valid until the call returns.
        let created = unsafe { raw.create_descriptor_set_layout(&set_layout, None) };
        // SAFETY: `own` is an `unsafe fn`. As it requires, the device created the layout, and only
        // the owner destroys it.
        let set_layout = unsafe { device.own(Step::Pipeline, created) }?;
        let set_layouts = [set_layout.handle()];
        let seed = [vk::PushConstantRange::default()
            .stage_flags(vk::ShaderStageFlags::COMPUTE)
            .size(u32::try_from(size_of::<u32>()).expect("a dword has 4 bytes"))];
        let layout = vk::PipelineLayoutCreateInfo::default()
            .set_layouts(&set_layouts)
            .push_constant_ranges(&seed);
        // SAFETY: ash declares vkCreatePipelineLayout only as an `unsafe fn`. As the call
        // requires, the set layout belongs to the device, and the info and what it points to are
        // valid until the call returns.
        let created = unsafe { raw.create_pipeline_layout(&layout, None) };
        // SAFETY: `own` is an `unsafe fn`. As it requires, the device created the layout, and only
        // the owner destroys it.
        let layout = unsafe { device.own(Step::Pipeline, created) }?;
        let local_size = [vk::SpecializationMapEntry::default()
            .constant_id(0)
            .size(size_of::<u32>())];
        let local_size_data = u32::try_from(LOCAL_SIZE)
            .expect("the workgroup size fits a u32")
            .to_ne_bytes();
        let specialization = vk::SpecializationInfo::default()
            .map_entries(&local_size)
            .data(&local_size_data);
        let stage = vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::COMPUTE)
            .module(shader.handle())
            .name(c"main")
            .specialization_info(&specialization);
        let pipeline = [vk::ComputePipelineCreateInfo::default()
            .stage(stage)
            .layout(layout.handle())];
        // SAFETY: ash declares vkCreateComputePipelines only as an `unsafe fn`. As the call
        // requires, the shader module and the layout belong to the device, and the infos and what
        // they point to are valid until the call returns.
        let created =
            unsafe { raw.create_compute_pipelines(vk::PipelineCache::null(), &pipeline, None) };
        let created = created
            .map(|pipelines| pipelines[0])
            .map_err(|(_, result)| result);
        // SAFETY: `own` is an `unsafe fn`. As it requires, the device created the pipeline, and
        // only the owner destroys it.
        let pipeline = unsafe { device.own(Step::Pipeline, created) }?;
        Ok(ComputePipeline {
            device,
            pipeline,
            layout,
            set_layout,
            _shader: shader,
        })
    }

    pub(crate) fn dispatch(&self, buffer: &MappedBuffer<'d>, seed: u32) -> Result<(), Failed> {
        let device = self.device;
        let raw = device.raw();
        let sizes = [vk::DescriptorPoolSize::default()
            .ty(vk::DescriptorType::STORAGE_BUFFER)
            .descriptor_count(1)];
        let pool = vk::DescriptorPoolCreateInfo::default()
            .max_sets(1)
            .pool_sizes(&sizes);
        // SAFETY: ash declares vkCreateDescriptorPool only as an `unsafe fn`. As the call
        // requires, the info and what it points to are valid until the call returns.
        let created = unsafe { raw.create_descriptor_pool(&pool, None) };
        // SAFETY: `own` is an `unsafe fn`. As it requires, the device created the pool, and only
        // the owner destroys it.
        let descriptors = unsafe { device.own(Step::Descriptors, created) }?;
        let set_layouts = [self.set_layout.handle()];
        let allocate = vk::DescriptorSetAllocateInfo::default()
            .descriptor_pool(descriptors.handle())
            .set_layouts(&set_layouts);
        // SAFETY: ash declares vkAllocateDescriptorSets only as an `unsafe fn`. As the call
        // requires, the pool and the set layout belong to the device, the pool has room for the
        // set, and the info and what it points to are valid until the call returns.
        let sets = unsafe { raw.allocate_descriptor_sets(&allocate) };
        let set = sets.map_err(fail_vulkan_call(Step::Descriptors))?[0];
        let buffers = [vk::DescriptorBufferInfo::default()
            .buffer(buffer.buffer().handle())
            .range(vk::WHOLE_SIZE)];
        let write = vk::WriteDescriptorSet::default()
            .dst_set(set)
            .dst_binding(0)
            .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
            .buffer_info(&buffers);
        // SAFETY: ash declares vkUpdateDescriptorSets only as an `unsafe fn`. As the call
        // requires, the set and the buffer belong to the device, work of the device does not use
        // the set, and the write and what it points to are valid until the call returns.
        unsafe { raw.update_descriptor_sets(&[write], &[]) };

        let groups = u32::try_from(GROUPS).expect("the workgroups fit a u32");
        let written = Access {
            stages: vk::PipelineStageFlags2::COMPUTE_SHADER,
            access: vk::AccessFlags2::SHADER_WRITE,
        };
        device.run(Step::Dispatch, |commands| {
            let point = vk::PipelineBindPoint::COMPUTE;
            let layout = self.layout.handle();
            // SAFETY: ash declares the vkCmd functions only as `unsafe fn`. As they require, the
            // command buffer of `Device::run` is recording, and the pipeline belongs to the device
            // and outlives the run, which waits until the work completed.
            unsafe { raw.cmd_bind_pipeline(commands, point, self.pipeline.handle()) };
            // SAFETY: as for the pipeline, the layout and the set belong to the device and outlive
            // the run, and the set matches the set layout of the layout.
            unsafe { raw.cmd_bind_descriptor_sets(commands, point, layout, 0, &[set], &[]) };
            let stages = vk::ShaderStageFlags::COMPUTE;
            // SAFETY: as for the pipeline, and the seed is the push constant range of the layout.
            unsafe { raw.cmd_push_constants(commands, layout, stages, 0, &seed.to_ne_bytes()) };
            // SAFETY: as for the pipeline, and every device takes the workgroups, see `GROUPS`.
            unsafe { raw.cmd_dispatch(commands, groups, 1, 1) };
            // SAFETY: `record_barrier` requires a command buffer of the device that is recording,
            // which the one of `Device::run` is.
            unsafe { device.record_barrier(commands, written, Access::HOST_READ) };
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_buffers_take_the_first_allowed_coherent_type_of_each_kind() {
        let local = vk::MemoryPropertyFlags::DEVICE_LOCAL;
        let mut properties = vk::PhysicalDeviceMemoryProperties {
            memory_type_count: 5,
            ..Default::default()
        };
        properties.memory_types[0].property_flags = local;
        properties.memory_types[1].property_flags = vk::MemoryPropertyFlags::HOST_VISIBLE;
        properties.memory_types[2].property_flags = HOST_COHERENT;
        properties.memory_types[3].property_flags = HOST_COHERENT | local;
        properties.memory_types[4].property_flags =
            HOST_COHERENT | vk::MemoryPropertyFlags::HOST_CACHED;
        let chosen = |allowed| -> Vec<u32> {
            let types = host_coherent_types(&properties, allowed);
            types.into_iter().map(|(index, _)| index).collect()
        };
        assert_eq!(chosen(0b11111), [2, 3]);
        assert_eq!(chosen(0b10011), [4]);
        assert_eq!(chosen(0b01011), [3]);
        assert_eq!(chosen(0b00011), Vec::<u32>::new());
    }
}
