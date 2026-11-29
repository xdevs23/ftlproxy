// SPDX-License-Identifier: GPL-3.0-only

use ash::vk;
use ftlproxy_vulkan::Access;

pub(crate) const COLOR_OUTPUT: Access = Access {
    stages: vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
    access: vk::AccessFlags2::NONE,
};

pub(crate) const COLOR_WRITE: Access = Access {
    stages: vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
    access: vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
};

pub(crate) const DEPTH_WRITE: Access = Access {
    stages: vk::PipelineStageFlags2::from_raw(
        vk::PipelineStageFlags2::EARLY_FRAGMENT_TESTS.as_raw()
            | vk::PipelineStageFlags2::LATE_FRAGMENT_TESTS.as_raw(),
    ),
    access: vk::AccessFlags2::from_raw(
        vk::AccessFlags2::DEPTH_STENCIL_ATTACHMENT_READ.as_raw()
            | vk::AccessFlags2::DEPTH_STENCIL_ATTACHMENT_WRITE.as_raw(),
    ),
};

pub(crate) const COPY_WRITE: Access = Access {
    stages: vk::PipelineStageFlags2::COPY,
    access: vk::AccessFlags2::TRANSFER_WRITE,
};

pub(crate) const COPY_READ: Access = Access {
    stages: vk::PipelineStageFlags2::COPY,
    access: vk::AccessFlags2::TRANSFER_READ,
};

pub(crate) const SAMPLE: Access = Access {
    stages: vk::PipelineStageFlags2::FRAGMENT_SHADER,
    access: vk::AccessFlags2::SHADER_SAMPLED_READ,
};

pub(crate) struct Transition {
    pub image: vk::Image,
    pub aspect: vk::ImageAspectFlags,
    pub from: vk::ImageLayout,
    pub to: vk::ImageLayout,
    pub before: Access,
    pub after: Access,
}

impl Transition {
    pub(crate) fn barrier(&self) -> vk::ImageMemoryBarrier2<'static> {
        vk::ImageMemoryBarrier2::default()
            .src_stage_mask(self.before.stages)
            .src_access_mask(self.before.access)
            .dst_stage_mask(self.after.stages)
            .dst_access_mask(self.after.access)
            .old_layout(self.from)
            .new_layout(self.to)
            .image(self.image)
            .subresource_range(
                vk::ImageSubresourceRange::default()
                    .aspect_mask(self.aspect)
                    .level_count(1)
                    .layer_count(1),
            )
    }
}
