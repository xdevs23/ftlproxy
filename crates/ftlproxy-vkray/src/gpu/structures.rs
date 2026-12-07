// SPDX-License-Identifier: GPL-3.0-only

use std::num::NonZeroU64;

use ash::vk;
use ftlproxy_vulkan::{
    Buffer, HOST_COHERENT, MappedBuffer, Memory, Owned, VulkanError, fail_vulkan_call,
};
use zerocopy::IntoBytes;

use super::{BUILD_READ, BUILD_WRITE, RayTracingDevice, device_size};
use crate::layout;
use crate::report::{Failed, Step};
use crate::scene::{Mesh, Scene};

const BUILD_INPUT: vk::BufferUsageFlags = vk::BufferUsageFlags::from_raw(
    vk::BufferUsageFlags::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY_KHR.as_raw()
        | vk::BufferUsageFlags::SHADER_DEVICE_ADDRESS.as_raw(),
);

// The alignment of the instances read by the build of a top level, which the valid usage
// VUID-vkCmdBuildAccelerationStructuresKHR-pInfos-03715 of
// <https://registry.khronos.org/vulkan/specs/latest/man/html/vkCmdBuildAccelerationStructuresKHR.html>
// requires, checked 2026-10-27.
const INSTANCE_ALIGNMENT: u64 = 16;

const BOTTOM_LEVEL: vk::AccelerationStructureTypeKHR =
    vk::AccelerationStructureTypeKHR::BOTTOM_LEVEL;
const TOP_LEVEL: vk::AccelerationStructureTypeKHR = vk::AccelerationStructureTypeKHR::TOP_LEVEL;

const DEVICE_LOCAL: Memory = Memory::WithFlags(vk::MemoryPropertyFlags::DEVICE_LOCAL);

pub(crate) struct Structures<'d> {
    top: Structure<'d>,
    _bottoms: Vec<Structure<'d>>,
}

pub(crate) struct StructureSizes {
    pub bottom_levels: Vec<BuildSizes>,
    pub top_level: BuildSizes,
}

pub(crate) struct BuildSizes {
    pub primitives: u32,
    pub structure: u64,
    pub scratch: u64,
}

impl<'d> Structures<'d> {
    pub(crate) fn build(
        device: &'d RayTracingDevice<'d>,
        scene: &Scene,
    ) -> Result<(Structures<'d>, StructureSizes), Failed> {
        let meshes = (scene.meshes().iter())
            .map(|mesh| Triangles::new(device, mesh))
            .collect::<Result<Vec<_>, _>>()?;
        let bottoms = (meshes.iter())
            .map(|mesh| Unbuilt::new(device, BOTTOM_LEVEL, mesh.geometry, mesh.count))
            .collect::<Result<Vec<_>, _>>()?;
        let addresses: Vec<_> = (bottoms.iter())
            .map(|bottom| bottom.structure.address)
            .collect();
        let records = layout::build_instance_records(scene, &addresses);
        let instances = MappedBuffer::with_bytes(
            &device.core,
            layout::instance_bytes(&records),
            BUILD_INPUT,
            Memory::WithFlags(HOST_COHERENT),
        )?;
        let data = vk::AccelerationStructureGeometryInstancesDataKHR::default().data(
            vk::DeviceOrHostAddressConstKHR {
                device_address: instances.buffer().address_aligned(INSTANCE_ALIGNMENT)?,
            },
        );
        let geometry = vk::AccelerationStructureGeometryKHR::default()
            .geometry_type(vk::GeometryTypeKHR::INSTANCES)
            .geometry(vk::AccelerationStructureGeometryDataKHR { instances: data });
        let count = u32::try_from(records.len()).expect("fewer than 2^32 instances");
        let top = Unbuilt::new(device, TOP_LEVEL, geometry, count)?;

        device.core.run(Step::Build, |commands| {
            for bottom in &bottoms {
                // SAFETY: `Unbuilt::record` is an `unsafe fn`. As it requires, the command buffer of
                // `Device::run` belongs to the device and is recording, and the run waits until its
                // work completed, while the structure, its scratch memory and the buffers read by
                // its build live.
                unsafe { bottom.record(device, commands) };
            }
            // SAFETY: `record_barrier` is an `unsafe fn`. As it requires, the command buffer of
            // `Device::run` belongs to the device and is recording.
            unsafe { (device.core).record_barrier(commands, BUILD_WRITE, BUILD_READ) };
            // SAFETY: as for each bottom level structure.
            unsafe { top.record(device, commands) };
        })?;
        let (bottoms, bottom_levels) = bottoms.into_iter().map(Unbuilt::finish).unzip();
        let (top, top_level) = top.finish();
        let sizes = StructureSizes {
            bottom_levels,
            top_level,
        };
        Ok((
            Structures {
                top,
                _bottoms: bottoms,
            },
            sizes,
        ))
    }

    pub(crate) fn top(&self) -> vk::AccelerationStructureKHR {
        self.top.handle.handle()
    }
}

struct Structure<'d> {
    handle: Owned<'d, vk::AccelerationStructureKHR, RayTracingDevice<'d>>,
    address: vk::DeviceAddress,
    _storage: Buffer<'d>,
}

struct Triangles<'d> {
    _vertices: MappedBuffer<'d>,
    _indices: MappedBuffer<'d>,
    geometry: vk::AccelerationStructureGeometryKHR<'static>,
    count: u32,
}

impl<'d> Triangles<'d> {
    fn new(device: &'d RayTracingDevice<'d>, mesh: &Mesh) -> Result<Triangles<'d>, Failed> {
        let buffer = |contents: &[u8]| {
            let memory = Memory::WithFlags(HOST_COHERENT);
            MappedBuffer::with_bytes(&device.core, contents, BUILD_INPUT, memory)
        };
        let vertices = buffer(mesh.vertices().as_bytes())?;
        let indices = buffer(mesh.triangles().as_bytes())?;
        // The build requires the address of the vertices and of the indices to be a multiple of
        // the size of a component, a float and a u32, by the valid usages
        // VUID-vkCmdBuildAccelerationStructuresKHR-pInfos-03711 and -03712 of
        // <https://registry.khronos.org/vulkan/specs/latest/man/html/vkCmdBuildAccelerationStructuresKHR.html>,
        // checked 2026-10-27.
        let address = |buffer: &MappedBuffer| {
            let alignment = device_size(size_of::<u32>());
            let device_address = buffer.buffer().address_aligned(alignment)?;
            Ok::<_, VulkanError>(vk::DeviceOrHostAddressConstKHR { device_address })
        };
        let count =
            |len: usize| u32::try_from(len).expect("fewer than 2^32 vertices and triangles");
        let data = vk::AccelerationStructureGeometryTrianglesDataKHR::default()
            .vertex_format(vk::Format::R32G32B32_SFLOAT)
            .vertex_data(address(&vertices)?)
            .vertex_stride(device_size(size_of::<[f32; 3]>()))
            .max_vertex(count(mesh.vertices().len()).saturating_sub(1))
            .index_type(vk::IndexType::UINT32)
            .index_data(address(&indices)?);
        let geometry = vk::AccelerationStructureGeometryKHR::default()
            .geometry_type(vk::GeometryTypeKHR::TRIANGLES)
            .geometry(vk::AccelerationStructureGeometryDataKHR { triangles: data })
            .flags(vk::GeometryFlagsKHR::OPAQUE);
        Ok(Triangles {
            _vertices: vertices,
            _indices: indices,
            geometry,
            count: count(mesh.triangles().len()),
        })
    }
}

struct Unbuilt<'d> {
    structure: Structure<'d>,
    ty: vk::AccelerationStructureTypeKHR,
    geometry: vk::AccelerationStructureGeometryKHR<'static>,
    scratch: Buffer<'d>,
    sizes: BuildSizes,
}

impl<'d> Unbuilt<'d> {
    fn new(
        device: &'d RayTracingDevice<'d>,
        ty: vk::AccelerationStructureTypeKHR,
        geometry: vk::AccelerationStructureGeometryKHR<'static>,
        primitives: u32,
    ) -> Result<Unbuilt<'d>, Failed> {
        let geometries = [geometry];
        let info = build_info(ty, &geometries);
        let mut needed = vk::AccelerationStructureBuildSizesInfoKHR::default();
        let on_device = vk::AccelerationStructureBuildTypeKHR::DEVICE;
        // SAFETY: ash declares vkGetAccelerationStructureBuildSizesKHR only as an `unsafe fn`. As
        // the call requires, the device has the extension and the feature of acceleration
        // structures, there is one primitive count for the one geometry, and the infos and what
        // they point to are valid until the call returns.
        unsafe {
            (device.acceleration).get_acceleration_structure_build_sizes(
                on_device,
                &info,
                &[primitives],
                &mut needed,
            );
        }
        let size = |bytes| NonZeroU64::new(bytes).ok_or(VulkanError::EmptyBuffer);
        let storage_usage = vk::BufferUsageFlags::ACCELERATION_STRUCTURE_STORAGE_KHR
            | vk::BufferUsageFlags::SHADER_DEVICE_ADDRESS;
        let storage_size = size(needed.acceleration_structure_size)?;
        let storage = Buffer::new(&device.core, storage_size, storage_usage, DEVICE_LOCAL)?;
        let scratch_usage =
            vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::SHADER_DEVICE_ADDRESS;
        let scratch_size = size(needed.build_scratch_size)?;
        let scratch = Buffer::new(&device.core, scratch_size, scratch_usage, DEVICE_LOCAL)?;
        let _: vk::DeviceAddress = scratch.address_aligned(device.scratch_alignment)?;
        let create = vk::AccelerationStructureCreateInfoKHR::default()
            .buffer(storage.handle())
            .size(needed.acceleration_structure_size)
            .ty(ty);
        // SAFETY: ash declares vkCreateAccelerationStructureKHR only as an `unsafe fn`. As the
        // call requires, the device has the feature of acceleration structures, the buffer belongs
        // to the device, has the usage of the storage of a structure and its size, and the info is
        // valid until the call returns.
        let created = unsafe { (device.acceleration).create_acceleration_structure(&create, None) };
        let created = created.map_err(fail_vulkan_call(Step::Build))?;
        // SAFETY: `Owned::new` is an `unsafe fn`. As it requires, the device created the
        // structure, and only the owner destroys it.
        let handle = unsafe { Owned::new(device, created) };
        let addressed = vk::AccelerationStructureDeviceAddressInfoKHR::default()
            .acceleration_structure(handle.handle());
        // SAFETY: ash declares vkGetAccelerationStructureDeviceAddressKHR only as an `unsafe fn`.
        // As the call requires, the device has the feature of acceleration structures, the
        // structure belongs to the device and lies in a buffer with the usage of device addresses,
        // and the info is valid until the call returns.
        let address =
            unsafe { (device.acceleration).get_acceleration_structure_device_address(&addressed) };
        Ok(Unbuilt {
            structure: Structure {
                handle,
                address,
                _storage: storage,
            },
            ty,
            geometry,
            scratch,
            sizes: BuildSizes {
                primitives,
                structure: needed.acceleration_structure_size,
                scratch: needed.build_scratch_size,
            },
        })
    }

    /// # Safety
    ///
    /// `commands` is a command buffer of `device` that is recording, and its work completes before
    /// the structure, its scratch memory and the buffers to which `geometry` points drop.
    unsafe fn record(&self, device: &RayTracingDevice<'_>, commands: vk::CommandBuffer) {
        let geometries = [self.geometry];
        let scratch = self.scratch.address_aligned(device.scratch_alignment);
        let info = build_info(self.ty, &geometries)
            .dst_acceleration_structure(self.structure.handle.handle())
            .scratch_data(vk::DeviceOrHostAddressKHR {
                device_address: scratch.expect("`Unbuilt::new` checked the scratch address"),
            });
        let ranges = [vk::AccelerationStructureBuildRangeInfoKHR::default()
            .primitive_count(self.sizes.primitives)];
        // SAFETY: ash declares vkCmdBuildAccelerationStructuresKHR only as an `unsafe fn`. As the
        // call requires, the caller guarantees the use of the command buffer and of the buffers,
        // the scratch memory is aligned, and the infos and what they point to are valid until the
        // call returns.
        unsafe {
            (device.acceleration).cmd_build_acceleration_structures(commands, &[info], &[&ranges]);
        }
    }

    fn finish(self) -> (Structure<'d>, BuildSizes) {
        (self.structure, self.sizes)
    }
}

fn build_info<'a>(
    ty: vk::AccelerationStructureTypeKHR,
    geometries: &'a [vk::AccelerationStructureGeometryKHR<'a>],
) -> vk::AccelerationStructureBuildGeometryInfoKHR<'a> {
    vk::AccelerationStructureBuildGeometryInfoKHR::default()
        .ty(ty)
        .flags(vk::BuildAccelerationStructureFlagsKHR::PREFER_FAST_TRACE)
        .mode(vk::BuildAccelerationStructureModeKHR::BUILD)
        .geometries(geometries)
}
