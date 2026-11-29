// SPDX-License-Identifier: GPL-3.0-only

use std::ffi::CStr;
use std::io::Cursor;

use ash::vk;
use ftlproxy_report::NextStep;

use crate::Failed;
use crate::error::{Step, VulkanError, fail_vulkan_call};
use crate::instance::{Instance, Physical, pointers};
use crate::owned::{Destroy, Destroyer, Owned};

pub struct Device<'i> {
    raw: ash::Device,
    queue: vk::Queue,
    family: u32,
    memory: vk::PhysicalDeviceMemoryProperties,
    buffer_usages: vk::BufferUsageFlags,
    instance: &'i Instance,
}

impl<'i> Device<'i> {
    /// # Errors
    ///
    /// Fails when creating the device fails.
    pub fn new(physical: &Physical<'i>) -> Result<Device<'i>, VulkanError> {
        // SAFETY: `with_request` is an `unsafe fn`. As it requires, the request names no feature
        // and no buffer usage.
        unsafe { Device::with_request(physical, DeviceRequest::default()) }
    }

    /// # Safety
    ///
    /// The features of the request are a valid chain of feature structures of the core of Vulkan
    /// or of the extensions of the request, without the structure of the features of Vulkan 1.3,
    /// which the request stores separately. The buffer usages of the request are usages that those
    /// extensions and features bring.
    ///
    /// # Errors
    ///
    /// Fails when creating the device fails.
    pub unsafe fn with_request(
        physical: &Physical<'i>,
        request: DeviceRequest<'_>,
    ) -> Result<Device<'i>, VulkanError> {
        let instance = physical.instance();
        let (handle, family) = (physical.handle(), physical.family());
        let queues = [vk::DeviceQueueCreateInfo::default()
            .queue_family_index(family)
            .queue_priorities(&[1.0])];
        let extensions = pointers(request.extensions);
        let mut vulkan13 = request.vulkan13.synchronization2(true);
        let mut info = vk::DeviceCreateInfo::default()
            .queue_create_infos(&queues)
            .enabled_extension_names(&extensions)
            .push_next(&mut vulkan13);
        if let Some(features) = request.features {
            info = info.push_next(features);
        }
        // SAFETY: ash declares vkCreateDevice only as an `unsafe fn`. As the call requires, the
        // instance lists the physical device, since `Physical` borrows the instance that selected
        // it, the queue family is one of the physical device, the chain contains the features of
        // Vulkan 1.3 once, beside the chain of the other features, which the caller guarantees,
        // and the create info and what it points to are valid until the call returns.
        let created = unsafe { instance.raw().create_device(handle, &info, None) };
        let raw = created.map_err(|result| VulkanError::Call {
            step: Step::Device,
            result,
        })?;
        // SAFETY: ash declares vkGetPhysicalDeviceMemoryProperties only as an `unsafe fn`. As the
        // call requires, the instance lists the physical device.
        let memory = unsafe { instance.raw().get_physical_device_memory_properties(handle) };
        // SAFETY: ash declares vkGetDeviceQueue only as an `unsafe fn`. As the call requires, the
        // device was created with one queue of the family.
        let queue = unsafe { raw.get_device_queue(family, 0) };
        Ok(Device {
            raw,
            queue,
            family,
            memory,
            buffer_usages: CORE_BUFFER_USAGES | request.buffer_usages,
            instance,
        })
    }

    #[must_use]
    pub fn raw(&self) -> &ash::Device {
        &self.raw
    }

    #[must_use]
    pub fn instance(&self) -> &'i Instance {
        self.instance
    }

    #[must_use]
    pub fn queue(&self) -> vk::Queue {
        self.queue
    }

    #[must_use]
    pub fn family(&self) -> u32 {
        self.family
    }

    #[must_use]
    pub fn memory_properties(&self) -> &vk::PhysicalDeviceMemoryProperties {
        &self.memory
    }

    pub(crate) fn buffer_usages(&self) -> vk::BufferUsageFlags {
        self.buffer_usages
    }

    #[must_use]
    pub fn is_busy(&self) -> bool {
        self.instance.is_busy()
    }

    /// # Safety
    ///
    /// The device created the object, and nothing else destroys it.
    ///
    /// # Errors
    ///
    /// Fails when `created` holds the result of a failed call.
    pub unsafe fn own<'d, S, H>(
        &'d self,
        step: S,
        created: Result<H, vk::Result>,
    ) -> Result<Owned<'d, H>, Failed<S>>
    where
        S: NextStep,
        H: Destroy<Device<'d>>,
    {
        let handle = created.map_err(fail_vulkan_call(step))?;
        // SAFETY: `Owned::new` is an `unsafe fn`. As it requires, the caller guarantees that the
        // device created the object and that nothing else destroys it.
        Ok(unsafe { Owned::new(self, handle) })
    }

    /// # Errors
    ///
    /// Fails as [`Device::run_with_semaphores`].
    pub fn run<S: NextStep + Copy>(
        &self,
        step: S,
        record: impl FnOnce(vk::CommandBuffer),
    ) -> Result<(), Failed<S>> {
        // SAFETY: `run_with_semaphores` is an `unsafe fn`. As it requires of semaphores, there are
        // none.
        unsafe { self.run_with_semaphores(step, Semaphores::default(), record) }
    }

    /// # Safety
    ///
    /// The semaphores belong to the device, and a signal of each semaphore that the submission
    /// waits for is submitted before it, or pending.
    ///
    /// # Errors
    ///
    /// Fails when a call to record, submit or wait fails.
    pub unsafe fn run_with_semaphores<S: NextStep + Copy>(
        &self,
        step: S,
        semaphores: Semaphores<'_>,
        record: impl FnOnce(vk::CommandBuffer),
    ) -> Result<(), Failed<S>> {
        let raw = &self.raw;
        let pool = vk::CommandPoolCreateInfo::default().queue_family_index(self.family);
        // SAFETY: ash declares vkCreateCommandPool only as an `unsafe fn`. As the call requires,
        // the queue family is the one of the device, and the info is valid until the call returns.
        let created = unsafe { raw.create_command_pool(&pool, None) };
        // SAFETY: `own` is an `unsafe fn`. As it requires, the device created the pool, and only
        // the owner destroys it.
        let pool = unsafe { self.own(step, created) }?;
        let allocate = vk::CommandBufferAllocateInfo::default()
            .command_pool(pool.handle())
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(1);
        // SAFETY: ash declares vkAllocateCommandBuffers only as an `unsafe fn`. As the call
        // requires, the pool belongs to the device, and the info is valid until the call returns.
        // The command buffer is freed with its pool.
        let allocated = unsafe { raw.allocate_command_buffers(&allocate) };
        let commands = allocated.map_err(fail_vulkan_call(step))?[0];
        let begin = vk::CommandBufferBeginInfo::default()
            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        // SAFETY: ash declares vkBeginCommandBuffer only as an `unsafe fn`. As the call requires,
        // the command buffer is new and so not recording, and the info is valid until the call
        // returns.
        unsafe { raw.begin_command_buffer(commands, &begin) }.map_err(fail_vulkan_call(step))?;
        record(commands);
        // SAFETY: ash declares vkEndCommandBuffer only as an `unsafe fn`. As the call requires,
        // the command buffer is recording.
        unsafe { raw.end_command_buffer(commands) }.map_err(fail_vulkan_call(step))?;
        // SAFETY: ash declares vkCreateFence only as an `unsafe fn`. As the call requires, the
        // info is valid until the call returns.
        let created = unsafe { raw.create_fence(&vk::FenceCreateInfo::default(), None) };
        // SAFETY: `own` is an `unsafe fn`. As it requires, the device created the fence, and only
        // the owner destroys it.
        let fence = unsafe { self.own(step, created) }?;
        let buffers = [vk::CommandBufferSubmitInfo::default().command_buffer(commands)];
        let submit = vk::SubmitInfo2::default()
            .wait_semaphore_infos(semaphores.waits)
            .command_buffer_infos(&buffers)
            .signal_semaphore_infos(semaphores.signals);
        // SAFETY: ash declares vkQueueSubmit2 only as an `unsafe fn`. As the call requires, the
        // device has synchronization2, the queue, the command buffer and the fence belong to the
        // device, the command buffer is executable, the fence is unsignaled, the caller guarantees
        // the semaphores, and the info and what it points to are valid until the call returns. The
        // objects used by the commands outlive this call, which waits until their work completed
        // or else waits until the device is idle or marks the device busy.
        let submitted = unsafe { raw.queue_submit2(self.queue, &[submit], fence.handle()) };
        let completed = submitted.and_then(|()| {
            // SAFETY: ash declares vkWaitForFences only as an `unsafe fn`. As the call requires,
            // the fence belongs to the device.
            unsafe { raw.wait_for_fences(&[fence.handle()], true, u64::MAX) }
        });
        if completed.is_err() {
            let _later_failure = self.settle();
        }
        completed.map_err(fail_vulkan_call(step))
    }

    /// # Errors
    ///
    /// Fails when the wait fails.
    pub fn wait_idle<S: NextStep>(&self, step: S) -> Result<(), Failed<S>> {
        self.settle().map_err(fail_vulkan_call(step))
    }

    /// # Safety
    ///
    /// `commands` is a command buffer of the device that is recording.
    pub unsafe fn record_barrier(&self, commands: vk::CommandBuffer, from: Access, to: Access) {
        let barriers = [vk::MemoryBarrier2::default()
            .src_stage_mask(from.stages)
            .src_access_mask(from.access)
            .dst_stage_mask(to.stages)
            .dst_access_mask(to.access)];
        let dependency = vk::DependencyInfo::default().memory_barriers(&barriers);
        // SAFETY: ash declares vkCmdPipelineBarrier2 only as an `unsafe fn`. As the call requires,
        // the device has synchronization2, the caller guarantees that the command buffer belongs to
        // the device and is recording, and the info and the barrier are valid until the call
        // returns.
        unsafe { self.raw.cmd_pipeline_barrier2(commands, &dependency) };
    }

    /// # Errors
    ///
    /// Fails when `code` is not a sequence of 32-bit words, or when creating the module fails.
    pub fn create_shader<S: NextStep + Copy>(
        &self,
        step: S,
        code: &[u8],
    ) -> Result<Owned<'_, vk::ShaderModule>, Failed<S>> {
        let code = ash::util::read_spv(&mut Cursor::new(code))
            .map_err(|error| Failed::of_error(step, None, &error))?;
        let info = vk::ShaderModuleCreateInfo::default().code(&code);
        // SAFETY: ash declares vkCreateShaderModule only as an `unsafe fn`. As the call requires,
        // the info and the code are valid until the call returns.
        let created = unsafe { self.raw.create_shader_module(&info, None) };
        // SAFETY: `own` is an `unsafe fn`. As it requires, the device created the module, and only
        // the owner destroys it.
        unsafe { self.own(step, created) }
    }

    /// # Safety
    ///
    /// `image` belongs to the device, has `format`, and lives until the view drops.
    ///
    /// # Errors
    ///
    /// Fails when creating the view fails.
    pub unsafe fn create_image_view(
        &self,
        image: vk::Image,
        format: vk::Format,
        aspect: vk::ImageAspectFlags,
    ) -> Result<Owned<'_, vk::ImageView>, VulkanError> {
        let info = vk::ImageViewCreateInfo::default()
            .image(image)
            .view_type(vk::ImageViewType::TYPE_2D)
            .format(format)
            .subresource_range(
                vk::ImageSubresourceRange::default()
                    .aspect_mask(aspect)
                    .level_count(1)
                    .layer_count(1),
            );
        // SAFETY: ash declares vkCreateImageView only as an `unsafe fn`. As the call requires, the
        // caller guarantees that the image belongs to the device and has the format, and the info
        // is valid until the call returns.
        let created = unsafe { self.raw.create_image_view(&info, None) };
        let view = created.map_err(|result| VulkanError::Call {
            step: Step::Resources,
            result,
        })?;
        // SAFETY: `Owned::new` is an `unsafe fn`. As it requires, the device created the view, and
        // only the owner destroys it.
        Ok(unsafe { Owned::new(self, view) })
    }

    fn settle(&self) -> Result<(), vk::Result> {
        // SAFETY: ash declares vkDeviceWaitIdle only as an `unsafe fn`. As the call requires, no
        // other thread uses the queue of the device, since the device is neither `Send` nor
        // `Sync`.
        let idle = unsafe { self.raw.device_wait_idle() };
        if idle.is_err() {
            self.instance.leave_busy();
        }
        idle
    }
}

impl Destroyer for Device<'_> {
    fn device(&self) -> &Device<'_> {
        self
    }
}

impl Drop for Device<'_> {
    fn drop(&mut self) {
        if !self.is_busy() {
            // SAFETY: ash declares vkDestroyDevice only as an `unsafe fn`. As the call requires,
            // every object of the device is destroyed, since each owner borrows the device and so
            // dropped before, and the device has finished its work, since it is not busy.
            unsafe { self.raw.destroy_device(None) };
        }
    }
}

crate::destroy! {
    Device<'i> {
        vk::Buffer => raw.destroy_buffer,
        vk::DeviceMemory => raw.free_memory,
        vk::Image => raw.destroy_image,
        vk::ImageView => raw.destroy_image_view,
        vk::Sampler => raw.destroy_sampler,
        vk::Semaphore => raw.destroy_semaphore,
        vk::ShaderModule => raw.destroy_shader_module,
        vk::DescriptorSetLayout => raw.destroy_descriptor_set_layout,
        vk::PipelineLayout => raw.destroy_pipeline_layout,
        vk::Pipeline => raw.destroy_pipeline,
        vk::DescriptorPool => raw.destroy_descriptor_pool,
        vk::CommandPool => raw.destroy_command_pool,
        vk::Fence => raw.destroy_fence,
    }
}

const CORE_BUFFER_USAGES: vk::BufferUsageFlags = vk::BufferUsageFlags::from_raw(
    vk::BufferUsageFlags::TRANSFER_SRC.as_raw()
        | vk::BufferUsageFlags::TRANSFER_DST.as_raw()
        | vk::BufferUsageFlags::UNIFORM_TEXEL_BUFFER.as_raw()
        | vk::BufferUsageFlags::STORAGE_TEXEL_BUFFER.as_raw()
        | vk::BufferUsageFlags::UNIFORM_BUFFER.as_raw()
        | vk::BufferUsageFlags::STORAGE_BUFFER.as_raw()
        | vk::BufferUsageFlags::INDEX_BUFFER.as_raw()
        | vk::BufferUsageFlags::VERTEX_BUFFER.as_raw()
        | vk::BufferUsageFlags::INDIRECT_BUFFER.as_raw(),
);

#[derive(Default)]
pub struct DeviceRequest<'a> {
    pub extensions: &'a [&'a CStr],
    pub vulkan13: vk::PhysicalDeviceVulkan13Features<'static>,
    pub features: Option<&'a mut vk::PhysicalDeviceFeatures2<'a>>,
    pub buffer_usages: vk::BufferUsageFlags,
}

#[derive(Clone, Copy)]
pub struct Access {
    pub stages: vk::PipelineStageFlags2,
    pub access: vk::AccessFlags2,
}

impl Access {
    pub const NOTHING: Access = Access {
        stages: vk::PipelineStageFlags2::NONE,
        access: vk::AccessFlags2::NONE,
    };

    pub const HOST_READ: Access = Access {
        stages: vk::PipelineStageFlags2::HOST,
        access: vk::AccessFlags2::HOST_READ,
    };
}

#[derive(Clone, Copy, Default)]
pub struct Semaphores<'a> {
    pub waits: &'a [vk::SemaphoreSubmitInfo<'a>],
    pub signals: &'a [vk::SemaphoreSubmitInfo<'a>],
}
