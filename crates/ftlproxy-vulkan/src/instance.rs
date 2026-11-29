// SPDX-License-Identifier: GPL-3.0-only

use std::cell::Cell;
use std::ffi::{CStr, FromBytesUntilNulError, c_char};
use std::fmt;

use ash::vk;

use crate::error::{Step, VulkanError};
use ftlproxy_compute::pci::PciAddress;

#[derive(Clone, Copy, Default)]
pub struct InstanceRequest<'a> {
    pub layers: &'a [&'a CStr],
    pub extensions: &'a [&'a CStr],
}

/// # Errors
///
/// Fails when loading the loader or creating the instance fails.
pub fn load_instance(name: &CStr, request: InstanceRequest<'_>) -> Result<Instance, VulkanError> {
    // SAFETY: ash declares loading the Vulkan loader only as an `unsafe fn`, since loading a
    // library runs its initialization code. The library found by its soname is the Khronos loader
    // of the package `vulkan-loader`, on the run path that `loaderBinary` in nix/areas/tools.nix
    // adds to every Vulkan tool, and its initialization only sets up the loader.
    let entry = unsafe { ash::Entry::load() }.map_err(VulkanError::Load)?;
    let application = vk::ApplicationInfo::default()
        .application_name(name)
        .api_version(vk::API_VERSION_1_3);
    let layers = pointers(request.layers);
    let extensions = pointers(request.extensions);
    let info = vk::InstanceCreateInfo::default()
        .application_info(&application)
        .enabled_layer_names(&layers)
        .enabled_extension_names(&extensions);
    // SAFETY: ash declares vkCreateInstance only as an `unsafe fn`. As the call requires, the
    // create info and the application info and the names to which it points are valid until the
    // call returns.
    let created = unsafe { entry.create_instance(&info, None) };
    let raw = created.map_err(|result| VulkanError::Call {
        step: Step::Instance,
        result,
    })?;
    Ok(Instance {
        raw,
        entry,
        busy: Cell::new(false),
    })
}

pub(crate) fn pointers(names: &[&CStr]) -> Vec<*const c_char> {
    names.iter().map(|name| name.as_ptr()).collect()
}

pub struct Instance {
    raw: ash::Instance,
    entry: ash::Entry,
    busy: Cell<bool>,
}

impl Instance {
    #[must_use]
    pub fn raw(&self) -> &ash::Instance {
        &self.raw
    }

    #[must_use]
    pub fn entry(&self) -> &ash::Entry {
        &self.entry
    }

    #[must_use]
    pub fn is_busy(&self) -> bool {
        self.busy.get()
    }

    pub(crate) fn leave_busy(&self) {
        self.busy.set(true);
    }

    /// # Errors
    ///
    /// Fails when listing the devices fails, or when a name of a device does not end with a NUL.
    pub fn list_physical_devices(&self) -> Result<Vec<Candidate>, VulkanError> {
        // SAFETY: ash declares vkEnumeratePhysicalDevices only as an `unsafe fn`. As the call
        // requires, the instance is valid, since it is destroyed only when `self` drops.
        let handles = unsafe { self.raw.enumerate_physical_devices() };
        let handles = handles.map_err(|result| VulkanError::Call {
            step: Step::PhysicalDevice,
            result,
        })?;
        (handles.into_iter())
            .map(|handle| {
                // SAFETY: the instance listed `handle`, as `read_facts` requires.
                let facts = unsafe { read_facts(&self.raw, handle) }?;
                Ok(Candidate { handle, facts })
            })
            .collect()
    }

    /// # Errors
    ///
    /// Fails when listing the devices fails, or when no device or several devices have such a
    /// family.
    pub fn select_physical_device<E: From<VulkanError>>(
        &self,
        queue: vk::QueueFlags,
        usable: impl Fn(&Candidate, u32) -> Result<bool, E>,
    ) -> Result<Physical<'_>, E> {
        let (Candidate { handle, facts }, family) =
            select_one(self.list_physical_devices()?, queue, usable)?;
        Ok(Physical {
            instance: self,
            handle,
            family,
            facts,
        })
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        if !self.is_busy() {
            // SAFETY: ash declares vkDestroyInstance only as an `unsafe fn`. As the call requires,
            // every object created from the instance is destroyed: each device and each object of
            // the tools borrows the instance, so it dropped before, and none of them was left
            // behind, since the instance is not busy.
            unsafe { self.raw.destroy_instance(None) };
        }
    }
}

pub struct Candidate {
    handle: vk::PhysicalDevice,
    facts: DeviceFacts,
}

impl Candidate {
    #[must_use]
    pub fn handle(&self) -> vk::PhysicalDevice {
        self.handle
    }

    #[must_use]
    pub fn facts(&self) -> &DeviceFacts {
        &self.facts
    }
}

pub struct Physical<'i> {
    instance: &'i Instance,
    handle: vk::PhysicalDevice,
    family: u32,
    facts: DeviceFacts,
}

impl<'i> Physical<'i> {
    #[must_use]
    pub fn instance(&self) -> &'i Instance {
        self.instance
    }

    #[must_use]
    pub fn handle(&self) -> vk::PhysicalDevice {
        self.handle
    }

    #[must_use]
    pub fn family(&self) -> u32 {
        self.family
    }

    #[must_use]
    pub fn facts(&self) -> &DeviceFacts {
        &self.facts
    }
}

fn select_one<E: From<VulkanError>>(
    candidates: Vec<Candidate>,
    queue: vk::QueueFlags,
    usable: impl Fn(&Candidate, u32) -> Result<bool, E>,
) -> Result<(Candidate, u32), E> {
    let mut matching = Vec::new();
    let mut others = Vec::new();
    for candidate in candidates {
        match find_family(&candidate, queue, &usable)? {
            Some(family) => matching.push((candidate, family)),
            None => others.push(candidate.facts),
        }
    }
    match <[_; 1]>::try_from(matching) {
        Ok([one]) => Ok(one),
        Err(matching) if matching.is_empty() => Err(VulkanError::NoDevice {
            queue,
            candidates: others,
        }
        .into()),
        Err(matching) => Err(VulkanError::SeveralDevices {
            matching: (matching.into_iter())
                .map(|(candidate, _)| candidate.facts)
                .collect(),
        }
        .into()),
    }
}

fn find_family<E>(
    candidate: &Candidate,
    queue: vk::QueueFlags,
    usable: impl Fn(&Candidate, u32) -> Result<bool, E>,
) -> Result<Option<u32>, E> {
    if candidate.facts.api_version < vk::API_VERSION_1_3 {
        return Ok(None);
    }
    for (family, properties) in (0..).zip(&candidate.facts.queue_families) {
        if properties.queue_flags.contains(queue) && usable(candidate, family)? {
            return Ok(Some(family));
        }
    }
    Ok(None)
}

#[derive(Clone, Debug)]
pub struct DeviceFacts {
    pub name: String,
    pub device_type: vk::PhysicalDeviceType,
    pub vendor_id: u32,
    pub device_id: u32,
    pub api_version: u32,
    pub driver_version: u32,
    pub driver: Option<DriverFacts>,
    pub pci_address: Option<PciAddress>,
    pub queue_families: Vec<vk::QueueFamilyProperties>,
}

impl fmt::Display for DeviceFacts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let api = self.api_version;
        write!(
            f,
            "{} ({:04x}:{:04x})",
            self.name, self.vendor_id, self.device_id
        )?;
        if let Some(address) = self.pci_address {
            write!(f, " at {address}")?;
        }
        write!(
            f,
            " of Vulkan {}.{}, with the queue families",
            vk::api_version_major(api),
            vk::api_version_minor(api),
        )?;
        for (index, family) in self.queue_families.iter().enumerate() {
            let separator = if index == 0 { " " } else { ", " };
            write!(f, "{separator}{:?}", family.queue_flags)?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct DriverFacts {
    pub id: vk::DriverId,
    pub name: String,
    pub info: String,
    pub conformance_version: vk::ConformanceVersion,
}

/// # Safety
///
/// `instance` lists `handle`.
unsafe fn read_facts(
    instance: &ash::Instance,
    handle: vk::PhysicalDevice,
) -> Result<DeviceFacts, VulkanError> {
    // SAFETY: ash declares vkGetPhysicalDeviceProperties only as an `unsafe fn`. As the call
    // requires, the caller guarantees that the instance lists the physical device.
    let properties = unsafe { instance.get_physical_device_properties(handle) };
    // SAFETY: ash declares vkEnumerateDeviceExtensionProperties only as an `unsafe fn`. As the
    // call requires, the caller guarantees that the instance lists the physical device.
    let extensions = unsafe { instance.enumerate_device_extension_properties(handle) };
    let extensions = extensions.map_err(|result| VulkanError::Call {
        step: Step::PhysicalDevice,
        result,
    })?;
    let has_driver = properties.api_version >= vk::API_VERSION_1_2;
    let has_bus = (extensions.iter())
        .any(|extension| extension.extension_name_as_c_str() == Ok(ash::ext::pci_bus_info::NAME));
    let mut driver = vk::PhysicalDeviceDriverProperties::default();
    let mut bus = vk::PhysicalDevicePCIBusInfoPropertiesEXT::default();
    if has_driver || has_bus {
        let mut chain = vk::PhysicalDeviceProperties2::default();
        if has_driver {
            chain = chain.push_next(&mut driver);
        }
        if has_bus {
            chain = chain.push_next(&mut bus);
        }
        // SAFETY: ash declares vkGetPhysicalDeviceProperties2 only as an `unsafe fn`. As the call
        // requires, the instance lists the physical device, the chain contains the driver
        // properties only for a device of Vulkan 1.2 or later, which has them in the core, and
        // the bus properties only for a device with `VK_EXT_pci_bus_info`, and the properties are
        // valid until the call returns.
        unsafe { instance.get_physical_device_properties2(handle, &mut chain) };
    }
    let driver = has_driver.then(|| {
        Ok::<_, FromBytesUntilNulError>(DriverFacts {
            id: driver.driver_id,
            name: read_name(driver.driver_name_as_c_str())?,
            info: read_name(driver.driver_info_as_c_str())?,
            conformance_version: driver.conformance_version,
        })
    });
    let pci_address = has_bus.then_some(PciAddress {
        domain: bus.pci_domain,
        bus: bus.pci_bus,
        device: bus.pci_device,
        function: bus.pci_function,
    });
    // SAFETY: ash declares vkGetPhysicalDeviceQueueFamilyProperties only as an `unsafe fn`. As the
    // call requires, the caller guarantees that the instance lists the physical device.
    let queue_families = unsafe { instance.get_physical_device_queue_family_properties(handle) };
    Ok(DeviceFacts {
        name: read_name(properties.device_name_as_c_str()).map_err(VulkanError::Name)?,
        device_type: properties.device_type,
        vendor_id: properties.vendor_id,
        device_id: properties.device_id,
        api_version: properties.api_version,
        driver_version: properties.driver_version,
        driver: driver.transpose().map_err(VulkanError::Name)?,
        pci_address,
        queue_families,
    })
}

fn read_name(
    name: Result<&CStr, FromBytesUntilNulError>,
) -> Result<String, FromBytesUntilNulError> {
    name.map(|name| name.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(name: &str, api_version: u32, families: &[vk::QueueFlags]) -> Candidate {
        let queue_families = (families.iter())
            .map(|&queue_flags| vk::QueueFamilyProperties {
                queue_flags,
                ..Default::default()
            })
            .collect();
        Candidate {
            handle: vk::PhysicalDevice::null(),
            facts: DeviceFacts {
                name: name.into(),
                device_type: vk::PhysicalDeviceType::DISCRETE_GPU,
                vendor_id: 0x1234,
                device_id: 0xabcd,
                api_version,
                driver_version: 0,
                driver: None,
                pci_address: None,
                queue_families,
            },
        }
    }

    fn names(devices: &[DeviceFacts]) -> Vec<&str> {
        devices.iter().map(|device| device.name.as_str()).collect()
    }

    fn second(flags: vk::QueueFlags) -> [vk::QueueFlags; 2] {
        [vk::QueueFlags::TRANSFER, flags]
    }

    #[test]
    fn the_one_usable_device_of_vulkan_1_3_with_a_family_of_the_flags_is_selected() {
        let compute = vk::QueueFlags::COMPUTE;
        let listed = || {
            vec![
                candidate("old", vk::API_VERSION_1_2, &second(compute)),
                candidate(
                    "graphics",
                    vk::API_VERSION_1_3,
                    &second(vk::QueueFlags::GRAPHICS),
                ),
                candidate("a", vk::API_VERSION_1_3, &second(compute)),
                candidate("b", vk::make_api_version(0, 1, 4, 0), &second(compute)),
            ]
        };
        let named = |name: &'static str| {
            move |candidate: &Candidate, _| Ok::<_, VulkanError>(candidate.facts.name == name)
        };
        let selected = select_one(listed(), compute, named("b"));
        let Ok((selected, family)) = selected else {
            panic!(
                "{selected:?}",
                selected = selected.map(|(one, _)| one.facts)
            );
        };
        assert_eq!((selected.facts.name.as_str(), family), ("b", 1));

        let none = select_one(listed(), compute, named("old"));
        let Err(VulkanError::NoDevice { candidates, .. }) = none else {
            panic!("{none:?}", none = none.map(|(one, _)| one.facts));
        };
        assert_eq!(names(&candidates), ["old", "graphics", "a", "b"]);

        let several = select_one(listed(), compute, |_, _| Ok::<_, VulkanError>(true));
        let Err(VulkanError::SeveralDevices { matching }) = several else {
            panic!("{several:?}", several = several.map(|(one, _)| one.facts));
        };
        assert_eq!(names(&matching), ["a", "b"]);
    }

    #[test]
    fn the_family_is_the_first_with_the_flags_that_is_usable() {
        let draw = vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE;
        let device = candidate(
            "gpu",
            vk::API_VERSION_1_3,
            &[vk::QueueFlags::TRANSFER, draw, draw],
        );
        let graphics = vk::QueueFlags::GRAPHICS;
        let find = |usable: &dyn Fn(u32) -> Result<bool, &'static str>| {
            find_family(&device, graphics, |_, family| usable(family))
        };
        assert_eq!(find(&|_| Ok(true)), Ok(Some(1)));
        assert_eq!(find(&|family| Ok(family == 2)), Ok(Some(2)));
        assert_eq!(find(&|family| Ok(family == 0)), Ok(None));
        assert_eq!(find(&|_| Err("the query failed")), Err("the query failed"));
        let sparse = vk::QueueFlags::SPARSE_BINDING;
        assert_eq!(
            find_family(&device, sparse, |_, _| Ok::<_, ()>(true)),
            Ok(None)
        );
    }
}
