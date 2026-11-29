// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::ffi::FromBytesUntilNulError;
use std::fmt;
use std::num::NonZeroU64;

use ash::vk;
use ftlproxy_report::NextStep;
use serde::Serialize;

use crate::Failed;
use crate::instance::DeviceFacts;
use crate::memory::Memory;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    Load,
    Instance,
    PhysicalDevice,
    Device,
    Resources,
}

impl NextStep for Step {
    fn next_step(&self) -> &'static str {
        match self {
            Step::Load => "check that the Vulkan loader libvulkan.so.1 is installed",
            Step::Instance => {
                "check that the Vulkan loader finds an installed driver for the GPU, and that \
                 every layer and extension that the tool enables is installed"
            }
            Step::PhysicalDevice => {
                "check with vulkaninfo --summary that the driver lists one device of Vulkan 1.3 \
                 or later, and the devices in the error"
            }
            Step::Device => {
                "check the kernel log for an error of the GPU driver when the device was opened"
            }
            Step::Resources => {
                "check the kernel log for an allocation of the GPU driver that failed"
            }
        }
    }
}

#[derive(Debug)]
pub enum VulkanError {
    Load(ash::LoadingError),
    Call {
        step: Step,
        result: vk::Result,
    },
    Name(FromBytesUntilNulError),
    NoDevice {
        queue: vk::QueueFlags,
        candidates: Vec<DeviceFacts>,
    },
    SeveralDevices {
        matching: Vec<DeviceFacts>,
    },
    EmptyBuffer,
    BufferUsage {
        usage: vk::BufferUsageFlags,
    },
    Unaddressed,
    Unaligned {
        address: vk::DeviceAddress,
        alignment: u64,
    },
    Unmappable {
        size: NonZeroU64,
    },
    MemoryType {
        usage: vk::BufferUsageFlags,
        memory: Memory,
    },
    ImageMemoryType {
        usage: vk::ImageUsageFlags,
    },
    NotHostCoherent {
        type_index: u32,
    },
    NullMapping,
}

impl VulkanError {
    #[must_use]
    pub fn step(&self) -> Step {
        match self {
            VulkanError::Load(_) => Step::Load,
            VulkanError::Call { step, .. } => *step,
            VulkanError::Name(_)
            | VulkanError::NoDevice { .. }
            | VulkanError::SeveralDevices { .. } => Step::PhysicalDevice,
            VulkanError::EmptyBuffer
            | VulkanError::BufferUsage { .. }
            | VulkanError::Unaddressed
            | VulkanError::Unaligned { .. }
            | VulkanError::Unmappable { .. }
            | VulkanError::MemoryType { .. }
            | VulkanError::ImageMemoryType { .. }
            | VulkanError::NotHostCoherent { .. }
            | VulkanError::NullMapping => Step::Resources,
        }
    }
}

impl fmt::Display for VulkanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let list = |f: &mut fmt::Formatter<'_>, devices: &[DeviceFacts]| {
            if devices.is_empty() {
                return write!(f, "none");
            }
            for (index, device) in devices.iter().enumerate() {
                let separator = if index == 0 { "" } else { "; " };
                write!(f, "{separator}{device}")?;
            }
            Ok(())
        };
        match self {
            VulkanError::Load(error) => write!(f, "loading the Vulkan loader failed: {error}"),
            VulkanError::Call { result, .. } => write!(f, "{result}"),
            VulkanError::Name(error) => write!(f, "a name of a physical device: {error}"),
            VulkanError::NoDevice { queue, candidates } => {
                write!(
                    f,
                    "the physical devices do not include one of Vulkan 1.3 or later with a usable \
                     queue family of {queue:?}: "
                )?;
                list(f, candidates)
            }
            VulkanError::SeveralDevices { matching } => {
                write!(f, "several physical devices are usable: ")?;
                list(f, matching)
            }
            VulkanError::EmptyBuffer => write!(f, "a buffer of 0 bytes was requested"),
            VulkanError::BufferUsage { usage } => {
                write!(f, "the device does not support a buffer of {usage:?}")
            }
            VulkanError::Unaddressed => write!(
                f,
                "the address of a buffer without SHADER_DEVICE_ADDRESS was requested"
            ),
            VulkanError::Unaligned { address, alignment } => write!(
                f,
                "a buffer lies at {address:#x}, which is not a multiple of {alignment}"
            ),
            VulkanError::Unmappable { size } => write!(
                f,
                "a mapped buffer of {size} bytes does not fit the address space of the CPU"
            ),
            VulkanError::MemoryType { usage, memory } => write!(
                f,
                "the device does not have a memory type for a buffer of {usage:?} with {memory:?}"
            ),
            VulkanError::ImageMemoryType { usage } => write!(
                f,
                "the device does not have a device-local memory type for an image of {usage:?}"
            ),
            VulkanError::NotHostCoherent { type_index } => write!(
                f,
                "the memory type {type_index} of a mapped buffer is not host coherent"
            ),
            VulkanError::NullMapping => write!(f, "the mapping is null"),
        }
    }
}

impl Error for VulkanError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            VulkanError::Load(error) => Some(error),
            VulkanError::Call { result, .. } => Some(result),
            VulkanError::Name(error) => Some(error),
            VulkanError::NoDevice { .. }
            | VulkanError::SeveralDevices { .. }
            | VulkanError::EmptyBuffer
            | VulkanError::BufferUsage { .. }
            | VulkanError::Unaddressed
            | VulkanError::Unaligned { .. }
            | VulkanError::Unmappable { .. }
            | VulkanError::MemoryType { .. }
            | VulkanError::ImageMemoryType { .. }
            | VulkanError::NotHostCoherent { .. }
            | VulkanError::NullMapping => None,
        }
    }
}

impl<S: From<Step> + NextStep> From<VulkanError> for Failed<S> {
    fn from(error: VulkanError) -> Failed<S> {
        let step = S::from(error.step());
        match error {
            VulkanError::Call { result, .. } => Failed::call(step, result.as_raw(), &result),
            other => Failed::found(step, &other),
        }
    }
}

pub fn fail_vulkan_call<S: NextStep>(step: S) -> impl FnOnce(vk::Result) -> Failed<S> {
    move |result| Failed::call(step, result.as_raw(), &result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Serialize)]
    struct Tool(Step);

    impl From<Step> for Tool {
        fn from(step: Step) -> Tool {
            Tool(step)
        }
    }

    impl NextStep for Tool {
        fn next_step(&self) -> &'static str {
            self.0.next_step()
        }
    }

    #[test]
    fn a_failure_of_the_layer_is_a_failed_step_of_the_tool_with_the_result_of_its_call() {
        let written =
            |error: VulkanError| serde_json::to_value(Failed::<Tool>::from(error)).unwrap();
        let call = written(VulkanError::Call {
            step: Step::Device,
            result: vk::Result::ERROR_INITIALIZATION_FAILED,
        });
        assert_eq!(
            (&call["step"], &call["cause"], &call["result"]),
            (&"device".into(), &"call".into(), &(-3).into())
        );
        let found = written(VulkanError::EmptyBuffer);
        assert_eq!(
            (&found["step"], &found["cause"]),
            (&"resources".into(), &"found".into())
        );
    }
}
