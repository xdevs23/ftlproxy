// SPDX-License-Identifier: GPL-3.0-only

use std::mem::offset_of;

use ash::vk;
use ftlproxy_vulkan::{Device, Owned, Physical};
use zerocopy::{Immutable, IntoBytes};

use crate::report::{Failed, Step};
use crate::scene::{Fill, Vertex};

static VERTEX_SHADER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/scene.vert.spv"));

static FRAGMENT_SHADER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/scene.frag.spv"));

pub(crate) const DEPTH_FORMAT: vk::Format = vk::Format::D16_UNORM;

#[repr(C)]
#[derive(Clone, Copy, IntoBytes, Immutable)]
pub(crate) struct GpuVertex {
    position: [f32; 3],
    uv: [f32; 2],
}

impl From<Vertex> for GpuVertex {
    fn from(vertex: Vertex) -> GpuVertex {
        GpuVertex {
            position: vertex.position,
            uv: vertex.uv,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, IntoBytes, Immutable)]
pub(crate) struct PushConstants {
    color: [f32; 4],
    textured: u32,
}

impl From<Fill> for PushConstants {
    fn from(fill: Fill) -> PushConstants {
        match fill {
            Fill::Flat(color) => PushConstants {
                color: color.map(|channel| f32::from(channel) / 255.0),
                textured: 0,
            },
            Fill::Texture => PushConstants {
                color: [0.0; 4],
                textured: 1,
            },
        }
    }
}

pub(crate) fn check_depth_format(physical: &Physical<'_>) -> Result<(), Failed> {
    let (instance, handle) = (physical.instance().raw(), physical.handle());
    // SAFETY: ash offers vkGetPhysicalDeviceFormatProperties only as an unsafe fn. The physical
    // device belongs to the instance, since `Physical` borrows the instance that selected it.
    let properties =
        unsafe { instance.get_physical_device_format_properties(handle, DEPTH_FORMAT) };
    let attachment = vk::FormatFeatureFlags::DEPTH_STENCIL_ATTACHMENT;
    if properties.optimal_tiling_features.contains(attachment) {
        Ok(())
    } else {
        Err(Failed::found(
            Step::Pipeline,
            &format!("the device cannot draw on {DEPTH_FORMAT:?} of optimal tiling as a depth"),
        ))
    }
}

pub(crate) struct Pipeline<'d> {
    pipeline: Owned<'d, vk::Pipeline>,
    layout: Owned<'d, vk::PipelineLayout>,
}

impl<'d> Pipeline<'d> {
    pub(crate) fn new(
        device: &'d Device<'d>,
        set_layout: vk::DescriptorSetLayout,
        color: vk::Format,
    ) -> Result<Pipeline<'d>, Failed> {
        let set_layouts = [set_layout];
        let push = [vk::PushConstantRange::default()
            .stage_flags(vk::ShaderStageFlags::FRAGMENT)
            .size(
                u32::try_from(size_of::<PushConstants>()).expect("the push constants fit a u32"),
            )];
        let info = vk::PipelineLayoutCreateInfo::default()
            .set_layouts(&set_layouts)
            .push_constant_ranges(&push);
        // SAFETY: ash offers vkCreatePipelineLayout only as an unsafe fn. The set layout belongs
        // to the device, and the create info and what it points to live until the call returns.
        let created = unsafe { device.raw().create_pipeline_layout(&info, None) };
        // SAFETY: `own` is an `unsafe fn`. As it requires, the device created the layout, and only
        // the owner destroys it.
        let layout = unsafe { device.own(Step::Pipeline, created) }?;
        let pipeline = create_graphics_pipeline(device, layout.handle(), color)?;
        Ok(Pipeline { pipeline, layout })
    }

    pub(crate) fn handle(&self) -> vk::Pipeline {
        self.pipeline.handle()
    }

    pub(crate) fn layout(&self) -> vk::PipelineLayout {
        self.layout.handle()
    }
}

fn create_graphics_pipeline<'d>(
    device: &'d Device<'d>,
    layout: vk::PipelineLayout,
    color: vk::Format,
) -> Result<Owned<'d, vk::Pipeline>, Failed> {
    let vertex = device.create_shader(Step::Pipeline, VERTEX_SHADER)?;
    let fragment = device.create_shader(Step::Pipeline, FRAGMENT_SHADER)?;
    let stages = [
        vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::VERTEX)
            .module(vertex.handle())
            .name(c"main"),
        vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::FRAGMENT)
            .module(fragment.handle())
            .name(c"main"),
    ];
    let bytes = |bytes: usize| u32::try_from(bytes).expect("a vertex fits a u32");
    let bindings = [vk::VertexInputBindingDescription::default()
        .binding(0)
        .stride(bytes(size_of::<GpuVertex>()))
        .input_rate(vk::VertexInputRate::VERTEX)];
    let attributes = [
        vk::VertexInputAttributeDescription::default()
            .location(0)
            .format(vk::Format::R32G32B32_SFLOAT)
            .offset(bytes(offset_of!(GpuVertex, position))),
        vk::VertexInputAttributeDescription::default()
            .location(1)
            .format(vk::Format::R32G32_SFLOAT)
            .offset(bytes(offset_of!(GpuVertex, uv))),
    ];
    let vertex_input = vk::PipelineVertexInputStateCreateInfo::default()
        .vertex_binding_descriptions(&bindings)
        .vertex_attribute_descriptions(&attributes);
    let assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
        .topology(vk::PrimitiveTopology::TRIANGLE_LIST);
    let viewport = vk::PipelineViewportStateCreateInfo::default()
        .viewport_count(1)
        .scissor_count(1);
    let rasterization = vk::PipelineRasterizationStateCreateInfo::default()
        .polygon_mode(vk::PolygonMode::FILL)
        .cull_mode(vk::CullModeFlags::NONE)
        .line_width(1.0);
    let multisample = vk::PipelineMultisampleStateCreateInfo::default()
        .rasterization_samples(vk::SampleCountFlags::TYPE_1);
    let depth_test = vk::PipelineDepthStencilStateCreateInfo::default()
        .depth_test_enable(true)
        .depth_write_enable(true)
        .depth_compare_op(vk::CompareOp::LESS);
    let attachments = [vk::PipelineColorBlendAttachmentState::default()
        .color_write_mask(vk::ColorComponentFlags::RGBA)];
    let blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(&attachments);
    let dynamic_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
    let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic_states);
    let colors = [color];
    let mut rendering = vk::PipelineRenderingCreateInfo::default()
        .color_attachment_formats(&colors)
        .depth_attachment_format(DEPTH_FORMAT);
    let info = vk::GraphicsPipelineCreateInfo::default()
        .stages(&stages)
        .vertex_input_state(&vertex_input)
        .input_assembly_state(&assembly)
        .viewport_state(&viewport)
        .rasterization_state(&rasterization)
        .multisample_state(&multisample)
        .depth_stencil_state(&depth_test)
        .color_blend_state(&blend)
        .dynamic_state(&dynamic)
        .layout(layout)
        .push_next(&mut rendering);
    // SAFETY: ash offers vkCreateGraphicsPipelines only as an unsafe fn. The layout and the
    // modules belong to the device, the device has dynamic rendering, and the infos and what they
    // point to live until the call returns. The pipeline does not refer to the modules after it
    // is created.
    let created = unsafe {
        (device.raw()).create_graphics_pipelines(vk::PipelineCache::null(), &[info], None)
    };
    let created = created
        .map(|pipelines| pipelines[0])
        .map_err(|(_, result)| result);
    // SAFETY: `own` is an `unsafe fn`. As it requires, the device created the pipeline, and only
    // the owner destroys it.
    unsafe { device.own(Step::Pipeline, created) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flat_draw_pushes_its_color_and_a_textured_draw_the_flag() {
        assert_eq!(
            PushConstants::from(Fill::Flat([255, 0, 51, 255])),
            PushConstants {
                color: [1.0, 0.0, 0.2, 1.0],
                textured: 0
            }
        );
        assert_eq!(PushConstants::from(Fill::Texture).textured, 1);
    }
}
