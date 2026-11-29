// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_compute::{Checked, report};
use ftlproxy_report::NextStep;
use serde::Serialize;

use crate::ze::{DeviceInfo, ZeError};

pub(crate) type Report = report::Report<Gpu, Step, u32, Checked<u32, u32>>;

pub(crate) type Failed = ftlproxy_report::Failed<Step, u32>;

#[derive(Serialize)]
pub(crate) struct Gpu {
    pub name: String,
    pub vendor_id: u32,
    pub device_id: u32,
    pub pci_address: String,
}

impl From<DeviceInfo> for Gpu {
    fn from(info: DeviceInfo) -> Gpu {
        Gpu {
            name: info.name,
            vendor_id: info.vendor_id,
            device_id: info.device_id,
            pci_address: info.pci.to_string(),
        }
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    Load,
    Driver,
    Device,
    Context,
    CommandList,
    Module,
    Kernel,
    Memory,
    Copy,
    Launch,
    Wait,
}

impl NextStep for Step {
    fn next_step(&self) -> &'static str {
        match self {
            Step::Load => {
                "check that the Level Zero loader is installed and has every function that \
                 ftlproxy-levelzero declares"
            }
            Step::Driver | Step::Device => {
                "check that the Level Zero loader finds a driver for the GPU in a directory that \
                 it searches, and that the driver lists the GPU"
            }
            Step::Context | Step::CommandList => {
                "check the kernel log for an error of the GPU driver when the device was opened"
            }
            Step::Module => {
                "check the error, which shows whether the Level Zero driver takes the SPIR-V of \
                 the OpenCL C kernel of ftlproxy-compute"
            }
            Step::Kernel => "check that the SPIR-V defines the kernel that the tool names",
            Step::Memory => "check the kernel log for an allocation of the GPU driver that failed",
            Step::Copy => {
                "check the kernel log and the relay log for a copy between the CPU and the GPU \
                 that failed"
            }
            Step::Launch => "check the kernel log and the relay log for an EXEC call that failed",
            Step::Wait => "check the kernel log for a hang or a reset of the GPU",
        }
    }
}

impl From<&ZeError> for Step {
    fn from(error: &ZeError) -> Step {
        match error {
            ZeError::Load(_) => Step::Load,
            ZeError::Drivers(_) => Step::Driver,
            ZeError::Devices(_) | ZeError::NoGpu | ZeError::Name(_) => Step::Device,
            ZeError::QueueGroups(_) | ZeError::NoComputeGroup | ZeError::Context(_) => {
                Step::Context
            }
            ZeError::CommandList(_) => Step::CommandList,
            ZeError::Module { .. } => Step::Module,
            ZeError::Kernel(_) => Step::Kernel,
            ZeError::Size(_)
            | ZeError::Allocation(_)
            | ZeError::NullAllocation
            | ZeError::InUse => Step::Memory,
            ZeError::CopyLength { .. } | ZeError::Copy(_) => Step::Copy,
            ZeError::Arguments(_) | ZeError::Groups { .. } | ZeError::Launch(_) => Step::Launch,
            ZeError::Wait(_) => Step::Wait,
        }
    }
}

impl From<ZeError> for Failed {
    fn from(error: ZeError) -> Failed {
        Failed::of_error(
            Step::from(&error),
            error.call_result().map(|failure| failure.0.0),
            &error,
        )
    }
}
