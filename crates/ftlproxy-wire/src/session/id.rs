// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use core::fmt;
use core::num::NonZeroU32;

use crate::WireError;

/// A buffer object of a session, by the id that the executor gave it. No object has the id 0,
/// which frames take for no object.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ObjectId(pub NonZeroU32);

/// A VM of a session, by the id that the kernel gave it. A driver gives no VM the id 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VmId(pub NonZeroU32);

/// A VM of a session: one that an ioctl of the session created, or the implicit VM that the open
/// DRM file of the session owns, which drivers without an ioctl that creates VMs bind into.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SessionVm {
    /// A VM that an ioctl of the session created, by its id.
    Created(VmId),
    /// The implicit VM of the open DRM file.
    OfFile,
}

/// A queue of a session, by the id that the executor gave it. No queue has the id 0, which
/// the frames take for no queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct QueueId(pub NonZeroU32);

/// A watch of a session, by the id that the executor chose for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WatchId(pub u32);

/// An export of a host object, by the id that the host service gave it. The export holds the host
/// object for the sessions that import it until the executor releases it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ExportId(pub u32);

/// An exported display timeline of a session, by the id that the executor gave it. No timeline
/// has the id 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TimelineId(pub NonZeroU32);

impl fmt::Display for ObjectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl fmt::Display for VmId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl fmt::Display for QueueId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl fmt::Display for WatchId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl fmt::Display for ExportId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl fmt::Display for TimelineId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl ObjectId {
    /// The object of the id `raw`, unless it is 0.
    #[must_use]
    pub const fn new(raw: u32) -> Option<ObjectId> {
        match NonZeroU32::new(raw) {
            Some(id) => Some(ObjectId(id)),
            None => None,
        }
    }

    /// The id as a number.
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0.get()
    }

    pub(crate) fn read(raw: u32) -> Result<ObjectId, WireError> {
        ObjectId::new(raw).ok_or(WireError::Malformed)
    }
}

impl VmId {
    /// The VM of the id `raw`, unless it is 0.
    #[must_use]
    pub const fn new(raw: u32) -> Option<VmId> {
        match NonZeroU32::new(raw) {
            Some(id) => Some(VmId(id)),
            None => None,
        }
    }

    /// The id as a number.
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0.get()
    }
}

impl SessionVm {
    pub(crate) fn raw(self) -> u32 {
        match self {
            SessionVm::Created(vm) => vm.get(),
            SessionVm::OfFile => 0,
        }
    }

    pub(crate) fn from_raw(raw: u32) -> SessionVm {
        VmId::new(raw).map_or(SessionVm::OfFile, SessionVm::Created)
    }
}

impl QueueId {
    /// The queue of the id `raw`, unless it is 0.
    #[must_use]
    pub const fn new(raw: u32) -> Option<QueueId> {
        match NonZeroU32::new(raw) {
            Some(id) => Some(QueueId(id)),
            None => None,
        }
    }

    /// The id as a number.
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0.get()
    }

    pub(super) fn raw(queue: Option<QueueId>) -> u32 {
        queue.map_or(0, QueueId::get)
    }

    pub(crate) fn read(raw: u32) -> Result<QueueId, WireError> {
        QueueId::new(raw).ok_or(WireError::Malformed)
    }
}

impl TimelineId {
    /// The timeline of the id `raw`, unless it is 0.
    #[must_use]
    pub const fn new(raw: u32) -> Option<TimelineId> {
        match NonZeroU32::new(raw) {
            Some(id) => Some(TimelineId(id)),
            None => None,
        }
    }

    /// The id as a number.
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0.get()
    }

    pub(crate) fn read(raw: u32) -> Result<TimelineId, WireError> {
        TimelineId::new(raw).ok_or(WireError::Malformed)
    }
}
