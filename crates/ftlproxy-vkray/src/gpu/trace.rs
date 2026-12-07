// SPDX-License-Identifier: GPL-3.0-only

use std::num::NonZeroU64;

use ash::vk;
use ftlproxy_vkray_interface::{Binding, MissShader, Pixel, Specialization, View};
use ftlproxy_vulkan::{
    Access, HOST_COHERENT, MappedBuffer, Memory, Owned, VulkanError, fail_vulkan_call,
};
use zerocopy::{FromBytes, IntoBytes};

use super::{BUILD_WRITE, RayTracingDevice, Structures, device_size};
use crate::compare::{Image, Sample, Traced};
use crate::layout;
use crate::report::{Failed, Step};
use crate::scene::Scene;

macro_rules! spirv {
    ($name:literal) => {
        include_bytes!(concat!(env!("OUT_DIR"), "/", $name, ".spv"))
    };
}

static RAY_QUERY: &[u8] = spirv!("ray_query.comp");

const GROUP_EDGE: u32 = 8;

const SPECIALIZATION: [(Specialization, u32); 2] = [
    (Specialization::GroupWidth, GROUP_EDGE),
    (Specialization::GroupHeight, GROUP_EDGE),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Region {
    RayGen,
    Miss(MissShader),
    Hit,
}

impl Region {
    fn stage(self) -> vk::ShaderStageFlags {
        match self {
            Region::RayGen => vk::ShaderStageFlags::RAYGEN_KHR,
            Region::Miss(_) => vk::ShaderStageFlags::MISS_KHR,
            Region::Hit => vk::ShaderStageFlags::CLOSEST_HIT_KHR,
        }
    }

    fn group(self, stage: u32) -> vk::RayTracingShaderGroupCreateInfoKHR<'static> {
        let unused = vk::RayTracingShaderGroupCreateInfoKHR::default()
            .general_shader(vk::SHADER_UNUSED_KHR)
            .closest_hit_shader(vk::SHADER_UNUSED_KHR)
            .any_hit_shader(vk::SHADER_UNUSED_KHR)
            .intersection_shader(vk::SHADER_UNUSED_KHR);
        match self {
            Region::RayGen | Region::Miss(_) => {
                (unused.ty(vk::RayTracingShaderGroupTypeKHR::GENERAL)).general_shader(stage)
            }
            Region::Hit => (unused.ty(vk::RayTracingShaderGroupTypeKHR::TRIANGLES_HIT_GROUP))
                .closest_hit_shader(stage),
        }
    }
}

struct Group {
    region: Region,
    code: &'static [u8],
}

static PIPELINE_GROUPS: [Group; 4] = [
    Group {
        region: Region::RayGen,
        code: spirv!("raygen.rgen"),
    },
    Group {
        region: Region::Miss(MissShader::Primary),
        code: spirv!("primary_miss.rmiss"),
    },
    Group {
        region: Region::Miss(MissShader::Shadow),
        code: spirv!("shadow_miss.rmiss"),
    },
    Group {
        region: Region::Hit,
        code: spirv!("closest_hit.rchit"),
    },
];

const STAGES: vk::ShaderStageFlags = vk::ShaderStageFlags::from_raw(
    vk::ShaderStageFlags::COMPUTE.as_raw()
        | vk::ShaderStageFlags::RAYGEN_KHR.as_raw()
        | vk::ShaderStageFlags::MISS_KHR.as_raw()
        | vk::ShaderStageFlags::CLOSEST_HIT_KHR.as_raw(),
);

fn descriptor_type(binding: Binding) -> vk::DescriptorType {
    match binding {
        Binding::Scene => vk::DescriptorType::ACCELERATION_STRUCTURE_KHR,
        Binding::Materials | Binding::Normals | Binding::Pixels => {
            vk::DescriptorType::STORAGE_BUFFER
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Handles {
    size: usize,
    alignment: usize,
    base_alignment: usize,
}

impl Handles {
    pub(super) fn of(properties: &vk::PhysicalDeviceRayTracingPipelinePropertiesKHR) -> Handles {
        let bytes = |value: u32| usize::try_from(value).expect("a handle size fits a usize");
        Handles {
            size: bytes(properties.shader_group_handle_size),
            alignment: bytes(properties.shader_group_handle_alignment),
            base_alignment: bytes(properties.shader_group_base_alignment),
        }
    }
}

struct TracePath<'d> {
    pipeline: Owned<'d, vk::Pipeline>,
    step: Step,
    point: vk::PipelineBindPoint,
    stages: vk::PipelineStageFlags2,
}

pub(crate) struct Tracer<'d> {
    target: Target<'d>,
    ray_query: TracePath<'d>,
    pipeline: TracePath<'d>,
    table: Table<'d>,
}

struct Target<'d> {
    device: &'d RayTracingDevice<'d>,
    view: View,
    width: u16,
    height: u16,
    pixels: MappedBuffer<'d>,
    layout: Owned<'d, vk::PipelineLayout>,
    set: vk::DescriptorSet,
    _descriptors: Owned<'d, vk::DescriptorPool>,
    _set_layout: Owned<'d, vk::DescriptorSetLayout>,
    _materials: MappedBuffer<'d>,
    _normals: MappedBuffer<'d>,
    _structures: Structures<'d>,
}

impl<'d> Tracer<'d> {
    pub(crate) fn new(
        device: &'d RayTracingDevice<'d>,
        structures: Structures<'d>,
        scene: &Scene,
    ) -> Result<Tracer<'d>, Failed> {
        let core = &device.core;
        let (materials, normals) = layout::pack_materials(scene);
        let storage = vk::BufferUsageFlags::STORAGE_BUFFER;
        let coherent = Memory::WithFlags(HOST_COHERENT);
        let materials = MappedBuffer::with_bytes(core, materials.as_bytes(), storage, coherent)?;
        let normals = MappedBuffer::with_bytes(core, normals.as_bytes(), storage, coherent)?;
        let (width, height) = (scene.camera.width, scene.camera.height);
        let count = usize::from(width) * usize::from(height);
        let size = NonZeroU64::new(device_size(count * size_of::<Pixel>()))
            .ok_or(VulkanError::EmptyBuffer)?;
        let pixels = MappedBuffer::new(core, size, storage, coherent)?;
        let set_layout = create_set_layout(device)?;
        let layout = create_pipeline_layout(device, set_layout.handle())?;
        let buffers = [
            (Binding::Materials, &materials),
            (Binding::Normals, &normals),
            (Binding::Pixels, &pixels),
        ];
        let (descriptors, set) =
            create_descriptor_set(device, set_layout.handle(), structures.top(), buffers)?;
        let ray_query = TracePath {
            pipeline: create_compute_pipeline(device, layout.handle())?,
            step: Step::RayQuery,
            point: vk::PipelineBindPoint::COMPUTE,
            stages: vk::PipelineStageFlags2::COMPUTE_SHADER,
        };
        let pipeline = TracePath {
            pipeline: create_ray_tracing_pipeline(device, layout.handle())?,
            step: Step::TraceRays,
            point: vk::PipelineBindPoint::RAY_TRACING_KHR,
            stages: vk::PipelineStageFlags2::RAY_TRACING_SHADER_KHR,
        };
        let table = Table::new(device, pipeline.pipeline.handle())?;
        Ok(Tracer {
            target: Target {
                device,
                view: View::from(scene),
                width,
                height,
                pixels,
                layout,
                set,
                _descriptors: descriptors,
                _set_layout: set_layout,
                _materials: materials,
                _normals: normals,
                _structures: structures,
            },
            ray_query,
            pipeline,
            table,
        })
    }

    pub(crate) fn trace_ray_query(&mut self) -> Result<Image<Traced>, Failed> {
        let raw = self.target.device.core.raw();
        let groups = |pixels: u16| u32::from(pixels).div_ceil(GROUP_EDGE);
        let (x, y) = (groups(self.target.width), groups(self.target.height));
        self.target.trace(&self.ray_query, |commands| {
            // SAFETY: ash declares vkCmdDispatch only as an `unsafe fn`. As the call requires, the
            // command buffer of the device is recording, with the compute pipeline, its descriptor
            // set and its push constants bound.
            unsafe { raw.cmd_dispatch(commands, x, y, 1) };
        })
    }

    pub(crate) fn trace_pipeline(&mut self) -> Result<Image<Traced>, Failed> {
        let ray_tracing = &self.target.device.ray_tracing;
        let Table {
            raygen, miss, hit, ..
        } = self.table;
        let callable = vk::StridedDeviceAddressRegionKHR::default();
        let (width, height) = (u32::from(self.target.width), u32::from(self.target.height));
        self.target.trace(&self.pipeline, |commands| {
            // SAFETY: ash declares vkCmdTraceRaysKHR only as an `unsafe fn`. As the call requires,
            // the command buffer of the device is recording, with the ray-tracing pipeline, its
            // descriptor set and its push constants bound. The regions lie in the table of the
            // groups of the pipeline, at its base alignment, and the table lives as long as the
            // tracer.
            unsafe {
                ray_tracing
                    .cmd_trace_rays(commands, &raygen, &miss, &hit, &callable, width, height, 1);
            }
        })
    }
}

impl Target<'_> {
    fn trace(
        &mut self,
        path: &TracePath<'_>,
        launch: impl FnOnce(vk::CommandBuffer),
    ) -> Result<Image<Traced>, Failed> {
        self.pixels.bytes_mut().fill(0xff);
        let core = &self.device.core;
        let raw = core.raw();
        let (point, pipeline, layout) = (path.point, path.pipeline.handle(), self.layout.handle());
        let reading = Access {
            stages: path.stages,
            access: vk::AccessFlags2::ACCELERATION_STRUCTURE_READ_KHR,
        };
        let writing = Access {
            stages: path.stages,
            access: vk::AccessFlags2::SHADER_WRITE,
        };
        core.run(path.step, |commands| {
            // SAFETY: `record_barrier` is an `unsafe fn`. As it requires, the command buffer of
            // `Device::run` belongs to the device and is recording.
            unsafe { core.record_barrier(commands, BUILD_WRITE, reading) };
            // SAFETY: ash declares the vkCmd functions only as `unsafe fn`. As they require, the
            // command buffer is recording, and the pipeline belongs to the device and lives as long
            // as the tracer.
            unsafe { raw.cmd_bind_pipeline(commands, point, pipeline) };
            // SAFETY: as for the pipeline, the layout and the descriptor set belong to the device
            // and live as long as the tracer.
            unsafe { raw.cmd_bind_descriptor_sets(commands, point, layout, 0, &[self.set], &[]) };
            // SAFETY: as for the pipeline, and the view fills the push constant range of the layout.
            unsafe { raw.cmd_push_constants(commands, layout, STAGES, 0, self.view.as_bytes()) };
            launch(commands);
            // SAFETY: `record_barrier` is an `unsafe fn`. As it requires, the command buffer of
            // `Device::run` belongs to the device and is recording.
            unsafe { core.record_barrier(commands, writing, Access::HOST_READ) };
        })?;
        let pixels = <[Pixel]>::ref_from_bytes(self.pixels.bytes())
            .map_err(|error| Failed::found(path.step, &error))?;
        let traced = pixels.iter().map(Sample::try_from).collect();
        Image::new(self.width, self.height, traced)
            .map_err(|error| Failed::found(path.step, &error))
    }
}

fn create_set_layout<'d>(
    device: &'d RayTracingDevice<'d>,
) -> Result<Owned<'d, vk::DescriptorSetLayout>, Failed> {
    let bindings = Binding::ALL.map(|binding| {
        vk::DescriptorSetLayoutBinding::default()
            .binding(binding.number())
            .descriptor_type(descriptor_type(binding))
            .descriptor_count(1)
            .stage_flags(STAGES)
    });
    let info = vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings);
    // SAFETY: ash declares vkCreateDescriptorSetLayout only as an `unsafe fn`. As the call
    // requires, the device has the extension of the descriptors of acceleration structures, and
    // the info and what it points to are valid until the call returns.
    let created = unsafe { device.core.raw().create_descriptor_set_layout(&info, None) };
    // SAFETY: `own` is an `unsafe fn`. As it requires, the device created the layout, and only the
    // owner destroys it.
    unsafe { device.core.own(Step::Pipelines, created) }
}

fn create_pipeline_layout<'d>(
    device: &'d RayTracingDevice<'d>,
    set_layout: vk::DescriptorSetLayout,
) -> Result<Owned<'d, vk::PipelineLayout>, Failed> {
    let set_layouts = [set_layout];
    let view = [vk::PushConstantRange::default()
        .stage_flags(STAGES)
        .size(u32::try_from(size_of::<View>()).expect("the view fits a u32"))];
    let info = vk::PipelineLayoutCreateInfo::default()
        .set_layouts(&set_layouts)
        .push_constant_ranges(&view);
    // SAFETY: ash declares vkCreatePipelineLayout only as an `unsafe fn`. As the call requires,
    // the set layout belongs to the device, and the info and what it points to are valid until the
    // call returns.
    let created = unsafe { device.core.raw().create_pipeline_layout(&info, None) };
    // SAFETY: `own` is an `unsafe fn`. As it requires, the device created the layout, and only the
    // owner destroys it.
    unsafe { device.core.own(Step::Pipelines, created) }
}

fn create_descriptor_set<'d>(
    device: &'d RayTracingDevice<'d>,
    set_layout: vk::DescriptorSetLayout,
    scene: vk::AccelerationStructureKHR,
    buffers: [(Binding, &MappedBuffer<'d>); 3],
) -> Result<(Owned<'d, vk::DescriptorPool>, vk::DescriptorSet), Failed> {
    let raw = device.core.raw();
    let sizes = Binding::ALL.map(|binding| {
        vk::DescriptorPoolSize::default()
            .ty(descriptor_type(binding))
            .descriptor_count(1)
    });
    let pool = vk::DescriptorPoolCreateInfo::default()
        .max_sets(1)
        .pool_sizes(&sizes);
    // SAFETY: ash declares vkCreateDescriptorPool only as an `unsafe fn`. As the call requires,
    // the info and what it points to are valid until the call returns.
    let created = unsafe { raw.create_descriptor_pool(&pool, None) };
    // SAFETY: `own` is an `unsafe fn`. As it requires, the device created the pool, and only the
    // owner destroys it.
    let pool = unsafe { device.core.own(Step::Descriptors, created) }?;
    let set_layouts = [set_layout];
    let allocate = vk::DescriptorSetAllocateInfo::default()
        .descriptor_pool(pool.handle())
        .set_layouts(&set_layouts);
    // SAFETY: ash declares vkAllocateDescriptorSets only as an `unsafe fn`. As the call requires,
    // the pool and the set layout belong to the device, the pool has room for the set, and the
    // info and what it points to are valid until the call returns.
    let sets = unsafe { raw.allocate_descriptor_sets(&allocate) };
    let set = sets.map_err(fail_vulkan_call(Step::Descriptors))?[0];

    let structures = [scene];
    let mut structure = vk::WriteDescriptorSetAccelerationStructureKHR::default()
        .acceleration_structures(&structures);
    let infos = buffers.map(|(binding, buffer)| {
        let info = vk::DescriptorBufferInfo::default()
            .buffer(buffer.buffer().handle())
            .range(vk::WHOLE_SIZE);
        (binding, [info])
    });
    let write = |binding: Binding| {
        vk::WriteDescriptorSet::default()
            .dst_set(set)
            .dst_binding(binding.number())
            .descriptor_type(descriptor_type(binding))
    };
    let mut writes = vec![
        write(Binding::Scene)
            .descriptor_count(1)
            .push_next(&mut structure),
    ];
    writes.extend((infos.iter()).map(|(binding, info)| write(*binding).buffer_info(info)));
    // SAFETY: ash declares vkUpdateDescriptorSets only as an `unsafe fn`. As the call requires,
    // the set, the top level and the buffers belong to the device, work of the device does not use
    // the set, and the writes and what they point to are valid until the call returns.
    unsafe { raw.update_descriptor_sets(&writes, &[]) };
    Ok((pool, set))
}

fn create_compute_pipeline<'d>(
    device: &'d RayTracingDevice<'d>,
    layout: vk::PipelineLayout,
) -> Result<Owned<'d, vk::Pipeline>, Failed> {
    let shader = device.core.create_shader(Step::Pipelines, RAY_QUERY)?;
    let word = size_of::<u32>();
    let entries: Vec<_> = (0..)
        .zip(SPECIALIZATION)
        .map(|(index, (constant, _))| {
            vk::SpecializationMapEntry::default()
                .constant_id(constant.id())
                .offset(index * u32::try_from(word).expect("a word has 4 bytes"))
                .size(word)
        })
        .collect();
    let values = SPECIALIZATION.map(|(_, value)| value);
    let specialization = vk::SpecializationInfo::default()
        .map_entries(&entries)
        .data(values.as_bytes());
    let stage = vk::PipelineShaderStageCreateInfo::default()
        .stage(vk::ShaderStageFlags::COMPUTE)
        .module(shader.handle())
        .name(c"main")
        .specialization_info(&specialization);
    let infos = [vk::ComputePipelineCreateInfo::default()
        .stage(stage)
        .layout(layout)];
    // SAFETY: ash declares vkCreateComputePipelines only as an `unsafe fn`. As the call requires,
    // the shader module and the layout belong to the device, which has the feature of ray
    // queries, and the infos and what they point to are valid until the call returns.
    let created = unsafe {
        (device.core.raw()).create_compute_pipelines(vk::PipelineCache::null(), &infos, None)
    };
    let created = created
        .map(|pipelines| pipelines[0])
        .map_err(|(_, result)| result);
    // SAFETY: `own` is an `unsafe fn`. As it requires, the device created the pipeline, and only
    // the owner destroys it.
    unsafe { device.core.own(Step::Pipelines, created) }
}

fn create_ray_tracing_pipeline<'d>(
    device: &'d RayTracingDevice<'d>,
    layout: vk::PipelineLayout,
) -> Result<Owned<'d, vk::Pipeline>, Failed> {
    let shaders = (PIPELINE_GROUPS.iter())
        .map(|group| device.core.create_shader(Step::Pipelines, group.code))
        .collect::<Result<Vec<_>, _>>()?;
    let stages: Vec<_> = (PIPELINE_GROUPS.iter().zip(&shaders))
        .map(|(group, shader)| {
            vk::PipelineShaderStageCreateInfo::default()
                .stage(group.region.stage())
                .module(shader.handle())
                .name(c"main")
        })
        .collect();
    let groups: Vec<_> = (0..)
        .zip(&PIPELINE_GROUPS)
        .map(|(stage, group)| group.region.group(stage))
        .collect();
    let infos = [vk::RayTracingPipelineCreateInfoKHR::default()
        .stages(&stages)
        .groups(&groups)
        .max_pipeline_ray_recursion_depth(1)
        .layout(layout)];
    let (deferred, cache) = (vk::DeferredOperationKHR::null(), vk::PipelineCache::null());
    // SAFETY: ash declares vkCreateRayTracingPipelinesKHR only as an `unsafe fn`. As the call
    // requires, the shader modules and the layout belong to the device, which has the feature of
    // ray-tracing pipelines, only the ray generation shader traces rays, within the recursion depth
    // of 1, and the infos and what they point to are valid until the call returns.
    let created =
        unsafe { (device.ray_tracing).create_ray_tracing_pipelines(deferred, cache, &infos, None) };
    let created = created
        .map(|pipelines| pipelines[0])
        .map_err(|(_, result)| result);
    // SAFETY: `own` is an `unsafe fn`. As it requires, the device created the pipeline, and only
    // the owner destroys it.
    unsafe { device.core.own(Step::Pipelines, created) }
}

struct Table<'d> {
    _buffer: MappedBuffer<'d>,
    raygen: vk::StridedDeviceAddressRegionKHR,
    miss: vk::StridedDeviceAddressRegionKHR,
    hit: vk::StridedDeviceAddressRegionKHR,
}

impl<'d> Table<'d> {
    fn new(device: &'d RayTracingDevice<'d>, pipeline: vk::Pipeline) -> Result<Table<'d>, Failed> {
        let handles = device.handles;
        let layout = TableLayout::of(handles, &PIPELINE_GROUPS);
        let count = u32::try_from(PIPELINE_GROUPS.len()).expect("4 groups fit a u32");
        // SAFETY: ash declares vkGetRayTracingShaderGroupHandlesKHR only as an `unsafe fn`. As the
        // call requires, the pipeline belongs to the device and has the groups, and the size is
        // that of their handles.
        let data = unsafe {
            (device.ray_tracing).get_ray_tracing_shader_group_handles(
                pipeline,
                0,
                count,
                PIPELINE_GROUPS.len() * handles.size,
            )
        };
        let data = data.map_err(fail_vulkan_call(Step::Pipelines))?;
        let mut contents = vec![0; layout.size];
        for (handle, &offset) in data.chunks_exact(handles.size).zip(&layout.offsets) {
            contents[offset..offset + handles.size].copy_from_slice(handle);
        }
        let usage = vk::BufferUsageFlags::SHADER_BINDING_TABLE_KHR
            | vk::BufferUsageFlags::SHADER_DEVICE_ADDRESS;
        let coherent = Memory::WithFlags(HOST_COHERENT);
        let buffer = MappedBuffer::with_bytes(&device.core, &contents, usage, coherent)?;
        let base = (buffer.buffer()).address_aligned(device_size(handles.base_alignment))?;
        let region = |span: Span| vk::StridedDeviceAddressRegionKHR {
            device_address: base + device_size(span.offset),
            stride: device_size(layout.stride),
            size: device_size(span.records * layout.stride),
        };
        Ok(Table {
            raygen: region(layout.raygen),
            miss: region(layout.miss),
            hit: region(layout.hit),
            _buffer: buffer,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Span {
    offset: usize,
    records: usize,
}

#[derive(Debug, PartialEq, Eq)]
struct TableLayout {
    stride: usize,
    offsets: Vec<usize>,
    raygen: Span,
    miss: Span,
    hit: Span,
    size: usize,
}

impl TableLayout {
    fn of(handles: Handles, groups: &[Group]) -> TableLayout {
        let stride = handles.size.next_multiple_of(handles.alignment);
        let mut layout = TableLayout {
            stride,
            offsets: Vec::with_capacity(groups.len()),
            raygen: Span::default(),
            miss: Span::default(),
            hit: Span::default(),
            size: 0,
        };
        for group in groups {
            let span = match group.region {
                Region::RayGen => &mut layout.raygen,
                Region::Miss(shader) => {
                    let index = shader.index() as usize;
                    assert_eq!(layout.miss.records, index, "{shader:?} is at its index");
                    &mut layout.miss
                }
                Region::Hit => &mut layout.hit,
            };
            if span.records == 0 {
                span.offset = layout.size.next_multiple_of(handles.base_alignment);
            } else {
                let end = span.offset + span.records * stride;
                assert_eq!(
                    end, layout.size,
                    "the groups of a region are one after the other"
                );
            }
            let offset = span.offset + span.records * stride;
            span.records += 1;
            layout.offsets.push(offset);
            layout.size = offset + stride;
        }
        layout
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_region_of_the_table_starts_at_a_multiple_of_the_base_alignment() {
        let layout = |size, alignment, base_alignment| {
            let handles = Handles {
                size,
                alignment,
                base_alignment,
            };
            TableLayout::of(handles, &PIPELINE_GROUPS)
        };
        let expected = |stride, offsets: [usize; 4], size| TableLayout {
            stride,
            offsets: offsets.into(),
            raygen: Span {
                offset: offsets[0],
                records: 1,
            },
            miss: Span {
                offset: offsets[1],
                records: 2,
            },
            hit: Span {
                offset: offsets[3],
                records: 1,
            },
            size,
        };
        assert_eq!(layout(32, 32, 64), expected(32, [0, 64, 96, 128], 160));
        assert_eq!(layout(32, 32, 32), expected(32, [0, 32, 64, 96], 128));
        assert_eq!(layout(16, 32, 64), expected(32, [0, 64, 96, 128], 160));
        assert_eq!(layout(32, 16, 128), expected(32, [0, 128, 160, 256], 288));
    }

    #[test]
    #[should_panic(expected = "is at its index")]
    fn a_miss_shader_away_from_its_index_is_refused() {
        let miss = |shader| Group {
            region: Region::Miss(shader),
            code: &[],
        };
        let handles = Handles {
            size: 32,
            alignment: 32,
            base_alignment: 64,
        };
        let _never_laid_out = TableLayout::of(
            handles,
            &[miss(MissShader::Shadow), miss(MissShader::Primary)],
        );
    }

    #[test]
    #[should_panic(expected = "one after the other")]
    fn a_region_split_by_another_is_refused() {
        let group = |region| Group { region, code: &[] };
        let handles = Handles {
            size: 32,
            alignment: 32,
            base_alignment: 64,
        };
        let groups = [
            group(Region::Hit),
            group(Region::RayGen),
            group(Region::Hit),
        ];
        let _never_laid_out = TableLayout::of(handles, &groups);
    }
}
