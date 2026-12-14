// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The [`Driver`] that the vendor crate of a driver implements for the guest, and the types that
//! the guest and that crate use when the guest handles the ioctls of the driver.
//!
//! A [`Driver`] lists the ioctls that the guest forwards and the ioctls that the guest runs itself.
//! It provides the [`Rewrite`] that corrects the data that a call returns and the [`Condition`]
//! that a wait of the guest waits for. The guest hands the driver a [`Create`], with which the
//! driver creates an object, and the [`DriverState`] of the file, which the driver reads and sets
//! as it creates the object for memory of the caller. The ioctl that the guest runs itself gets
//! the [`GuestServices`], the services of the guest that it may use.

use ftlproxy_wire::Errno;
use ftlproxy_wire::session::{Compare, ObjectId, QueueId};

use crate::rewrite::{Bracket, ClockId, Malformed, SystemMemory};
use crate::walk::{Operation, Registry};

/// The ioctls that the guest forwards, the ioctls that the guest handles itself, and the rewrites
/// of the data that they return.
pub trait Driver: Registry {
    /// Every ioctl of the driver, as the table that the guest registers with the DRM core. The
    /// ioctl `nr` sits at index `nr - DRM_COMMAND_BASE`, because the DRM core indexes the table of
    /// a driver by number, and an unused number between registered ioctls is `None`. It has at most
    /// `DRM_COMMAND_END - DRM_COMMAND_BASE` entries, the size of the range of driver ioctls.
    fn commands(&self) -> &'static [Option<ftlproxy_uapi::Ioctl>];

    /// Whether the guest forwards the registered ioctl `nr`. A call of any other ioctl fails with
    /// `EINVAL`, as a call of an unregistered one does.
    fn forwards(&self, nr: u32) -> bool;

    /// Runs the ioctl `nr` with the argument bytes `args` and the services `guest`, if the guest
    /// handles it itself, and leaves in `args` what the DRM core copies back to the caller.
    fn local(
        &self,
        nr: u32,
        args: &mut [u8],
        guest: &mut dyn GuestServices,
    ) -> Option<Result<(), Errno>>;

    /// The [`Rewrite`] that the guest applies to the data that calls of `operation` return, if
    /// there is one.
    fn rewrite(&self, operation: Operation) -> Option<&'static Rewrite>;

    /// # Errors
    ///
    /// Fails with the error number of `create`, or with `EIO` for a create that returns no id.
    fn create_memory_object(
        &self,
        size: u64,
        state: &mut DriverState,
        create: &mut Create<'_>,
    ) -> Result<ObjectId, Errno>;
}

/// How the guest rewrites the data that an operation returns.
pub enum Rewrite {
    /// Rewrites the data with the system memory of the guest.
    SystemMemory(fn(&mut [u8], SystemMemory) -> Result<(), Malformed>),
    /// Rewrites the data with the readings of a clock right before the call and right after its
    /// reply.
    Timed {
        /// The clock that the data a call sends asks for, or none when the data is not valid input
        /// of the rewrite or asks for a clock that the driver lacks. The call then fails with
        /// `EINVAL`, as the driver fails such data.
        pick: fn(&[u8]) -> Option<ClockId>,
        /// Rewrites the data with the two readings.
        apply: fn(&mut [u8], Bracket) -> Result<(), Malformed>,
    },
}

/// What a wait waits for: until `(u64 & mask) compare (value & mask)` holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Condition {
    /// The value to compare with.
    pub value: u64,
    /// The bits that the comparison uses.
    pub mask: u64,
    /// The comparison.
    pub compare: Compare,
}

impl Condition {
    /// Whether the condition holds for the `u64` `current`.
    #[must_use]
    pub fn holds(&self, current: u64) -> bool {
        let (current, value) = (current & self.mask, self.value & self.mask);
        match self.compare {
            Compare::Equal => current == value,
            Compare::NotEqual => current != value,
            Compare::Greater => current > value,
            Compare::GreaterOrEqual => current >= value,
            Compare::Less => current < value,
            Compare::LessOrEqual => current <= value,
        }
    }
}

/// The ticks of a sleep that only a wake or a signal ends.
pub const FOREVER: u64 = i64::MAX.unsigned_abs();

/// Runs one call of the ioctl `nr` with the argument bytes that it gets, and leaves in them what
/// the call returned.
pub type Create<'a> = dyn FnMut(u32, &mut [u8]) -> Result<(), Errno> + 'a;

/// The state that a driver has for one file between its calls.
///
/// The guest stores it for each file and hands it to the driver. The word has no meaning to the
/// guest: the driver gives it one, and only the driver reads it. A new file has
/// [`DriverState::default`], the word 0, which the driver reads as the state before it set
/// anything.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DriverState(pub u32);

/// The services of the guest that the handler of an ioctl that the guest runs itself may use.
///
/// The guest runs such an ioctl in the guest alone, on the file of the call and in the memory of
/// the caller. The handler uses the file, the memory, the waits and the clocks of the guest only
/// through these services.
pub trait GuestServices {
    /// # Errors
    ///
    /// Fails with `ENOENT` for a handle that does not exist.
    fn mmap_offset(&mut self, handle: u32) -> Result<u64, Errno>;

    /// # Errors
    ///
    /// Fails with `ENOENT` for a queue that the file does not have.
    fn check_queue(&mut self, queue: QueueId) -> Result<(), Errno>;

    /// Reports whether the queue has been banned by the host driver.
    ///
    /// # Errors
    ///
    /// Fails with `ENOENT` for a queue that the file does not have.
    fn queue_banned(&mut self, queue: QueueId) -> Result<bool, Errno>;

    /// # Errors
    ///
    /// Fails with the error number of a clock that cannot be read.
    fn clock(&mut self, clock: ClockId) -> Result<u64, Errno>;

    /// The ticks of a [`GuestServices::wait`] until `timeout`, which is positive: nanoseconds from
    /// the call, or the time of the monotonic clock in nanoseconds if `absolute`.
    fn ticks(&mut self, timeout: i64, absolute: bool) -> u64;

    /// # Errors
    ///
    /// Fails with `EINVAL` for an address that is not aligned, `EFAULT` for a value that cannot
    /// be read, `EIO` once the queue no longer runs work, `ETIME` once the ticks passed, or the error
    /// number of a signal or of a failed watch.
    fn wait(
        &mut self,
        addr: u64,
        condition: Condition,
        queue: Option<QueueId>,
        ticks: u64,
    ) -> Result<(), Errno>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_comparison_takes_the_masked_bits() {
        let condition = |compare, value, mask| Condition {
            value,
            mask,
            compare,
        };
        assert!(condition(Compare::Equal, 0x1ff, 0xff).holds(0x2ff));
        assert!(condition(Compare::Greater, 1, u64::MAX).holds(2));
        assert!(!condition(Compare::Less, 1, u64::MAX).holds(2));
        assert!(condition(Compare::NotEqual, 0, 1).holds(1));
        assert!(condition(Compare::GreaterOrEqual, 2, u64::MAX).holds(2));
        assert!(condition(Compare::LessOrEqual, 2, u64::MAX).holds(2));
    }
}
