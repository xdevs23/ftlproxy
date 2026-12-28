// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The structs of the `NVIF` ioctl of nouveau, after `include/nvif/ioctl.h`, `include/nvif/cl0080.h`
//! and `include/nvif/class.h` in `drivers/gpu/drm/nouveau` of Linux 7.3.5, read 2026-12-17. A call
//! sends a header and the data of its type, and sets their size in its command.

use ftlproxy_uapi::drm::{DRM_COMMAND_BASE, DRM_IOCTL_BASE};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

use crate::DRM_NOUVEAU_NVIF;

/// The header of every `NVIF` call.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(C)]
pub struct NvifIoctlV0 {
    /// The version of the header.
    pub version: u8,
    /// What the call does: [`NVIF_IOCTL_V0_SCLASS`], [`NVIF_IOCTL_V0_NEW`],
    /// [`NVIF_IOCTL_V0_DEL`] or [`NVIF_IOCTL_V0_MTHD`].
    pub type_: u8,
    /// Padding.
    pub pad02: [u8; 4],
    /// The owner of the object of the call.
    pub owner: u8,
    /// [`NVIF_IOCTL_V0_ROUTE_NVIF`] for an object of the client, or
    /// [`NVIF_IOCTL_V0_ROUTE_HIDDEN`] for the channel in `token`.
    pub route: u8,
    /// The channel of a call with [`NVIF_IOCTL_V0_ROUTE_HIDDEN`].
    pub token: u64,
    /// The value with which the caller named the object of the call when it created it.
    pub object: u64,
}

/// The data of an [`NVIF_IOCTL_V0_SCLASS`] call, which `count` [`NvifIoctlSclassOclassV0`]
/// follow.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(C)]
pub struct NvifIoctlSclassV0 {
    /// The version of the data.
    pub version: u8,
    /// The number of classes that follow, which the callee replaces with the number of classes of
    /// the channel.
    pub count: u8,
    /// Padding.
    pub pad02: [u8; 6],
}

/// One class that an [`NVIF_IOCTL_V0_SCLASS`] call returns.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(C)]
pub struct NvifIoctlSclassOclassV0 {
    /// The class.
    pub oclass: i32,
    /// The lowest version of the class.
    pub minver: i16,
    /// The highest version of the class.
    pub maxver: i16,
}

/// The data of an [`NVIF_IOCTL_V0_NEW`] call, which the data of the class follows.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(C)]
pub struct NvifIoctlNewV0 {
    /// The version of the data.
    pub version: u8,
    /// Padding.
    pub pad01: [u8; 6],
    /// The route of the events of the new object.
    pub route: u8,
    /// The token of the events of the new object.
    pub token: u64,
    /// The value with which the caller names the new object.
    pub object: u64,
    /// The handle of the new object in the channel.
    pub handle: u32,
    /// The class of the new object.
    pub oclass: i32,
}

/// The data of an [`NVIF_IOCTL_V0_MTHD`] call, which the data of the method follows.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(C)]
pub struct NvifIoctlMthdV0 {
    /// The version of the data.
    pub version: u8,
    /// The method.
    pub method: u8,
    /// Padding.
    pub pad02: [u8; 6],
}

/// The data of the method [`NV_DEVICE_V0_INFO`], which the callee fills.
#[derive(Clone, Copy, Debug, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout)]
#[repr(C)]
pub struct NvDeviceInfoV0 {
    /// The version of the data.
    pub version: u8,
    /// How the device is attached.
    pub platform: u8,
    /// The chipset.
    pub chipset: u16,
    /// The revision of the chipset.
    pub revision: u8,
    /// The family of the chipset.
    pub family: u8,
    /// Padding.
    pub pad06: [u8; 2],
    /// The bytes of memory of the device.
    pub ram_size: u64,
    /// The bytes of memory of the device that clients can allocate.
    pub ram_user: u64,
    /// The name of the chipset.
    pub chip: [u8; 16],
    /// The name of the device.
    pub name: [u8; 64],
}

/// The type of [`NvifIoctlV0`] that lists the classes of a channel.
pub const NVIF_IOCTL_V0_SCLASS: u8 = 0x01;
/// The type of [`NvifIoctlV0`] that creates an object.
pub const NVIF_IOCTL_V0_NEW: u8 = 0x02;
/// The type of [`NvifIoctlV0`] that deletes an object.
pub const NVIF_IOCTL_V0_DEL: u8 = 0x03;
/// The type of [`NvifIoctlV0`] that calls a method of an object.
pub const NVIF_IOCTL_V0_MTHD: u8 = 0x04;

/// The owner of [`NvifIoctlV0`] that matches an object of any owner.
pub const NVIF_IOCTL_V0_OWNER_ANY: u8 = 0xff;

/// The route of [`NvifIoctlV0`] to an object of the client.
pub const NVIF_IOCTL_V0_ROUTE_NVIF: u8 = 0x00;
/// The route of [`NvifIoctlV0`] to the channel in its `token`.
pub const NVIF_IOCTL_V0_ROUTE_HIDDEN: u8 = 0xff;

/// The class of a device object.
pub const NV_DEVICE: i32 = 0x0000_0080;
/// The method of a device object that returns [`NvDeviceInfoV0`].
pub const NV_DEVICE_V0_INFO: u8 = 0x00;

/// The command of `NVIF` with the size of [`NvifIoctlV0`]. A call sets the size of the header and
/// its data in its command.
pub const DRM_IOCTL_NOUVEAU_NVIF: u32 = {
    let [nr, 0, 0, 0] = (DRM_COMMAND_BASE + DRM_NOUVEAU_NVIF).to_le_bytes() else {
        panic!("an NVIF ioctl number beyond 8 bits")
    };
    ftlproxy_uapi::iowr::<NvifIoctlV0>(DRM_IOCTL_BASE, nr)
};

const _: () = assert!(size_of::<NvifIoctlV0>() == 24);
const _: () = assert!(size_of::<NvifIoctlSclassV0>() == 8);
const _: () = assert!(size_of::<NvifIoctlSclassOclassV0>() == 8);
const _: () = assert!(size_of::<NvifIoctlNewV0>() == 32);
const _: () = assert!(size_of::<NvifIoctlMthdV0>() == 8);
const _: () = assert!(size_of::<NvDeviceInfoV0>() == 104);
