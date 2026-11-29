// SPDX-License-Identifier: GPL-3.0-only

use std::ffi::CStr;
use std::num::NonZeroU64;

use ash::vk;
use ftlproxy_vulkan::{
    Access, Device, DeviceRequest, HOST_COHERENT, Image, MappedBuffer, Memory, Physical, Semaphores,
};
use serde::Serialize;
use zerocopy::IntoBytes;

use crate::barrier::{COLOR_OUTPUT, COLOR_WRITE, COPY_READ, DEPTH_WRITE, Transition};
use crate::picture::Picture;
use crate::pipeline::{DEPTH_FORMAT, GpuVertex, Pipeline, PushConstants, check_depth_format};
use crate::report::{Failed, Step};
use crate::scene::{self, CLEAR, QUAD_VERTICES, QUADS, Quad, SIZE};
use crate::texture::Texture;

#[derive(Clone, Copy, Debug, Serialize)]
pub(crate) enum ColorFormat {
    #[serde(rename = "R8G8B8A8_UNORM")]
    Rgba,
    #[serde(rename = "B8G8R8A8_UNORM")]
    Bgra,
}

impl ColorFormat {
    pub(crate) const ALL: [ColorFormat; 2] = [ColorFormat::Rgba, ColorFormat::Bgra];

    pub(crate) fn vulkan(self) -> vk::Format {
        match self {
            ColorFormat::Rgba => vk::Format::R8G8B8A8_UNORM,
            ColorFormat::Bgra => vk::Format::B8G8R8A8_UNORM,
        }
    }

    fn picture(self, bytes: &[u8]) -> Picture {
        let size = u32::from(SIZE);
        match self {
            ColorFormat::Rgba => Picture::from_rgba(size, size, bytes),
            ColorFormat::Bgra => Picture::from_bgra(size, size, bytes),
        }
    }
}

pub(crate) fn create_device<'i>(
    physical: &Physical<'i>,
    extensions: &[&CStr],
) -> Result<Device<'i>, Failed> {
    let request = DeviceRequest {
        extensions,
        vulkan13: vk::PhysicalDeviceVulkan13Features::default().dynamic_rendering(true),
        ..DeviceRequest::default()
    };
    // SAFETY: `Device::with_request` is an `unsafe fn`. As it requires, the request has no chain
    // of other features and no buffer usage.
    unsafe { Device::with_request(physical, request) }.map_err(Failed::from)
}

fn buffer_size(bytes: usize) -> NonZeroU64 {
    (u64::try_from(bytes).ok())
        .and_then(NonZeroU64::new)
        .expect("a buffer of the scene has bytes, fewer than 2^64")
}

pub(crate) fn extent() -> vk::Extent2D {
    vk::Extent2D {
        width: SIZE.into(),
        height: SIZE.into(),
    }
}

pub(crate) fn color_layers() -> vk::ImageSubresourceLayers {
    vk::ImageSubresourceLayers::default()
        .aspect_mask(vk::ImageAspectFlags::COLOR)
        .layer_count(1)
}

pub(crate) struct Canvas {
    pub image: vk::Image,
    pub view: vk::ImageView,
    pub presentation: Option<Presentation>,
}

pub(crate) struct Presentation {
    pub acquired: vk::Semaphore,
    pub rendered: vk::Semaphore,
    pub layout: vk::ImageLayout,
}

pub(crate) struct Renderer<'d> {
    device: &'d Device<'d>,
    color: ColorFormat,
    pipeline: Pipeline<'d>,
    texture: Texture<'d>,
    depth: Image<'d>,
    vertices: MappedBuffer<'d>,
    pixels: MappedBuffer<'d>,
}

impl<'d> Renderer<'d> {
    pub(crate) fn new(
        device: &'d Device<'d>,
        physical: &Physical<'_>,
        color: ColorFormat,
    ) -> Result<Renderer<'d>, Failed> {
        check_depth_format(physical)?;
        let texture = Texture::new(device)?;
        let pipeline = Pipeline::new(device, texture.set_layout(), color.vulkan())?;
        let frame_bytes = usize::from(SIZE) * usize::from(SIZE) * 4;
        let coherent = Memory::WithFlags(HOST_COHERENT);
        Ok(Renderer {
            device,
            color,
            pipeline,
            texture,
            depth: Image::new(
                device,
                extent(),
                DEPTH_FORMAT,
                vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT,
                vk::ImageAspectFlags::DEPTH,
            )?,
            vertices: MappedBuffer::new(
                device,
                buffer_size(QUADS * QUAD_VERTICES * size_of::<GpuVertex>()),
                vk::BufferUsageFlags::VERTEX_BUFFER,
                coherent,
            )?,
            pixels: MappedBuffer::new(
                device,
                buffer_size(frame_bytes),
                vk::BufferUsageFlags::TRANSFER_DST,
                coherent,
            )?,
        })
    }

    pub(crate) fn draw_frame(&mut self, frame: u32, canvas: &Canvas) -> Result<Picture, Failed> {
        let quads = scene::quads(frame);
        let vertices: Vec<GpuVertex> = (quads.iter())
            .flat_map(Quad::vertices)
            .map(GpuVertex::from)
            .collect();
        let bytes = vertices.as_bytes();
        self.vertices.bytes_mut()[..bytes.len()].copy_from_slice(bytes);
        let waits: Vec<_> = (canvas.presentation.iter())
            .map(|presentation| {
                vk::SemaphoreSubmitInfo::default()
                    .semaphore(presentation.acquired)
                    .stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)
            })
            .collect();
        let signals: Vec<_> = (canvas.presentation.iter())
            .map(|presentation| {
                vk::SemaphoreSubmitInfo::default()
                    .semaphore(presentation.rendered)
                    .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
            })
            .collect();
        let semaphores = Semaphores {
            waits: &waits,
            signals: &signals,
        };
        let raw = self.device.raw();
        // SAFETY: `run_with_semaphores` is an `unsafe fn`. As it requires, the semaphores of the
        // presentation belong to the device, and the acquire of the image of the canvas signals the
        // semaphore that the submission waits for.
        unsafe {
            self.device
                .run_with_semaphores(Step::Draw, semaphores, |commands| {
                    self.prepare_images(raw, commands, canvas);
                    self.draw_quads(raw, commands, canvas.view, &quads);
                    self.copy_pixels(raw, commands, canvas);
                })
        }?;
        Ok(self.color.picture(self.pixels.bytes()))
    }

    fn prepare_images(&self, raw: &ash::Device, commands: vk::CommandBuffer, canvas: &Canvas) {
        let barriers = [
            Transition {
                image: canvas.image,
                aspect: vk::ImageAspectFlags::COLOR,
                from: vk::ImageLayout::UNDEFINED,
                to: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                before: COLOR_OUTPUT,
                after: COLOR_WRITE,
            }
            .barrier(),
            Transition {
                image: self.depth.handle(),
                aspect: vk::ImageAspectFlags::DEPTH,
                from: vk::ImageLayout::UNDEFINED,
                to: vk::ImageLayout::DEPTH_ATTACHMENT_OPTIMAL,
                before: Access::NOTHING,
                after: DEPTH_WRITE,
            }
            .barrier(),
        ];
        let dependency = vk::DependencyInfo::default().image_memory_barriers(&barriers);
        // SAFETY: ash offers vkCmdPipelineBarrier2 only as an unsafe fn. The command buffer is
        // recording, the device has synchronization2, and the images belong to the device.
        unsafe { raw.cmd_pipeline_barrier2(commands, &dependency) };
    }

    fn draw_quads(
        &self,
        raw: &ash::Device,
        commands: vk::CommandBuffer,
        view: vk::ImageView,
        quads: &[Quad; QUADS],
    ) {
        let clear = CLEAR.map(|channel| f32::from(channel) / 255.0);
        let color = [vk::RenderingAttachmentInfo::default()
            .image_view(view)
            .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .load_op(vk::AttachmentLoadOp::CLEAR)
            .store_op(vk::AttachmentStoreOp::STORE)
            .clear_value(vk::ClearValue {
                color: vk::ClearColorValue { float32: clear },
            })];
        let depth = vk::RenderingAttachmentInfo::default()
            .image_view(self.depth.view())
            .image_layout(vk::ImageLayout::DEPTH_ATTACHMENT_OPTIMAL)
            .load_op(vk::AttachmentLoadOp::CLEAR)
            .store_op(vk::AttachmentStoreOp::DONT_CARE)
            .clear_value(vk::ClearValue {
                depth_stencil: vk::ClearDepthStencilValue {
                    depth: 1.0,
                    stencil: 0,
                },
            });
        let area = vk::Rect2D {
            offset: vk::Offset2D::default(),
            extent: extent(),
        };
        let rendering = vk::RenderingInfo::default()
            .render_area(area)
            .layer_count(1)
            .color_attachments(&color)
            .depth_attachment(&depth);
        let viewport = vk::Viewport {
            x: 0.0,
            y: 0.0,
            width: f32::from(SIZE),
            height: f32::from(SIZE),
            min_depth: 0.0,
            max_depth: 1.0,
        };
        let graphics = vk::PipelineBindPoint::GRAPHICS;
        let layout = self.pipeline.layout();
        let count = u32::try_from(QUAD_VERTICES).expect("a quad has few vertices");
        // SAFETY: in each block below, ash offers the command only as an unsafe fn. The command
        // buffer is recording, and every object that the commands use belongs to the device and
        // lives until they completed, because `draw_frame` waits for them with the renderer
        // borrowed.
        // SAFETY: as above, the device has dynamic rendering, and the attachments are in the
        // layouts that the rendering info gives.
        unsafe { raw.cmd_begin_rendering(commands, &rendering) };
        // SAFETY: as above, and the pipeline draws on the formats of the attachments.
        unsafe { raw.cmd_bind_pipeline(commands, graphics, self.pipeline.handle()) };
        // SAFETY: as above, and the pipeline takes the viewport and the scissor as dynamic state.
        unsafe { raw.cmd_set_viewport(commands, 0, &[viewport]) };
        // SAFETY: as above.
        unsafe { raw.cmd_set_scissor(commands, 0, &[area]) };
        // SAFETY: as above, and the buffer contains the vertices of every quad.
        unsafe {
            raw.cmd_bind_vertex_buffers(commands, 0, &[self.vertices.buffer().handle()], &[0]);
        }
        // SAFETY: as above, and the set is of the set layout of the pipeline.
        unsafe {
            raw.cmd_bind_descriptor_sets(commands, graphics, layout, 0, &[self.texture.set], &[]);
        }
        for (first, quad) in (0..).step_by(QUAD_VERTICES).zip(quads) {
            let constants = PushConstants::from(quad.fill);
            let stage = vk::ShaderStageFlags::FRAGMENT;
            // SAFETY: as above, and the constants are the push constant range of the layout.
            unsafe { raw.cmd_push_constants(commands, layout, stage, 0, constants.as_bytes()) };
            // SAFETY: as above, and the vertices of the draw lie in the bound buffer.
            unsafe { raw.cmd_draw(commands, count, 1, first, 0) };
        }
        // SAFETY: as above, and the rendering began in this command buffer.
        unsafe { raw.cmd_end_rendering(commands) };
    }

    fn copy_pixels(&self, raw: &ash::Device, commands: vk::CommandBuffer, canvas: &Canvas) {
        let drawn = [Transition {
            image: canvas.image,
            aspect: vk::ImageAspectFlags::COLOR,
            from: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            to: vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            before: COLOR_WRITE,
            after: COPY_READ,
        }
        .barrier()];
        let region = vk::BufferImageCopy::default()
            .image_subresource(color_layers())
            .image_extent(extent().into());
        let leave = canvas.presentation.as_ref().map(|presentation| {
            Transition {
                image: canvas.image,
                aspect: vk::ImageAspectFlags::COLOR,
                from: vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                to: presentation.layout,
                before: COPY_READ,
                after: Access::NOTHING,
            }
            .barrier()
        });
        let written = [vk::BufferMemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::COPY)
            .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::HOST)
            .dst_access_mask(vk::AccessFlags2::HOST_READ)
            .buffer(self.pixels.buffer().handle())
            .size(vk::WHOLE_SIZE)];
        let to_copy = vk::DependencyInfo::default().image_memory_barriers(&drawn);
        let after_copy = vk::DependencyInfo::default()
            .image_memory_barriers(leave.as_slice())
            .buffer_memory_barriers(&written);
        let source = vk::ImageLayout::TRANSFER_SRC_OPTIMAL;
        // SAFETY: in each block below, ash offers the command only as an unsafe fn. The command
        // buffer is recording, the device has synchronization2, and the image and the buffer belong
        // to the device and live until the commands completed, as in `draw_quads`.
        // SAFETY: as above.
        unsafe { raw.cmd_pipeline_barrier2(commands, &to_copy) };
        // SAFETY: as above, the image is in the layout of the copy, and the buffer has room for
        // every pixel of the image.
        unsafe {
            raw.cmd_copy_image_to_buffer(
                commands,
                canvas.image,
                source,
                self.pixels.buffer().handle(),
                &[region],
            );
        }
        // SAFETY: as above.
        unsafe { raw.cmd_pipeline_barrier2(commands, &after_copy) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_of_each_color_format_become_the_same_picture() {
        let size = usize::from(SIZE);
        let rgba = [10, 20, 30, 255].repeat(size * size);
        let bgra = [30, 20, 10, 255].repeat(size * size);
        assert_eq!(
            ColorFormat::Rgba.picture(&rgba),
            ColorFormat::Bgra.picture(&bgra)
        );
    }
}
