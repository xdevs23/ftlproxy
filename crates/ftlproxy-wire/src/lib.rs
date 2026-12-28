// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! Messages between the guest module, the backend and the host executor.

#![no_std]
#![forbid(unsafe_code)]

#[cfg(any(test, feature = "alloc"))]
extern crate alloc;

use core::error::Error;
use core::ffi::CStr;
use core::fmt;
use core::num::NonZeroU32;
use core::ops::DerefMut;
use core::sync::atomic::{AtomicU32, Ordering};

use ftlproxy_uapi::linux;

mod character_minors;
mod control;
mod frame;
mod message;
pub mod pages;
mod pci;
pub mod segment;
pub mod session;
mod session_file;
pub mod span;
#[cfg(test)]
mod tests;

pub use character_minors::CharacterMinors;
pub use control::{
    ClientToken, ControlReply, ControlRequest, EXECUTOR_PROTOCOL_VERSION, Health, Status,
};
pub use frame::{HEADER_LEN, frame_len, frame_request};
pub use ftlproxy_display_uapi::DisplayToken;
pub use message::{
    CANCEL_WATCH_LEN, Call, Called, DeviceIdentity, DrmVersion, EVENT_LEN, Event, HELLO_REPLY_LEN,
    HOLD_ACK_LEN, Identity, Loss, MAP_FILE_LEN, OBJECT_REQUEST_LEN, REPLY_LEN, Reply, Request,
    SHARE_REQUEST_LEN, SessionObject, UNMAP_FILE_LEN, call_len, called_len, max_called_segments,
};
pub use pci::{PCI_CONFIG_HEADER_LEN, PciConfigHeader};
pub use session_file::SessionFile;

/// The version of the guest protocol. Both ends of a link must use the same one.
pub const PROTOCOL_VERSION: u32 = 11;

/// The id of the only shared memory region of the transport device.
pub const SHM_ID: u8 = 0;

/// The ID that the virtio specification assigns to a parameter server. Linux has no driver for
/// it and QEMU 11.1 has no device for it, and QEMU 11.1 aborts on an ID that its table of device
/// names lacks, which rules out every unassigned ID.
pub const VIRTIO_DEVICE_ID: u16 = 38;

/// The PCI vendor ID of every virtio function.
pub const VIRTIO_PCI_VENDOR: u16 = 0x1af4;

/// A modern virtio-pci function has `0x1040` plus its virtio device ID (virtio 1.2, section
/// 4.1.2.1).
pub const VIRTIO_PCI_DEVICE: u16 = 0x1040 + VIRTIO_DEVICE_ID;

const REQUESTS_IN_FLIGHT: u16 = 128;
const DESCRIPTORS_PER_REQUEST: u16 = 2;

/// The number of descriptors of each virtqueue of the transport device.
pub const QUEUE_SIZE: u16 = REQUESTS_IN_FLIGHT * DESCRIPTORS_PER_REQUEST;

/// The virtqueues of the transport device, each at its index on the device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum Queue {
    /// Requests from the guest and their replies.
    Requests = 0,
    /// Events from the backend, into buffers the guest posts in advance.
    Events = 1,
}

impl Queue {
    /// Every queue, at its index.
    pub const ALL: [Queue; 2] = [Queue::Requests, Queue::Events];

    /// The index of the queue on the device.
    #[must_use]
    pub const fn index(self) -> u16 {
        self as u16
    }

    /// The name of the queue, as the guest names it to the virtio core.
    #[must_use]
    pub const fn name(self) -> &'static CStr {
        match self {
            Queue::Requests => c"requests",
            Queue::Events => c"events",
        }
    }
}

/// A session: the host counterpart of one open guest file of a device.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SessionId(pub u32);

/// The file descriptor -1, which names no open file. A call that names the file of a session by
/// its id names no session with it, so no session has it as its id.
pub const NO_FILE: u32 = u32::MAX;

/// The ids that a device or an executor hands its sessions, from 1 up, each once and none of them
/// [`NO_FILE`].
#[derive(Debug, Default)]
pub struct SessionIds(AtomicU32);

impl SessionIds {
    /// The id of a new session, or `None` once every id is taken.
    pub fn next(&self) -> Option<SessionId> {
        let after = |last: u32| last.checked_add(1).filter(|&next| next != NO_FILE);
        let last = self
            .0
            .try_update(Ordering::Relaxed, Ordering::Relaxed, after)
            .ok()?;
        after(last).map(SessionId)
    }
}

/// A share of a host object between the sessions of the device, by the id that the guest chose
/// for it. An id names one share of the device at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ShareId(pub u64);

/// The id that pairs a request with its reply. Events have 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RequestId(pub u64);

/// A Linux error number, from 1 to `i32::MAX`, the largest number of an error of the system.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize), serde(transparent))]
pub struct Errno(NonZeroU32);

impl Errno {
    /// Operation not permitted.
    pub const EPERM: Errno = Errno::known(linux::EPERM);
    /// No such file or directory: no object or watch of that id.
    pub const ENOENT: Errno = Errno::known(linux::ENOENT);
    /// No such process: the target thread already exited.
    pub const ESRCH: Errno = Errno::known(linux::ESRCH);
    /// Argument list too long: more links of an extension chain than the callee accepts.
    pub const E2BIG: Errno = Errno::known(linux::E2BIG);
    /// Bad file descriptor.
    pub const EBADF: Errno = Errno::known(linux::EBADF);
    /// Interrupted system call.
    pub const EINTR: Errno = Errno::known(linux::EINTR);
    /// I/O error.
    pub const EIO: Errno = Errno::known(linux::EIO);
    /// Try again: a state that another call is about to change.
    pub const EAGAIN: Errno = Errno::known(linux::EAGAIN);
    /// Out of memory.
    pub const ENOMEM: Errno = Errno::known(linux::ENOMEM);
    /// Device or resource busy: a watch of that id runs.
    pub const EBUSY: Errno = Errno::known(linux::EBUSY);
    /// File exists: an id that names something already.
    pub const EEXIST: Errno = Errno::known(linux::EEXIST);
    /// Invalid cross-device link: a resource belongs to a different device.
    pub const EXDEV: Errno = Errno::known(linux::EXDEV);
    /// Permission denied.
    pub const EACCES: Errno = Errno::known(linux::EACCES);
    /// Bad address.
    pub const EFAULT: Errno = Errno::known(linux::EFAULT);
    /// No such device.
    pub const ENODEV: Errno = Errno::known(linux::ENODEV);
    /// Invalid argument.
    pub const EINVAL: Errno = Errno::known(linux::EINVAL);
    /// No space left on device: a configured limit on resources was reached.
    pub const ENOSPC: Errno = Errno::known(linux::ENOSPC);
    /// Function not implemented.
    pub const ENOSYS: Errno = Errno::known(linux::ENOSYS);
    /// Operation not supported.
    pub const EOPNOTSUPP: Errno = Errno::known(linux::EOPNOTSUPP);
    /// Operation canceled.
    pub const ECANCELED: Errno = Errno::known(linux::ECANCELED);
    /// Protocol error.
    pub const EPROTO: Errno = Errno::known(linux::EPROTO);
    /// Timer expired: a wait whose timeout ran out.
    pub const ETIME: Errno = Errno::known(linux::ETIME);

    /// The error number `value`, if it is one.
    #[must_use]
    pub const fn new(value: u32) -> Option<Errno> {
        match NonZeroU32::new(value) {
            Some(number) if value <= i32::MAX.cast_unsigned() => Some(Errno(number)),
            _ => None,
        }
    }

    /// The number, positive.
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0.get()
    }

    /// The number as an error of the system has it.
    #[must_use]
    pub const fn raw_os_error(self) -> i32 {
        self.0.get().cast_signed()
    }

    const fn known(value: u32) -> Errno {
        match Errno::new(value) {
            Some(errno) => errno,
            None => panic!("not an error number"),
        }
    }
}

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for Errno {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Errno, D::Error> {
        let value = u32::deserialize(deserializer)?;
        Errno::new(value).ok_or_else(|| {
            serde::de::Error::invalid_value(
                serde::de::Unexpected::Unsigned(value.into()),
                &"an error number from 1 to i32::MAX",
            )
        })
    }
}

/// A buffer that the embedding provides: a kernel vector in the module, a `Vec` in userspace.
pub trait Buffer: DerefMut<Target = [u8]> {
    /// # Errors
    ///
    /// Fails without memory for the bytes.
    fn append(&mut self, bytes: &[u8]) -> Result<(), OutOfMemory>;

    /// # Errors
    ///
    /// Fails without memory for the bytes.
    fn grow(&mut self, len: usize) -> Result<&mut [u8], OutOfMemory>;
}

#[cfg(any(test, feature = "alloc"))]
impl Buffer for alloc::vec::Vec<u8> {
    fn append(&mut self, bytes: &[u8]) -> Result<(), OutOfMemory> {
        self.extend_from_slice(bytes);
        Ok(())
    }

    fn grow(&mut self, len: usize) -> Result<&mut [u8], OutOfMemory> {
        let start = self.len();
        self.resize(start.checked_add(len).ok_or(OutOfMemory)?, 0);
        Ok(&mut self[start..])
    }
}

/// A frame does not fit: the buffer could not grow, or a part is longer than the 32-bit lengths of
/// the format allow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutOfMemory;

/// Bytes that are not a frame of the expected direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WireError {
    /// The bytes end before the frame or one of its parts does.
    Truncated,
    /// The frame has bytes after its last part.
    Trailing,
    /// The kind is unknown, or belongs to the other direction.
    UnexpectedKind(u16),
    /// A field has a value its kind does not allow.
    Malformed,
    /// The reply belongs to the request with this id, not to the one it was read for.
    OtherRequest(RequestId),
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WireError::Truncated => f.write_str("the bytes end before the frame or a part of it"),
            WireError::Trailing => f.write_str("the frame has bytes after its last part"),
            WireError::UnexpectedKind(kind) => write!(
                f,
                "the kind {kind} is unknown, or belongs to the other direction"
            ),
            WireError::Malformed => f.write_str("a field has a value that its kind does not allow"),
            WireError::OtherRequest(RequestId(id)) => {
                write!(f, "the reply belongs to the request {id}")
            }
        }
    }
}

impl Error for WireError {}
