// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The data that the guest and a vendor crate use when the guest rewrites the reply to a device
//! query.
//!
//! The guest reads the facts that a rewrite needs: the system memory of the guest, and the clock
//! of the guest around a call. The vendor crate defines the rewrites that use them.

use ftlproxy_uapi::linux;

/// Data that does not have the layout of its query.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Malformed;

/// The system memory that the guest reports in place of the system memory of the host.
#[derive(Clone, Copy, Debug)]
pub struct SystemMemory {
    /// The size in bytes.
    pub total: u64,
    /// The bytes in use.
    pub used: u64,
}

/// The readings of one clock right before a call and right after its reply.
#[derive(Clone, Copy, Debug)]
pub struct Bracket {
    /// Before the call, in nanoseconds.
    pub before: u64,
    /// After the reply, in nanoseconds.
    pub after: u64,
}

/// A POSIX clock that a guest can read. The driver lists which of them it accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum ClockId {
    /// `CLOCK_REALTIME`.
    Realtime = linux::CLOCK_REALTIME.cast_signed(),
    /// `CLOCK_MONOTONIC`.
    Monotonic = linux::CLOCK_MONOTONIC.cast_signed(),
    /// `CLOCK_MONOTONIC_RAW`.
    MonotonicRaw = linux::CLOCK_MONOTONIC_RAW.cast_signed(),
    /// `CLOCK_BOOTTIME`.
    Boottime = linux::CLOCK_BOOTTIME.cast_signed(),
    /// `CLOCK_TAI`.
    Tai = linux::CLOCK_TAI.cast_signed(),
}

impl ClockId {
    /// The Linux clock id.
    #[must_use]
    pub const fn id(self) -> i32 {
        self as i32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clock_has_the_id_that_libc_gives_its_name() {
        for (clock, id) in [
            (ClockId::Realtime, libc::CLOCK_REALTIME),
            (ClockId::Monotonic, libc::CLOCK_MONOTONIC),
            (ClockId::MonotonicRaw, libc::CLOCK_MONOTONIC_RAW),
            (ClockId::Boottime, libc::CLOCK_BOOTTIME),
            (ClockId::Tai, libc::CLOCK_TAI),
        ] {
            assert_eq!(clock.id(), id, "{clock:?}");
        }
    }
}
