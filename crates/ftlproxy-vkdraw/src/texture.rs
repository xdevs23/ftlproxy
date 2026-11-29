// SPDX-License-Identifier: GPL-3.0-only

use ash::vk;
use ftlproxy_vulkan::{
    Access, Device, HOST_COHERENT, Image, MappedBuffer, Memory, Owned, fail_vulkan_call,
};

use crate::barrier::{COPY_WRITE, SAMPLE, Transition};
use crate::render::color_layers;
use crate::report::{Failed, Step};
use crate::scene::{self, TEXTURE_SIZE};

pub(crate) struct Texture<'d> {
    pub set: vk::DescriptorSet,
    _pool: Owned<'d, vk::DescriptorPool>,
    set_layout: Owned<'d, vk::DescriptorSetLayout>,
    _sampler: Owned<'d, vk::Sampler>,
    _image: Image<'d>,
}

impl<'d> Texture<'d> {
    pub(crate) fn new(device: &'d Device<'d>) -> Result<Texture<'d>, Failed> {
        let size = u32::from(TEXTURE_SIZE);
        let image = Image::new(
            device,
            vk::Extent2D {
                width: size,
                height: size,
            },
            vk::Format::R8G8B8A8_UNORM,
            vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST,
            vk::ImageAspectFlags::COLOR,
        )?;
        upload_texture(device, &image)?;
        let raw = device.raw();
        let sampler = vk::SamplerCreateInfo::default()
            .mag_filter(vk::Filter::NEAREST)
            .min_filter(vk::Filter::NEAREST)
            .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
            .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE);
        // SAFETY: ash offers vkCreateSampler only as an unsafe fn. The device is valid, and the
        // create info lives until the call returns.
        let created = unsafe { raw.create_sampler(&sampler, None) };
        // SAFETY: `own` is an `unsafe fn`. As it requires, the device created the sampler, and only
        // the owner destroys it.
        let sampler = unsafe { device.own(Step::RESOURCES, created) }?;
        let bindings = [vk::DescriptorSetLayoutBinding::default()
            .binding(0)
            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::FRAGMENT)];
        let set_layout = vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings);
        // SAFETY: ash offers vkCreateDescriptorSetLayout only as an unsafe fn. The device is
        // valid, and the create info and its bindings live until the call returns.
        let created = unsafe { raw.create_descriptor_set_layout(&set_layout, None) };
        // SAFETY: `own` is an `unsafe fn`. As it requires, the device created the layout, and only
        // the owner destroys it.
        let set_layout = unsafe { device.own(Step::RESOURCES, created) }?;
        let sizes = [vk::DescriptorPoolSize::default()
            .ty(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            .descriptor_count(1)];
        let pool = vk::DescriptorPoolCreateInfo::default()
            .max_sets(1)
            .pool_sizes(&sizes);
        // SAFETY: ash offers vkCreateDescriptorPool only as an unsafe fn. The device is valid,
        // and the create info and its sizes live until the call returns.
        let created = unsafe { raw.create_descriptor_pool(&pool, None) };
        // SAFETY: `own` is an `unsafe fn`. As it requires, the device created the pool, and only
        // the owner destroys it.
        let pool = unsafe { device.own(Step::RESOURCES, created) }?;
        let set_layouts = [set_layout.handle()];
        let allocate = vk::DescriptorSetAllocateInfo::default()
            .descriptor_pool(pool.handle())
            .set_layouts(&set_layouts);
        // SAFETY: ash offers vkAllocateDescriptorSets only as an unsafe fn. The pool and the set
        // layout belong to the device, and the pool has room for the set, which is freed with it.
        let allocated = unsafe { raw.allocate_descriptor_sets(&allocate) };
        let set = allocated.map_err(fail_vulkan_call(Step::RESOURCES))?[0];
        let images = [vk::DescriptorImageInfo::default()
            .sampler(sampler.handle())
            .image_view(image.view())
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let write = vk::WriteDescriptorSet::default()
            .dst_set(set)
            .dst_binding(0)
            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            .image_info(&images);
        // SAFETY: ash offers vkUpdateDescriptorSets only as an unsafe fn. The set, the sampler and
        // the view belong to the device, the binding is the combined image sampler of the set
        // layout, and no commands use the set yet.
        unsafe { raw.update_descriptor_sets(&[write], &[]) };
        Ok(Texture {
            set,
            _pool: pool,
            set_layout,
            _sampler: sampler,
            _image: image,
        })
    }

    pub(crate) fn set_layout(&self) -> vk::DescriptorSetLayout {
        self.set_layout.handle()
    }
}

fn upload_texture(device: &Device<'_>, image: &Image<'_>) -> Result<(), Failed> {
    let texels = scene::texture();
    let staging = MappedBuffer::with_bytes(
        device,
        &texels,
        vk::BufferUsageFlags::TRANSFER_SRC,
        Memory::WithFlags(HOST_COHERENT),
    )?;
    let region = vk::BufferImageCopy::default()
        .image_subresource(color_layers())
        .image_extent(vk::Extent3D {
            width: TEXTURE_SIZE.into(),
            height: TEXTURE_SIZE.into(),
            depth: 1,
        });
    let transition = |from, to, before, after| {
        [Transition {
            image: image.handle(),
            aspect: vk::ImageAspectFlags::COLOR,
            from,
            to,
            before,
            after,
        }
        .barrier()]
    };
    let to_copy = transition(
        vk::ImageLayout::UNDEFINED,
        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
        Access::NOTHING,
        COPY_WRITE,
    );
    let to_sample = transition(
        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        COPY_WRITE,
        SAMPLE,
    );
    let to_copy = vk::DependencyInfo::default().image_memory_barriers(&to_copy);
    let to_sample = vk::DependencyInfo::default().image_memory_barriers(&to_sample);
    let destination = vk::ImageLayout::TRANSFER_DST_OPTIMAL;
    let raw = device.raw();
    device.run(Step::Upload, |commands| {
        // SAFETY: in each block below, ash offers the command only as an unsafe fn. The command
        // buffer is recording, the device has synchronization2, and the buffer and the image belong
        // to the device and live until the commands completed, because `run` waits for them.
        // SAFETY: as above.
        unsafe { raw.cmd_pipeline_barrier2(commands, &to_copy) };
        // SAFETY: as above, the image is in the layout of the copy, and the buffer has every
        // texel of the image.
        unsafe {
            raw.cmd_copy_buffer_to_image(
                commands,
                staging.buffer().handle(),
                image.handle(),
                destination,
                &[region],
            );
        }
        // SAFETY: as above.
        unsafe { raw.cmd_pipeline_barrier2(commands, &to_sample) };
    })
}
