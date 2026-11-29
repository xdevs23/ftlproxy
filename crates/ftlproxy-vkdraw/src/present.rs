// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;

use ash::vk;
use ftlproxy_vulkan::{
    Device, Gpu, Instance, InstanceRequest, Owned, fail_vulkan_call, load_instance,
};

use crate::APPLICATION;
use crate::capture::Capture;
use crate::render::{Canvas, ColorFormat, Presentation, Renderer, create_device, extent};
use crate::report::{Failed, Report, Step, Target};

fn usage() -> vk::ImageUsageFlags {
    vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC
}

pub(crate) fn run(frames: u32, capture: bool, report: &mut Report) -> Result<(), Failed> {
    let capture = if capture {
        Some(Capture::prepare(frames)?)
    } else {
        None
    };
    let layers = match &capture {
        Some(_) => Capture::LAYERS,
        None => &[],
    };
    let request = InstanceRequest {
        layers,
        extensions: &[ash::khr::surface::NAME, ash::ext::headless_surface::NAME],
    };
    let instance = load_instance(APPLICATION, request)?;
    let surface = Surface::headless(&instance)?;
    let physical = instance
        .select_physical_device(vk::QueueFlags::GRAPHICS, |candidate, family| {
            surface.supports(candidate.handle(), family)
        })?;
    report.device = Some(Gpu::from(&physical));
    let device = create_device(&physical, &[ash::khr::swapchain::NAME])?;

    let capabilities = surface.capabilities(physical.handle())?;
    check_surface(&capabilities)
        .map_err(|reason| Failed::of_error(Step::Swapchain, None, &reason))?;
    let color = choose_color(&surface.formats(physical.handle())?).ok_or_else(|| {
        Failed::found(
            Step::Swapchain,
            &"the surface has no 8-bit RGBA or BGRA format of the sRGB color space",
        )
    })?;
    report.target = Some(Target::of(color));
    let chain = Swapchain::new(&device, &surface, color, &capabilities)?;
    let slots = chain.slots(color)?;
    let mut renderer = Renderer::new(&device, &physical, color)?;
    let acquired = semaphore(&device)?;

    let presented = present_frames(&chain, &slots, &mut renderer, &acquired, frames, report);
    let idle = device.wait_idle(Step::Present);
    presented.and(idle)?;
    match &capture {
        Some(capture) => capture.collect(&mut report.frames),
        None => Ok(()),
    }
}

fn present_frames(
    chain: &Swapchain<'_>,
    slots: &[Slot<'_>],
    renderer: &mut Renderer<'_>,
    acquired: &Owned<'_, vk::Semaphore>,
    frames: u32,
    report: &mut Report,
) -> Result<(), Failed> {
    for index in 0..frames {
        // SAFETY: ash offers vkAcquireNextImageKHR only as an unsafe fn. The swapchain and the
        // semaphore belong to the device, and no signal of the semaphore is pending: the
        // submission of the previous frame waited for it and completed.
        let next = unsafe {
            (chain.loader).acquire_next_image(
                chain.raw,
                u64::MAX,
                acquired.handle(),
                vk::Fence::null(),
            )
        };
        let (image_index, _suboptimal_swapchain_still_presents) =
            next.map_err(fail_vulkan_call(Step::Present))?;
        let slot = usize::try_from(image_index)
            .ok()
            .and_then(|position| slots.get(position))
            .ok_or_else(|| {
                let count = slots.len();
                Failed::found(
                    Step::Present,
                    &format!("the swapchain returned image {image_index} of {count}"),
                )
            })?;
        let canvas = Canvas {
            image: slot.image,
            view: slot.view.handle(),
            presentation: Some(Presentation {
                acquired: acquired.handle(),
                rendered: slot.rendered.handle(),
                layout: vk::ImageLayout::PRESENT_SRC_KHR,
            }),
        };
        let drawn = renderer.draw_frame(index, &canvas)?;
        report.record_drawn(index, &drawn)?;

        let waits = [slot.rendered.handle()];
        let chains = [chain.raw];
        let images = [image_index];
        let present = vk::PresentInfoKHR::default()
            .wait_semaphores(&waits)
            .swapchains(&chains)
            .image_indices(&images);
        // SAFETY: ash offers vkQueuePresentKHR only as an unsafe fn. The swapchain, the queue and
        // the semaphore belong to the device, the image was acquired and drawn on, and the infos
        // live until the call returns.
        let presented = unsafe { (chain.loader).queue_present(chain.device.queue(), &present) };
        let _suboptimal_swapchain_still_presents =
            presented.map_err(fail_vulkan_call(Step::Present))?;
    }
    Ok(())
}

fn semaphore<'d>(device: &'d Device<'d>) -> Result<Owned<'d, vk::Semaphore>, Failed> {
    let info = vk::SemaphoreCreateInfo::default();
    // SAFETY: ash offers vkCreateSemaphore only as an unsafe fn. The device is valid, and the
    // create info lives until the call returns.
    let created = unsafe { device.raw().create_semaphore(&info, None) };
    // SAFETY: `own` is an `unsafe fn`. As it requires, the device created the semaphore, and only
    // the owner destroys it.
    unsafe { device.own(Step::RESOURCES, created) }
}

fn choose_color(formats: &[vk::SurfaceFormatKHR]) -> Option<ColorFormat> {
    ColorFormat::ALL.into_iter().find(|color| {
        formats.iter().any(|offered| {
            offered.format == color.vulkan()
                && offered.color_space == vk::ColorSpaceKHR::SRGB_NONLINEAR
        })
    })
}

#[derive(Debug, PartialEq)]
enum UnsupportedSurface {
    Usage {
        missing: vk::ImageUsageFlags,
    },
    NotOpaque,
    FixedExtent(vk::Extent2D),
    ExtentOutside {
        min: vk::Extent2D,
        max: vk::Extent2D,
    },
}

impl fmt::Display for UnsupportedSurface {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UnsupportedSurface::Usage { missing } => {
                write!(f, "the images of the surface cannot be used as {missing:?}")
            }
            UnsupportedSurface::NotOpaque => {
                f.write_str("the surface cannot present opaque images")
            }
            UnsupportedSurface::FixedExtent(extent) => write!(
                f,
                "the images of the surface have the fixed size {}x{}",
                extent.width, extent.height
            ),
            UnsupportedSurface::ExtentOutside { min, max } => write!(
                f,
                "the images of the surface are between {}x{} and {}x{}",
                min.width, min.height, max.width, max.height
            ),
        }
    }
}

impl Error for UnsupportedSurface {}

fn check_surface(capabilities: &vk::SurfaceCapabilitiesKHR) -> Result<(), UnsupportedSurface> {
    let wanted = extent();
    let (current, min, max) = (
        capabilities.current_extent,
        capabilities.min_image_extent,
        capabilities.max_image_extent,
    );
    let missing = usage() & !capabilities.supported_usage_flags;
    if !missing.is_empty() {
        Err(UnsupportedSurface::Usage { missing })
    } else if !(capabilities.supported_composite_alpha).contains(vk::CompositeAlphaFlagsKHR::OPAQUE)
    {
        Err(UnsupportedSurface::NotOpaque)
    } else if current.width != u32::MAX && current != wanted {
        Err(UnsupportedSurface::FixedExtent(current))
    } else if wanted.width < min.width
        || wanted.height < min.height
        || wanted.width > max.width
        || wanted.height > max.height
    {
        Err(UnsupportedSurface::ExtentOutside { min, max })
    } else {
        Ok(())
    }
}

struct Surface<'i> {
    loader: ash::khr::surface::Instance,
    raw: vk::SurfaceKHR,
    instance: &'i Instance,
}

impl<'i> Surface<'i> {
    fn headless(instance: &'i Instance) -> Result<Surface<'i>, Failed> {
        let headless = ash::ext::headless_surface::Instance::new(instance.entry(), instance.raw());
        let info = vk::HeadlessSurfaceCreateInfoEXT::default();
        // SAFETY: ash offers vkCreateHeadlessSurfaceEXT only as an unsafe fn. The instance has
        // the extension, and the info lives until the call returns.
        let created = unsafe { headless.create_headless_surface(&info, None) };
        Ok(Surface {
            loader: ash::khr::surface::Instance::new(instance.entry(), instance.raw()),
            raw: created.map_err(fail_vulkan_call(Step::Surface))?,
            instance,
        })
    }

    fn supports(&self, physical: vk::PhysicalDevice, family: u32) -> Result<bool, Failed> {
        // SAFETY: ash offers vkGetPhysicalDeviceSurfaceSupportKHR only as an unsafe fn. The
        // physical device belongs to the instance of the surface, and the family is one of its
        // queue families.
        let supported = unsafe {
            (self.loader).get_physical_device_surface_support(physical, family, self.raw)
        };
        supported.map_err(fail_vulkan_call(Step::Surface))
    }

    fn capabilities(
        &self,
        physical: vk::PhysicalDevice,
    ) -> Result<vk::SurfaceCapabilitiesKHR, Failed> {
        // SAFETY: ash offers vkGetPhysicalDeviceSurfaceCapabilitiesKHR only as an unsafe fn. The
        // physical device belongs to the instance of the surface.
        let capabilities =
            unsafe { (self.loader).get_physical_device_surface_capabilities(physical, self.raw) };
        capabilities.map_err(fail_vulkan_call(Step::Surface))
    }

    fn formats(&self, physical: vk::PhysicalDevice) -> Result<Vec<vk::SurfaceFormatKHR>, Failed> {
        // SAFETY: ash offers vkGetPhysicalDeviceSurfaceFormatsKHR only as an unsafe fn. The
        // physical device belongs to the instance of the surface.
        let formats =
            unsafe { (self.loader).get_physical_device_surface_formats(physical, self.raw) };
        formats.map_err(fail_vulkan_call(Step::Surface))
    }
}

impl Drop for Surface<'_> {
    fn drop(&mut self) {
        if !self.instance.is_busy() {
            // SAFETY: ash offers vkDestroySurfaceKHR only as an unsafe fn. The swapchains of the
            // surface were destroyed before, because they drop before it.
            unsafe { self.loader.destroy_surface(self.raw, None) };
        }
    }
}

struct Swapchain<'d> {
    loader: ash::khr::swapchain::Device,
    raw: vk::SwapchainKHR,
    device: &'d Device<'d>,
}

impl<'d> Swapchain<'d> {
    fn new(
        device: &'d Device<'d>,
        surface: &Surface<'_>,
        color: ColorFormat,
        capabilities: &vk::SurfaceCapabilitiesKHR,
    ) -> Result<Swapchain<'d>, Failed> {
        let loader = ash::khr::swapchain::Device::new(device.instance().raw(), device.raw());
        let info = vk::SwapchainCreateInfoKHR::default()
            .surface(surface.raw)
            .min_image_count(capabilities.min_image_count)
            .image_format(color.vulkan())
            .image_color_space(vk::ColorSpaceKHR::SRGB_NONLINEAR)
            .image_extent(extent())
            .image_array_layers(1)
            .image_usage(usage())
            .image_sharing_mode(vk::SharingMode::EXCLUSIVE)
            .pre_transform(capabilities.current_transform)
            .composite_alpha(vk::CompositeAlphaFlagsKHR::OPAQUE)
            .present_mode(vk::PresentModeKHR::FIFO)
            .clipped(true);
        // SAFETY: ash offers vkCreateSwapchainKHR only as an unsafe fn. The surface belongs to
        // the instance of the device, it supports the values of the info, which `check_surface`
        // and `choose_color` checked, and the info lives until the call returns.
        let created = unsafe { loader.create_swapchain(&info, None) };
        Ok(Swapchain {
            raw: created.map_err(fail_vulkan_call(Step::Swapchain))?,
            loader,
            device,
        })
    }

    fn slots(&self, color: ColorFormat) -> Result<Vec<Slot<'_>>, Failed> {
        // SAFETY: ash offers vkGetSwapchainImagesKHR only as an unsafe fn. The swapchain belongs
        // to the device.
        let images = unsafe { self.loader.get_swapchain_images(self.raw) }
            .map_err(fail_vulkan_call(Step::Swapchain))?;
        let aspect = vk::ImageAspectFlags::COLOR;
        images
            .into_iter()
            .map(|image| {
                // SAFETY: `create_image_view` is an `unsafe fn`. As it requires, the image belongs
                // to the swapchain of the device, has the format of the swapchain, and lives until
                // the view drops, since the slot borrows the swapchain.
                let view = unsafe { self.device.create_image_view(image, color.vulkan(), aspect) }?;
                Ok(Slot {
                    image,
                    view,
                    rendered: semaphore(self.device)?,
                })
            })
            .collect()
    }
}

impl Drop for Swapchain<'_> {
    fn drop(&mut self) {
        if !self.device.is_busy() {
            // SAFETY: ash offers vkDestroySwapchainKHR only as an unsafe fn. The swapchain belongs
            // to the device, the views of its images were destroyed before, because they drop
            // before it, and `run` waits until the device is idle before anything drops.
            unsafe { self.loader.destroy_swapchain(self.raw, None) };
        }
    }
}

struct Slot<'s> {
    view: Owned<'s, vk::ImageView>,
    image: vk::Image,
    rendered: Owned<'s, vk::Semaphore>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn capabilities() -> vk::SurfaceCapabilitiesKHR {
        vk::SurfaceCapabilitiesKHR {
            min_image_count: 4,
            max_image_count: 0,
            current_extent: vk::Extent2D {
                width: u32::MAX,
                height: u32::MAX,
            },
            min_image_extent: vk::Extent2D {
                width: 1,
                height: 1,
            },
            max_image_extent: vk::Extent2D {
                width: 4096,
                height: 4096,
            },
            supported_usage_flags: usage() | vk::ImageUsageFlags::SAMPLED,
            supported_composite_alpha: vk::CompositeAlphaFlagsKHR::OPAQUE,
            ..Default::default()
        }
    }

    #[test]
    fn a_surface_of_any_size_that_takes_the_usage_and_opaque_images_is_supported() {
        assert_eq!(check_surface(&capabilities()), Ok(()));
    }

    #[test]
    fn a_surface_that_cannot_have_the_swapchain_of_the_run_gives_the_reason() {
        let mut capabilities = capabilities();
        capabilities.supported_usage_flags = vk::ImageUsageFlags::COLOR_ATTACHMENT;
        assert_eq!(
            check_surface(&capabilities),
            Err(UnsupportedSurface::Usage {
                missing: vk::ImageUsageFlags::TRANSFER_SRC
            })
        );
        let mut capabilities = self::capabilities();
        capabilities.supported_composite_alpha = vk::CompositeAlphaFlagsKHR::INHERIT;
        assert_eq!(
            check_surface(&capabilities),
            Err(UnsupportedSurface::NotOpaque)
        );
        let mut capabilities = self::capabilities();
        let fixed = vk::Extent2D {
            width: 640,
            height: 480,
        };
        capabilities.current_extent = fixed;
        assert_eq!(
            check_surface(&capabilities),
            Err(UnsupportedSurface::FixedExtent(fixed))
        );
        capabilities.current_extent = extent();
        assert_eq!(check_surface(&capabilities), Ok(()));
        capabilities.max_image_extent.width = 255;
        assert!(matches!(
            check_surface(&capabilities),
            Err(UnsupportedSurface::ExtentOutside { max, .. }) if max.width == 255
        ));
    }

    #[test]
    fn the_color_format_is_the_most_preferred_one_offered_in_the_srgb_color_space() {
        let offered = |format, color_space| vk::SurfaceFormatKHR {
            format,
            color_space,
        };
        let srgb = vk::ColorSpaceKHR::SRGB_NONLINEAR;
        let formats = [
            offered(
                vk::Format::R8G8B8A8_UNORM,
                vk::ColorSpaceKHR::DISPLAY_P3_NONLINEAR_EXT,
            ),
            offered(vk::Format::B8G8R8A8_UNORM, srgb),
            offered(vk::Format::R8G8B8A8_SRGB, srgb),
        ];
        assert!(matches!(choose_color(&formats), Some(ColorFormat::Bgra)));
        let formats = [
            offered(vk::Format::B8G8R8A8_UNORM, srgb),
            offered(vk::Format::R8G8B8A8_UNORM, srgb),
        ];
        assert!(matches!(choose_color(&formats), Some(ColorFormat::Rgba)));
        assert!(choose_color(&[offered(vk::Format::R8G8B8A8_SRGB, srgb)]).is_none());
    }
}
