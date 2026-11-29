// SPDX-License-Identifier: GPL-3.0-only

use std::num::NonZeroU64;
use std::ptr::NonNull;

use ash::vk;

use crate::device::Device;
use crate::error::{Step, VulkanError};
use crate::owned::Owned;

pub const HOST_COHERENT: vk::MemoryPropertyFlags = vk::MemoryPropertyFlags::from_raw(
    vk::MemoryPropertyFlags::HOST_VISIBLE.as_raw()
        | vk::MemoryPropertyFlags::HOST_COHERENT.as_raw(),
);

#[derive(Clone, Copy, Debug)]
pub enum Memory {
    WithFlags(vk::MemoryPropertyFlags),
    Type(u32),
}

pub struct Buffer<'d> {
    handle: Owned<'d, vk::Buffer>,
    memory: Owned<'d, vk::DeviceMemory>,
    type_index: u32,
    address: Option<vk::DeviceAddress>,
}

impl<'d> Buffer<'d> {
    /// # Errors
    ///
    /// Fails when the device does not support `usage`, when `memory` is not allowed for the
    /// buffer, or when creating the buffer, or allocating or binding its memory, fails.
    pub fn new(
        device: &'d Device<'d>,
        size: NonZeroU64,
        usage: vk::BufferUsageFlags,
        memory: Memory,
    ) -> Result<Buffer<'d>, VulkanError> {
        let raw = device.raw();
        let failed = |result| VulkanError::Call {
            step: Step::Resources,
            result,
        };
        let info = buffer_info(device, size, usage)?;
        let addressed = usage.contains(vk::BufferUsageFlags::SHADER_DEVICE_ADDRESS);
        // SAFETY: ash declares vkCreateBuffer only as an `unsafe fn`. As the call requires, the
        // info is valid until the call returns, its size is not 0, and the device supports its
        // usage.
        let created = unsafe { raw.create_buffer(&info, None) }.map_err(failed)?;
        // SAFETY: `Owned::new` is an `unsafe fn`. As it requires, the device created the buffer,
        // and only the owner destroys it.
        let handle = unsafe { Owned::new(device, created) };
        // SAFETY: ash declares vkGetBufferMemoryRequirements only as an `unsafe fn`. As the call
        // requires, the buffer belongs to the device.
        let requirements = unsafe { raw.get_buffer_memory_requirements(handle.handle()) };
        let type_index = find_buffer_memory_type(device, requirements.memory_type_bits, memory)
            .ok_or(VulkanError::MemoryType { usage, memory })?;
        let mut flags = vk::MemoryAllocateFlagsInfo::default();
        let mut allocate = vk::MemoryAllocateInfo::default()
            .allocation_size(requirements.size)
            .memory_type_index(type_index);
        if addressed {
            flags = flags.flags(vk::MemoryAllocateFlags::DEVICE_ADDRESS);
            allocate = allocate.push_next(&mut flags);
        }
        // SAFETY: ash declares vkAllocateMemory only as an `unsafe fn`. As the call requires, the
        // memory type is one of the physical device of the device, the flag of device addresses
        // is set only for a buffer with their usage, which the device supports, and the info and
        // what it points to are valid until the call returns.
        let allocated = unsafe { raw.allocate_memory(&allocate, None) }.map_err(failed)?;
        // SAFETY: `Owned::new` is an `unsafe fn`. As it requires, the device allocated the
        // memory, and only the owner frees it.
        let allocation = unsafe { Owned::new(device, allocated) };
        // SAFETY: ash declares vkBindBufferMemory only as an `unsafe fn`. As the call requires,
        // the buffer and the memory belong to the device, the buffer is not yet bound to memory,
        // and the memory is of a type allowed for the buffer and has the size required by the
        // buffer.
        unsafe { raw.bind_buffer_memory(handle.handle(), allocation.handle(), 0) }
            .map_err(failed)?;
        let address = addressed.then(|| {
            let info = vk::BufferDeviceAddressInfo::default().buffer(handle.handle());
            // SAFETY: ash declares vkGetBufferDeviceAddress only as an `unsafe fn`. As the call
            // requires, the buffer belongs to the device, has the usage of device addresses, which
            // the device supports, and is bound to memory allocated with the flag of device
            // addresses.
            unsafe { raw.get_buffer_device_address(&info) }
        });
        Ok(Buffer {
            handle,
            memory: allocation,
            type_index,
            address,
        })
    }

    /// # Errors
    ///
    /// Fails when the device does not support `usage`.
    pub fn memory_types(
        device: &Device<'_>,
        size: NonZeroU64,
        usage: vk::BufferUsageFlags,
    ) -> Result<u32, VulkanError> {
        let info = buffer_info(device, size, usage)?;
        let buffer = vk::DeviceBufferMemoryRequirements::default().create_info(&info);
        let mut requirements = vk::MemoryRequirements2::default();
        // SAFETY: ash declares vkGetDeviceBufferMemoryRequirements only as an `unsafe fn`. As the
        // call requires, the device is of Vulkan 1.3, which brought the call into the core, the
        // device supports the usage of the info, and the infos are valid until the call returns.
        unsafe { (device.raw()).get_device_buffer_memory_requirements(&buffer, &mut requirements) };
        Ok(requirements.memory_requirements.memory_type_bits)
    }

    #[must_use]
    pub fn handle(&self) -> vk::Buffer {
        self.handle.handle()
    }

    /// # Errors
    ///
    /// Fails when the usage of the buffer lacks `SHADER_DEVICE_ADDRESS`, or when the address is
    /// not a multiple of `alignment`.
    pub fn address_aligned(&self, alignment: u64) -> Result<vk::DeviceAddress, VulkanError> {
        let address = self.address.ok_or(VulkanError::Unaddressed)?;
        (address.is_multiple_of(alignment))
            .then_some(address)
            .ok_or(VulkanError::Unaligned { address, alignment })
    }
}

fn buffer_info(
    device: &Device<'_>,
    size: NonZeroU64,
    usage: vk::BufferUsageFlags,
) -> Result<vk::BufferCreateInfo<'static>, VulkanError> {
    if !device.buffer_usages().contains(usage) {
        return Err(VulkanError::BufferUsage { usage });
    }
    Ok(vk::BufferCreateInfo::default()
        .size(size.get())
        .usage(usage)
        .sharing_mode(vk::SharingMode::EXCLUSIVE))
}

fn find_buffer_memory_type(device: &Device<'_>, allowed: u32, memory: Memory) -> Option<u32> {
    match memory {
        Memory::WithFlags(flags) => find_memory_type(device.memory_properties(), allowed, |has| {
            has.contains(flags)
        }),
        Memory::Type(index) => (1_u32.checked_shl(index))
            .is_some_and(|bit| allowed & bit != 0)
            .then_some(index),
    }
}

pub fn find_memory_type(
    properties: &vk::PhysicalDeviceMemoryProperties,
    allowed: u32,
    wanted: impl Fn(vk::MemoryPropertyFlags) -> bool,
) -> Option<u32> {
    (0..)
        .zip(properties.memory_types_as_slice())
        .find(|(index, memory)| allowed & (1 << index) != 0 && wanted(memory.property_flags))
        .map(|(index, _)| index)
}

pub struct MappedBuffer<'d> {
    buffer: Buffer<'d>,
    bytes: NonNull<u8>,
    len: usize,
}

impl<'d> MappedBuffer<'d> {
    /// # Errors
    ///
    /// Fails as [`Buffer::new`] does, when `memory` is not host coherent, when `size` does not
    /// fit the address space of the CPU, or when mapping the memory fails.
    pub fn new(
        device: &'d Device<'d>,
        size: NonZeroU64,
        usage: vk::BufferUsageFlags,
        memory: Memory,
    ) -> Result<MappedBuffer<'d>, VulkanError> {
        let len = usize::try_from(size.get()).map_err(|_| VulkanError::Unmappable { size })?;
        let buffer = Buffer::new(device, size, usage, memory)?;
        let type_index = buffer.type_index;
        let types = device.memory_properties().memory_types_as_slice();
        if !(types.get(type_index as usize))
            .is_some_and(|memory| memory.property_flags.contains(HOST_COHERENT))
        {
            return Err(VulkanError::NotHostCoherent { type_index });
        }
        let flags = vk::MemoryMapFlags::empty();
        let memory = buffer.memory.handle();
        // SAFETY: ash declares vkMapMemory only as an `unsafe fn`. As the call requires, the
        // memory belongs to the device, is of a type that the CPU can map, and is not yet mapped.
        let mapped = unsafe { (device.raw()).map_memory(memory, 0, vk::WHOLE_SIZE, flags) };
        let mapped = mapped.map_err(|result| VulkanError::Call {
            step: Step::Resources,
            result,
        })?;
        let bytes = NonNull::new(mapped.cast()).ok_or(VulkanError::NullMapping)?;
        // SAFETY: `NonNull::write_bytes` is an `unsafe fn`. As it requires, the mapping is valid
        // for writes of the `len` bytes of the buffer, since it covers the whole memory, which has
        // at least the size of the buffer, and work of the device does not use them yet. Writing
        // them initializes them for the slices of `bytes` and `bytes_mut`.
        unsafe { bytes.write_bytes(0xff, len) };
        Ok(MappedBuffer { buffer, bytes, len })
    }

    /// # Errors
    ///
    /// Fails when `contents` is empty, and as [`MappedBuffer::new`] does.
    pub fn with_bytes(
        device: &'d Device<'d>,
        contents: &[u8],
        usage: vk::BufferUsageFlags,
        memory: Memory,
    ) -> Result<MappedBuffer<'d>, VulkanError> {
        let size = NonZeroU64::new(device_size(contents.len())).ok_or(VulkanError::EmptyBuffer)?;
        let mut buffer = MappedBuffer::new(device, size, usage, memory)?;
        buffer.bytes_mut().copy_from_slice(contents);
        Ok(buffer)
    }

    #[must_use]
    pub fn buffer(&self) -> &Buffer<'d> {
        &self.buffer
    }

    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        self.assert_idle();
        // SAFETY: `slice::from_raw_parts` is an `unsafe fn`. As it requires, the mapping has `len`
        // initialized bytes and lives as long as the memory, which `self` owns. Work of the device
        // writes them only within `Device::run`, which returns once the work completed, and the
        // memory is host coherent, so the CPU reads what the work wrote.
        unsafe { std::slice::from_raw_parts(self.bytes.as_ptr(), self.len) }
    }

    pub fn bytes_mut(&mut self) -> &mut [u8] {
        self.assert_idle();
        // SAFETY: as in `bytes`, and `&mut self` makes this the only view of the bytes.
        unsafe { std::slice::from_raw_parts_mut(self.bytes.as_ptr(), self.len) }
    }

    fn assert_idle(&self) {
        assert!(
            !self.buffer.memory.is_busy(),
            "work of the device may still use the buffer"
        );
    }
}

pub struct Image<'d> {
    view: Owned<'d, vk::ImageView>,
    handle: Owned<'d, vk::Image>,
    _memory: Owned<'d, vk::DeviceMemory>,
}

impl<'d> Image<'d> {
    /// # Errors
    ///
    /// Fails when no device-local memory type is allowed for the image, or when creating the
    /// image, allocating or binding its memory, or creating its view fails.
    pub fn new(
        device: &'d Device<'d>,
        extent: vk::Extent2D,
        format: vk::Format,
        usage: vk::ImageUsageFlags,
        aspect: vk::ImageAspectFlags,
    ) -> Result<Image<'d>, VulkanError> {
        let raw = device.raw();
        let failed = |result| VulkanError::Call {
            step: Step::Resources,
            result,
        };
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
            .extent(extent.into())
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        // SAFETY: ash declares vkCreateImage only as an `unsafe fn`. As the call requires, the
        // info is valid until the call returns.
        let created = unsafe { raw.create_image(&info, None) }.map_err(failed)?;
        // SAFETY: `Owned::new` is an `unsafe fn`. As it requires, the device created the image,
        // and only the owner destroys it.
        let handle = unsafe { Owned::new(device, created) };
        // SAFETY: ash declares vkGetImageMemoryRequirements only as an `unsafe fn`. As the call
        // requires, the image belongs to the device.
        let requirements = unsafe { raw.get_image_memory_requirements(handle.handle()) };
        let local = vk::MemoryPropertyFlags::DEVICE_LOCAL;
        let type_index = find_memory_type(
            device.memory_properties(),
            requirements.memory_type_bits,
            |flags| flags.contains(local),
        )
        .ok_or(VulkanError::ImageMemoryType { usage })?;
        let allocate = vk::MemoryAllocateInfo::default()
            .allocation_size(requirements.size)
            .memory_type_index(type_index);
        // SAFETY: ash declares vkAllocateMemory only as an `unsafe fn`. As the call requires, the
        // memory type is one of the physical device of the device, and the info is valid until
        // the call returns.
        let allocated = unsafe { raw.allocate_memory(&allocate, None) }.map_err(failed)?;
        // SAFETY: `Owned::new` is an `unsafe fn`. As it requires, the device allocated the
        // memory, and only the owner frees it.
        let memory = unsafe { Owned::new(device, allocated) };
        // SAFETY: ash declares vkBindImageMemory only as an `unsafe fn`. As the call requires, the
        // image and the memory belong to the device, the image is not yet bound to memory, and the
        // memory is of a type allowed for the image and has the size required by the image.
        unsafe { raw.bind_image_memory(handle.handle(), memory.handle(), 0) }.map_err(failed)?;
        // SAFETY: `create_image_view` is an `unsafe fn`. As it requires, the image belongs to the
        // device, has the format, and lives until the view drops, which drops first.
        let view = unsafe { device.create_image_view(handle.handle(), format, aspect) }?;
        Ok(Image {
            view,
            handle,
            _memory: memory,
        })
    }

    #[must_use]
    pub fn handle(&self) -> vk::Image {
        self.handle.handle()
    }

    #[must_use]
    pub fn view(&self) -> vk::ImageView {
        self.view.handle()
    }
}

pub(crate) fn device_size(len: usize) -> vk::DeviceSize {
    vk::DeviceSize::try_from(len).expect("a usize fits a u64 on every target of Rust")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_allowed_memory_type_with_the_wanted_flags_is_found() {
        let local = vk::MemoryPropertyFlags::DEVICE_LOCAL;
        let mut properties = vk::PhysicalDeviceMemoryProperties {
            memory_type_count: 3,
            ..Default::default()
        };
        properties.memory_types[0].property_flags = local;
        properties.memory_types[1].property_flags = HOST_COHERENT;
        properties.memory_types[2].property_flags = HOST_COHERENT | local;
        let coherent = |flags: vk::MemoryPropertyFlags| flags.contains(HOST_COHERENT);
        let device_local = |flags: vk::MemoryPropertyFlags| flags.contains(local);
        assert_eq!(find_memory_type(&properties, 0b111, coherent), Some(1));
        assert_eq!(find_memory_type(&properties, 0b101, coherent), Some(2));
        assert_eq!(find_memory_type(&properties, 0b110, device_local), Some(2));
        assert_eq!(find_memory_type(&properties, 0b010, device_local), None);
    }
}
