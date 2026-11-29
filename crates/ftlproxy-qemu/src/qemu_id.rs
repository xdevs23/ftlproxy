// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;

// QEMU 11.1.2 id_wellformed in util/id.c; checked on 2026-11-24.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QemuId<'a>(&'a str);

impl<'a> QemuId<'a> {
    /// # Errors
    ///
    /// Fails for an id that does not have the form of a QEMU id.
    pub const fn new(id: &'a str) -> Result<QemuId<'a>, QemuIdUnfit> {
        let [first, rest @ ..] = id.as_bytes() else {
            return Err(QemuIdUnfit);
        };
        if !first.is_ascii_alphabetic() {
            return Err(QemuIdUnfit);
        }
        let mut index = 0;
        while index < rest.len() {
            let byte = rest[index];
            if !(byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_')) {
                return Err(QemuIdUnfit);
            }
            index += 1;
        }
        Ok(QemuId(id))
    }

    #[must_use]
    pub const fn as_str(self) -> &'a str {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QemuIdUnfit;

impl fmt::Display for QemuIdUnfit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "a QEMU id, such as the mount tag of a share, starts with an ASCII letter and has \
             only ASCII letters, digits, '-', '.' and '_' after it",
        )
    }
}

impl Error for QemuIdUnfit {}
