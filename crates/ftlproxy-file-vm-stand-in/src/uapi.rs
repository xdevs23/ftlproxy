// SPDX-License-Identifier: GPL-3.0-only

//! The argument structs and the commands of the stand-in driver.

use ftlproxy_uapi::drm::{
    _IOC_DIRSHIFT, _IOC_NRSHIFT, _IOC_READ, _IOC_SIZESHIFT, _IOC_TYPESHIFT, _IOC_WRITE,
    DRM_COMMAND_BASE, DRM_IOCTL_BASE,
};
use ftlproxy_uapi::narrow_u32;
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

/// Creates an object of `size` bytes, in guest RAM unless `flags` has [`GEM_CREATE_HOST`], and
/// writes its handle.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(C)]
pub struct GemCreate {
    pub size: u64,
    pub flags: u32,
    pub handle: u32,
}

/// The flag of [`GemCreate`] that places the object on the host.
pub const GEM_CREATE_HOST: u32 = 1;

/// The flag of [`GemCreate`] that makes the object private to the implicit VM of the file,
/// refusing to export it.
pub const GEM_CREATE_VM_PRIVATE: u32 = 2;

/// Creates a queue in the implicit VM of the file, and writes its id.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(C)]
pub struct QueueCreate {
    pub queue: u32,
    pub pad: u32,
}

/// Destroys the queue `queue`.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(C)]
pub struct QueueDestroy {
    pub queue: u32,
    pub pad: u32,
}

/// Runs the `num_ops` operations at `ops` on the GPU addresses of the implicit VM of the file:
/// the struct names no VM.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(C)]
pub struct Va {
    pub num_ops: u32,
    pub pad: u32,
    pub ops: u64,
}

/// One operation of a [`Va`]: [`VA_OP_MAP`] maps the `range` bytes from `addr` on to the object
/// `handle` from `offset` on, [`VA_OP_MAP_MEMORY`] to the memory of the caller at `offset`, and
/// [`VA_OP_UNMAP`] unmaps them.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(C)]
pub struct VaOp {
    pub handle: u32,
    pub op: u32,
    pub offset: u64,
    pub addr: u64,
    pub range: u64,
}

/// The operation of a [`VaOp`] that maps an object.
pub const VA_OP_MAP: u32 = 1;

/// The operation of a [`VaOp`] that maps memory of the caller.
pub const VA_OP_MAP_MEMORY: u32 = 2;

/// The operation of a [`VaOp`] that unmaps a range.
pub const VA_OP_UNMAP: u32 = 3;

/// Runs the batch at `address` on the queue `queue`, with the `num_syncs` sync entries at `syncs`.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(C)]
pub struct Submit {
    pub queue: u32,
    pub num_syncs: u32,
    pub syncs: u64,
    pub address: u64,
}

/// A sync entry of a [`Submit`]: a wait for or, with [`SYNC_SIGNAL`], a signal of the point
/// `point` of the timeline syncobj `handle`, or with [`SYNC_USER_FENCE`] as well, the write of
/// `point` to `addr`.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(C)]
pub struct SyncEntry {
    pub handle: u32,
    pub flags: u32,
    pub point: u64,
    pub addr: u64,
}

/// The flag of a [`SyncEntry`] that signals.
pub const SYNC_SIGNAL: u32 = 1;

/// The flag of a [`SyncEntry`] that writes a user fence.
pub const SYNC_USER_FENCE: u32 = 2;

const fn iowr(nr: u32, size: usize) -> u32 {
    ((_IOC_READ | _IOC_WRITE) << _IOC_DIRSHIFT)
        | (narrow_u32(size as u64) << _IOC_SIZESHIFT)
        | ((DRM_IOCTL_BASE as u32) << _IOC_TYPESHIFT)
        | (nr << _IOC_NRSHIFT)
}

/// The command of [`GemCreate`].
pub const IOCTL_GEM_CREATE: u32 = iowr(DRM_COMMAND_BASE, size_of::<GemCreate>());

/// The command of [`QueueCreate`].
pub const IOCTL_QUEUE_CREATE: u32 = iowr(DRM_COMMAND_BASE + 1, size_of::<QueueCreate>());

/// The command of [`QueueDestroy`].
pub const IOCTL_QUEUE_DESTROY: u32 = iowr(DRM_COMMAND_BASE + 2, size_of::<QueueDestroy>());

/// The command of [`Va`].
pub const IOCTL_VA: u32 = iowr(DRM_COMMAND_BASE + 3, size_of::<Va>());

/// The command of [`Submit`].
pub const IOCTL_SUBMIT: u32 = iowr(DRM_COMMAND_BASE + 4, size_of::<Submit>());
