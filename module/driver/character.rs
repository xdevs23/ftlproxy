// SPDX-License-Identifier: GPL-2.0-only

//! The character devices of the vendor of a presented GPU, at the numbers that the userspace of the
//! vendor expects. Each file that a process opens on one is a session on the matching host file.

use core::ptr::{self, NonNull};
use core::sync::atomic::AtomicU64;

use ftlproxy_core::character::{CharacterNode, FileRegistry, Memory, Minor};
use ftlproxy_vendors::Vendor;
use ftlproxy_wire::SessionFile;
use kernel::error::to_result;
use kernel::prelude::*;
use kernel::sync::Arc;
use kernel::types::Opaque;

use crate::link::Link;
use crate::sys;

mod file;
mod inode;
mod mapping;
mod poll;

pub(crate) use file::session_of_descriptor;
pub(crate) use mapping::RegisteredFile;

/// What the files of a character device forward their ioctls with.
#[derive(Clone)]
struct Forwarding {
    registry: Vendor,
    file: SessionFile,
    maps: Memory,
    link: Arc<Link>,
    ram: u64,
    used: Arc<AtomicU64>,
}

/// The character devices of a presented GPU, registered as long as it lives.
pub(crate) struct CharacterDevices {
    _registered: KVec<Registered>,
}

impl CharacterDevices {
    /// Registers the character devices of `vendor` as children of `parent`, whose host files have
    /// the minors `host_minors` and whose files call the host over `link` in a guest with `ram`
    /// bytes of RAM, of which objects use `used`.
    ///
    /// # Safety
    ///
    /// `parent` is a valid device that outlives the registration.
    pub(crate) unsafe fn register(
        parent: *mut sys::device,
        vendor: Vendor,
        host_minors: &[u32],
        link: &Arc<Link>,
        ram: u64,
        used: &Arc<AtomicU64>,
    ) -> Result<CharacterDevices> {
        let mut reserved = KVec::new();
        for (index, node) in vendor.character_nodes() {
            let minor = match node.minor {
                Minor::Fixed(minor) => minor,
                Minor::OfHostFile => *host_minors.get(usize::from(index)).ok_or(EPROTO)?,
            };
            let file = SessionFile::Character(index);
            let forwarding = Forwarding {
                registry: vendor.on(file).ok_or(EINVAL)?,
                file,
                maps: node.maps,
                link: link.clone(),
                ram,
                used: used.clone(),
            };
            let region = match Region::register(&node, minor) {
                Ok(region) => region,
                Err(error) if error == EBUSY => return Ok(CharacterDevices::none()),
                Err(error) => return Err(error),
            };
            reserved.push(
                Reserved {
                    node,
                    minor,
                    region,
                    forwarding,
                },
                GFP_KERNEL,
            )?;
        }
        let mut registered = KVec::with_capacity(reserved.len(), GFP_KERNEL)?;
        for item in reserved {
            // SAFETY: the caller vouches for `parent`.
            let device = unsafe { Registered::new(parent, item) }?;
            registered.push(device, GFP_KERNEL)?;
        }
        Ok(CharacterDevices {
            _registered: registered,
        })
    }

    /// No character devices, for a GPU whose numbers another GPU of its vendor took.
    fn none() -> CharacterDevices {
        CharacterDevices {
            _registered: KVec::new(),
        }
    }
}

struct CharacterDevice {
    device: Opaque<sys::device>,
    cdev: Opaque<sys::cdev>,
    mode: u16,
    forwarding: Forwarding,
}

struct Region(sys::dev_t);

impl Region {
    fn register(node: &CharacterNode, minor: u32) -> Result<Region> {
        let fits = node.major >> (u32::BITS - sys::MINORBITS) == 0 && minor >> sys::MINORBITS == 0;
        if !fits {
            return Err(EINVAL);
        }
        let number = node.major << sys::MINORBITS | minor;
        // SAFETY: the name is a C string, which the kernel copies.
        let registered =
            unsafe { sys::register_chrdev_region(number, 1, node.name.as_ptr().cast()) };
        to_result(registered).inspect_err(|error| {
            if *error == EBUSY {
                pr_err!(
                    "the number {}:{minor} of {:?} is taken, by another GPU of its vendor or by \
                     another driver, so this GPU has no character devices\n",
                    node.major,
                    node.name
                );
            }
        })?;
        Ok(Region(number))
    }
}

impl Drop for Region {
    fn drop(&mut self) {
        // SAFETY: `register` registered the number.
        unsafe { sys::unregister_chrdev_region(self.0, 1) };
    }
}

/// A reference of the device of a [`CharacterDevice`], whose last reference frees it.
struct DeviceRef(NonNull<CharacterDevice>);

impl DeviceRef {
    fn device(&self) -> *mut sys::device {
        // SAFETY: the reference keeps the character device.
        Opaque::cast_into(unsafe { &raw const (*self.0.as_ptr()).device })
    }

    fn cdev(&self) -> *mut sys::cdev {
        // SAFETY: the reference keeps the character device.
        Opaque::cast_into(unsafe { &raw const (*self.0.as_ptr()).cdev })
    }
}

impl Drop for DeviceRef {
    fn drop(&mut self) {
        // SAFETY: the reference is one of the device, which `release` frees after the last.
        unsafe { sys::put_device(self.device()) };
    }
}

struct Reserved {
    node: CharacterNode,
    minor: u32,
    region: Region,
    forwarding: Forwarding,
}

struct Registered {
    device: DeviceRef,
    _region: Region,
}

// SAFETY: the registration only removes the device, which the driver core allows from any thread.
unsafe impl Send for Registered {}

impl Registered {
    /// # Safety
    ///
    /// `parent` is a valid device that outlives the registration.
    unsafe fn new(parent: *mut sys::device, reserved: Reserved) -> Result<Registered> {
        let Reserved {
            node,
            minor,
            region,
            forwarding,
        } = reserved;
        let allocated = KBox::new(
            CharacterDevice {
                device: Opaque::zeroed(),
                cdev: Opaque::zeroed(),
                mode: node.mode,
                forwarding,
            },
            GFP_KERNEL,
        )?;
        let device = DeviceRef(NonNull::from(KBox::leak(allocated)));
        let dev = device.device();
        // SAFETY: the device is fresh and zeroed, as `device_initialize` takes it (its comment in
        // `drivers/base/core.c` of Linux 7.3.5, checked on 2026-12-18), and from then on, its last reference, which
        // `device` holds, frees the character device through `release`. The caller vouches for
        // `parent`, and the type and the name are static.
        unsafe {
            sys::device_initialize(dev);
            (*dev).devt = region.0;
            (*dev).parent = parent;
            (*dev).type_ = &raw const CHARACTER_TYPE.0;
            (*dev).release = Some(release);
            to_result(match node.minor {
                Minor::Fixed(_) => {
                    sys::dev_set_name(dev, c"%s".as_ptr().cast(), node.name.as_ptr())
                }
                Minor::OfHostFile => {
                    sys::dev_set_name(dev, c"%s%u".as_ptr().cast(), node.name.as_ptr(), minor)
                }
            })?;
            sys::ftlproxy_character_init(device.cdev());
            to_result(sys::cdev_device_add(device.cdev(), dev))?;
        }
        Ok(Registered {
            device,
            _region: region,
        })
    }
}

impl Drop for Registered {
    fn drop(&mut self) {
        // SAFETY: `new` added the cdev and the device. A file that is open keeps the cdev, whose
        // parent the device is (`cdev_device_add` in `fs/char_dev.c` of Linux 7.3.5, checked on
        // 2026-12-18), so the character device stays until the last file closes.
        unsafe { sys::cdev_device_del(self.device.cdev(), self.device.device()) };
    }
}

struct DeviceType(sys::device_type);

// SAFETY: the driver core only reads the type, whose function is static.
unsafe impl Sync for DeviceType {}

static CHARACTER_TYPE: DeviceType = DeviceType(sys::device_type {
    name: ptr::null(),
    groups: ptr::null_mut(),
    uevent: None,
    devnode: Some(devnode),
    release: None,
    pm: ptr::null(),
    need_parent_lock: false,
});

/// # Safety
///
/// `dev` is the device of a [`CharacterDevice`], and `mode` is null or valid for writes.
unsafe extern "C" fn devnode(
    dev: *const sys::device,
    mode: *mut sys::umode_t,
    _uid: *mut sys::kuid_t,
    _gid: *mut sys::kgid_t,
) -> *mut c_char {
    // SAFETY: the type of the device is that of the devices of `Registered::new` alone.
    let device = unsafe {
        kernel::container_of!(
            dev.cast_mut().cast::<Opaque<sys::device>>(),
            CharacterDevice,
            device
        )
    };
    if !mode.is_null() {
        // SAFETY: the caller vouches for `mode`, and the device is valid.
        unsafe { *mode = (*device).mode };
    }
    ptr::null_mut()
}

/// # Safety
///
/// `dev` is the device of a [`CharacterDevice`] whose last reference went.
unsafe extern "C" fn release(dev: *mut sys::device) {
    // SAFETY: `Registered::new` leaked the boxed character device, which nothing uses once the
    // last reference of its device went.
    unsafe {
        let device =
            kernel::container_of!(dev.cast::<Opaque<sys::device>>(), CharacterDevice, device);
        drop(KBox::from_raw(device));
    }
}
