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

/// Input arm of [`UnionOp`]: its first 16 bytes overlap [`UnionOpOut`].
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(C)]
pub struct UnionOpIn {
    pub handle: u32,
    pub must_be_zero: u32,
    pub data_ptr: u64,
    pub data_len: u32,
    pub tail_handle: u32,
    pub tail_ptr: u64,
    pub tail_len: u32,
    pub pad: u32,
}

/// Output arm of [`UnionOp`]: occupies the first 16 bytes of [`UnionOp`] on success.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(C)]
pub struct UnionOpOut {
    pub result_id: u32,
    pub status: u32,
    pub sequence: u64,
}

/// Union argument struct of [`IOCTL_UNION_OP`].
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(C)]
pub struct UnionOp {
    pub bytes: [u64; 5],
}

const _: () = assert!(size_of::<UnionOp>() == size_of::<UnionOpIn>());
const _: () = assert!(size_of::<UnionOpOut>() == 16);

/// Top-level argument struct of [`IOCTL_POINTER_TREE`]: an input pointer array of [`PointerGroup`]
/// followed by a trailing input blob.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(C)]
pub struct PointerTree {
    pub num_groups: u32,
    pub tail_len: u32,
    pub groups: u64,
    pub tail_blob: u64,
}

/// Level-1 element of [`PointerTree`], containing an object handle and a nested [`PointerItem`]
/// array.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(C)]
pub struct PointerGroup {
    pub handle: u32,
    pub num_items: u32,
    pub items: u64,
}

/// Level-2 element of [`PointerGroup`], containing a nested input blob.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(C)]
pub struct PointerItem {
    pub tag: u32,
    pub data_len: u32,
    pub data: u64,
}

/// Input arm of [`RecordSubmit`]: submits `num_records` tagged records on `queue`.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(C)]
pub struct RecordSubmitIn {
    pub queue: u32,
    pub num_records: u32,
    pub records: u64,
}

/// Output arm of [`RecordSubmit`]: returns a submission sequence number overlapping `queue` and
/// `num_records`.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(C)]
pub struct RecordSubmitOut {
    pub seq: u64,
}

/// Union argument struct of [`IOCTL_RECORD_SUBMIT`].
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(C)]
pub struct RecordSubmit {
    pub bytes: [u64; 2],
}

const _: () = assert!(size_of::<RecordSubmit>() == size_of::<RecordSubmitIn>());
const _: () = assert!(size_of::<RecordSubmitOut>() == 8);

/// One tagged record of [`RecordSubmit`].
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(C)]
pub struct SubmitRecord {
    pub kind: u32,
    pub count: u32,
    pub payload: u64,
}

/// Record kind of [`SubmitRecord`] carrying [`BatchInfo`] payloads.
pub const RECORD_KIND_BATCH: u32 = 1;

/// Record kind of [`SubmitRecord`] carrying timeline wait [`SyncPoint`] entries.
pub const RECORD_KIND_WAIT: u32 = 2;

/// Record kind of [`SubmitRecord`] carrying timeline signal [`SyncPoint`] entries.
pub const RECORD_KIND_SIGNAL: u32 = 3;

/// One batch payload element of a [`RECORD_KIND_BATCH`] record.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(C)]
pub struct BatchInfo {
    pub handle: u32,
    pub pad: u32,
    pub address: u64,
}

/// One timeline syncobj point of a [`RECORD_KIND_WAIT`] or [`RECORD_KIND_SIGNAL`] record.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(C)]
pub struct SyncPoint {
    pub handle: u32,
    pub pad: u32,
    pub point: u64,
}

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

/// The command of [`UnionOp`].
pub const IOCTL_UNION_OP: u32 = iowr(DRM_COMMAND_BASE + 5, size_of::<UnionOp>());

/// The command of [`PointerTree`].
pub const IOCTL_POINTER_TREE: u32 = iowr(DRM_COMMAND_BASE + 6, size_of::<PointerTree>());

/// The command of [`RecordSubmit`].
pub const IOCTL_RECORD_SUBMIT: u32 = iowr(DRM_COMMAND_BASE + 7, size_of::<RecordSubmit>());
