// SPDX-License-Identifier: GPL-2.0-only

use ftlproxy_wire::Errno;
use kernel::prelude::*;

pub(crate) fn error(errno: Errno) -> Error {
    Error::from_errno(-errno.raw_os_error())
}

pub(crate) fn errno(error: Error) -> Errno {
    Errno::new(error.to_errno().unsigned_abs()).unwrap_or(Errno::EIO)
}
