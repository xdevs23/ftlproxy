// SPDX-License-Identifier: GPL-3.0-only

use std::process::ExitCode;

use ash::vk;
use ftlproxy_vulkan::{
    Candidate, DeviceType, Instance, InstanceRequest, Step, VulkanError, load_instance,
};
use serde::Serialize;

#[derive(Serialize)]
struct PhysicalDevice {
    name: String,
    device_type: DeviceType,
    vendor_id: u32,
    device_id: u32,
    api_version: String,
    driver_version: u32,
    driver: Option<Driver>,
    heaps: Vec<Heap>,
    queue_families: Vec<QueueFamily>,
}

#[derive(Serialize)]
struct Driver {
    id: i32,
    name: String,
    info: String,
    conformance_version: String,
}

#[derive(Serialize)]
struct Heap {
    size: u64,
    flags: Vec<String>,
    budget: Option<[Budget; 2]>,
}

#[derive(Clone, Copy, Serialize)]
struct Budget {
    budget: u64,
    usage: u64,
}

#[derive(Serialize)]
struct QueueFamily {
    flags: Vec<String>,
    count: u32,
    timestamp_valid_bits: u32,
}

fn main() -> ExitCode {
    match list() {
        Ok(devices) => {
            let json = serde_json::json!({ "devices": devices });
            println!("{json:#}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("ftlproxy-vklist: {error}");
            ExitCode::FAILURE
        }
    }
}

fn list() -> Result<Vec<PhysicalDevice>, VulkanError> {
    let instance = load_instance(c"ftlproxy-vklist", InstanceRequest::default())?;
    let candidates = instance.list_physical_devices()?;
    (candidates.iter())
        .map(|candidate| describe(&instance, candidate))
        .collect()
}

fn describe(instance: &Instance, candidate: &Candidate) -> Result<PhysicalDevice, VulkanError> {
    let (raw, device, facts) = (instance.raw(), candidate.handle(), candidate.facts());
    let api = facts.api_version;
    // SAFETY: ash declares vkEnumerateDeviceExtensionProperties only as an `unsafe fn`. As the
    // call requires, the instance lists the physical device.
    let extensions = unsafe { raw.enumerate_device_extension_properties(device) };
    let extensions = extensions.map_err(|result| VulkanError::Call {
        step: Step::PhysicalDevice,
        result,
    })?;
    let has_budget = (extensions.iter())
        .any(|extension| extension.extension_name_as_c_str() == Ok(vk::EXT_MEMORY_BUDGET_NAME));
    let budgets = has_budget.then(|| {
        // SAFETY: `budget` is an `unsafe fn`. As it requires, the instance lists the physical
        // device, which has `VK_EXT_memory_budget`.
        let first = unsafe { budget(raw, device) };
        // SAFETY: as for the first reading.
        let second = unsafe { budget(raw, device) };
        [first, second]
    });
    // SAFETY: ash declares vkGetPhysicalDeviceMemoryProperties only as an `unsafe fn`. As the
    // call requires, the instance lists the physical device.
    let memory = unsafe { raw.get_physical_device_memory_properties(device) };
    let heaps = memory
        .memory_heaps_as_slice()
        .iter()
        .enumerate()
        .map(|(index, heap)| Heap {
            size: heap.size,
            flags: flag_names(heap.flags.as_raw(), HEAP_FLAGS),
            budget: budgets
                .as_ref()
                .map(|[first, second]| [first[index], second[index]]),
        })
        .collect();
    let queue_families = (facts.queue_families.iter())
        .map(|family| QueueFamily {
            flags: flag_names(family.queue_flags.as_raw(), QUEUE_FLAGS),
            count: family.queue_count,
            timestamp_valid_bits: family.timestamp_valid_bits,
        })
        .collect();
    let driver = facts.driver.as_ref().map(|driver| {
        let version = driver.conformance_version;
        Driver {
            id: driver.id.as_raw(),
            name: driver.name.clone(),
            info: driver.info.clone(),
            conformance_version: format!(
                "{}.{}.{}.{}",
                version.major, version.minor, version.subminor, version.patch
            ),
        }
    });
    Ok(PhysicalDevice {
        name: facts.name.clone(),
        device_type: facts.device_type.into(),
        vendor_id: facts.vendor_id,
        device_id: facts.device_id,
        api_version: format!(
            "{}.{}.{}",
            vk::api_version_major(api),
            vk::api_version_minor(api),
            vk::api_version_patch(api)
        ),
        driver_version: facts.driver_version,
        driver,
        heaps,
        queue_families,
    })
}

/// # Safety
///
/// `device` is a physical device of `instance` with `VK_EXT_memory_budget`.
unsafe fn budget(instance: &ash::Instance, device: vk::PhysicalDevice) -> Vec<Budget> {
    let mut budget = vk::PhysicalDeviceMemoryBudgetPropertiesEXT::default();
    let mut memory = vk::PhysicalDeviceMemoryProperties2::default().push_next(&mut budget);
    // SAFETY: ash declares vkGetPhysicalDeviceMemoryProperties2 only as an `unsafe fn`. As the
    // call requires, the caller guarantees that the instance lists the physical device, and that
    // the device has the extension of the budget properties, which are valid until the call
    // returns.
    unsafe { instance.get_physical_device_memory_properties2(device, &mut memory) };
    let heaps = memory.memory_properties.memory_heap_count as usize;
    (0..heaps)
        .map(|heap| Budget {
            budget: budget.heap_budget[heap],
            usage: budget.heap_usage[heap],
        })
        .collect()
}

const HEAP_FLAGS: &[(vk::Flags, &str)] = &[
    (vk::MemoryHeapFlags::DEVICE_LOCAL.as_raw(), "device_local"),
    (
        vk::MemoryHeapFlags::MULTI_INSTANCE.as_raw(),
        "multi_instance",
    ),
];

const QUEUE_FLAGS: &[(vk::Flags, &str)] = &[
    (vk::QueueFlags::GRAPHICS.as_raw(), "graphics"),
    (vk::QueueFlags::COMPUTE.as_raw(), "compute"),
    (vk::QueueFlags::TRANSFER.as_raw(), "transfer"),
    (vk::QueueFlags::SPARSE_BINDING.as_raw(), "sparse_binding"),
    (vk::QueueFlags::PROTECTED.as_raw(), "protected"),
    (vk::QueueFlags::VIDEO_DECODE_KHR.as_raw(), "video_decode"),
    (vk::QueueFlags::VIDEO_ENCODE_KHR.as_raw(), "video_encode"),
    (vk::QueueFlags::OPTICAL_FLOW_NV.as_raw(), "optical_flow"),
];

fn flag_names(flags: vk::Flags, names: &[(vk::Flags, &str)]) -> Vec<String> {
    let mut covered = 0;
    let mut list: Vec<String> = names
        .iter()
        .filter(|(bit, _)| flags & bit != 0)
        .map(|(bit, name)| {
            covered |= bit;
            (*name).into()
        })
        .collect();
    if flags & !covered != 0 {
        list.push(format!("{:#x}", flags & !covered));
    }
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_are_listed_by_name_and_the_rest_in_hex() {
        let names = &[(1, "a"), (4, "c")];
        assert_eq!(flag_names(0b1101, names), ["a", "c", "0x8"]);
        assert_eq!(flag_names(0, names), Vec::<String>::new());
    }
}
