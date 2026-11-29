// SPDX-License-Identifier: GPL-3.0-only

mod device;
mod error;
mod gpu;
mod instance;
mod memory;
mod owned;

pub use device::{Access, Device, DeviceRequest, Semaphores};
pub use error::{Step, VulkanError, fail_vulkan_call};
pub use ftlproxy_compute::pci::{InvalidPciAddress, PciAddress};
pub use gpu::{DeviceType, Driver, Gpu};
pub use instance::{
    Candidate, DeviceFacts, DriverFacts, Instance, InstanceRequest, Physical, load_instance,
};
pub use memory::{Buffer, HOST_COHERENT, Image, MappedBuffer, Memory, find_memory_type};
pub use owned::{Destroy, Destroyer, Owned};

pub type Failed<S> = ftlproxy_report::Failed<S, i32>;
