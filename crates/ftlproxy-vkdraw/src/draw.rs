// SPDX-License-Identifier: GPL-3.0-only

use std::path::Path;

use ash::vk;
use ftlproxy_vulkan::{Gpu, Image, InstanceRequest, load_instance};

use crate::APPLICATION;
use crate::render::{Canvas, ColorFormat, Renderer, create_device, extent};
use crate::report::{Failed, Report, Step, Target};

pub(crate) fn run(output: &Path, report: &mut Report) -> Result<(), Failed> {
    let instance = load_instance(APPLICATION, InstanceRequest::default())?;
    let physical =
        instance.select_physical_device(vk::QueueFlags::GRAPHICS, |_, _| Ok::<_, Failed>(true))?;
    report.device = Some(Gpu::from(&physical));
    let device = create_device(&physical, &[])?;
    let color = ColorFormat::Rgba;
    report.target = Some(Target::of(color));

    let mut renderer = Renderer::new(&device, &physical, color)?;
    let image = Image::new(
        &device,
        extent(),
        color.vulkan(),
        vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC,
        vk::ImageAspectFlags::COLOR,
    )?;
    let canvas = Canvas {
        image: image.handle(),
        view: image.view(),
        presentation: None,
    };
    let drawn = renderer.draw_frame(0, &canvas)?;

    drawn
        .write_png(output)
        .map_err(|error| Failed::of_error(Step::Output, None, &error))?;
    report.record_drawn(0, &drawn)
}
