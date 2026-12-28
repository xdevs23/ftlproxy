// SPDX-License-Identifier: GPL-3.0-only

use std::io;

use ftlproxy_wire::Errno;

#[must_use]
pub fn wire_errno_from_raw(raw: i32) -> Errno {
    (u32::try_from(raw).ok().and_then(Errno::new)).unwrap_or(Errno::EIO)
}

#[must_use]
pub fn wire_errno(error: rustix::io::Errno) -> Errno {
    wire_errno_from_raw(error.raw_os_error())
}

#[must_use]
pub fn wire_errno_from_io(error: &io::Error) -> Errno {
    error.raw_os_error().map_or(Errno::EIO, wire_errno_from_raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_system_call_fails_with_its_number_on_the_wire() {
        let invalid = rustix::io::Errno::INVAL;
        assert_eq!(wire_errno(invalid), Errno::EINVAL);
        assert_eq!(wire_errno_from_raw(invalid.raw_os_error()), Errno::EINVAL);
    }

    #[test]
    fn a_number_that_the_wire_does_not_carry_is_eio() {
        assert_eq!(wire_errno_from_raw(0), Errno::EIO);
        let invalid = rustix::io::Errno::INVAL.raw_os_error();
        assert_eq!(wire_errno_from_raw(-invalid), Errno::EIO);
        assert_eq!(wire_errno_from_raw(i32::MIN), Errno::EIO);
    }
}
