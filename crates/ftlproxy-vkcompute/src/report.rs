// SPDX-License-Identifier: GPL-3.0-only

use ash::vk;
use ftlproxy_compute::{Checked, Comparison};
use ftlproxy_report::{NextStep, Outcome};
use ftlproxy_vulkan::Gpu;
use serde::Serialize;

#[derive(Default, Serialize)]
pub(crate) struct Report {
    pub device: Option<Gpu>,
    pub buffers: Vec<Buffer>,
    pub failed: Option<Failed>,
}

impl Outcome for Report {
    fn passed(&self) -> bool {
        self.failed.is_none()
            && (self.buffers.iter())
                .all(|buffer| (buffer.checked.as_ref()).is_some_and(Comparison::matched))
    }
}

#[derive(Serialize)]
pub(crate) struct Buffer {
    pub memory: Memory,
    pub checked: Option<Checked<u32, u32>>,
}

#[derive(Serialize)]
pub(crate) struct Memory {
    pub type_index: u32,
    pub heap_index: u32,
    pub device_local: bool,
    pub host_cached: bool,
}

impl Memory {
    pub(crate) fn of(type_index: u32, memory: vk::MemoryType) -> Memory {
        Memory {
            type_index,
            heap_index: memory.heap_index,
            device_local: (memory.property_flags).contains(vk::MemoryPropertyFlags::DEVICE_LOCAL),
            host_cached: (memory.property_flags).contains(vk::MemoryPropertyFlags::HOST_CACHED),
        }
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Step {
    Memory,
    Pipeline,
    Descriptors,
    Dispatch,
    #[serde(untagged)]
    Vulkan(ftlproxy_vulkan::Step),
}

impl From<ftlproxy_vulkan::Step> for Step {
    fn from(step: ftlproxy_vulkan::Step) -> Step {
        Step::Vulkan(step)
    }
}

impl NextStep for Step {
    fn next_step(&self) -> &'static str {
        match self {
            Step::Memory => "check the memory types that ftlproxy-vklist lists for the device",
            Step::Pipeline => {
                "check the error of the call that failed, which shows whether the device takes the \
                 SPIR-V of shaders/complement.comp"
            }
            Step::Descriptors => {
                "check the kernel log for an allocation of the GPU driver that failed"
            }
            Step::Dispatch => {
                "check the kernel log and the relay log for an EXEC call that failed, and the \
                 kernel log for a hang or a reset of the GPU"
            }
            Step::Vulkan(step) => step.next_step(),
        }
    }
}

pub(crate) type Failed = ftlproxy_vulkan::Failed<Step>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_step_of_the_vulkan_objects_is_written_as_a_step_of_the_run() {
        let written = |step: Step| serde_json::to_value(step).unwrap();
        assert_eq!(written(Step::Pipeline), "pipeline");
        assert_eq!(
            written(ftlproxy_vulkan::Step::PhysicalDevice.into()),
            "physical_device"
        );
    }
}
