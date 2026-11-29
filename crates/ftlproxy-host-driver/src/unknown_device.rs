// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnknownDevice {
    ReplyMalformed,
    GenerationUnreported,
    GenerationUnlisted(u16),
}

impl fmt::Display for UnknownDevice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UnknownDevice::ReplyMalformed => {
                f.write_str("the reply of the device to the query of what it is does not parse")
            }
            UnknownDevice::GenerationUnreported => f.write_str(
                "the reply of the device to the query of what it is does not name its generation",
            ),
            UnknownDevice::GenerationUnlisted(generation) => write!(
                f,
                "the table of devices of the vendor does not list the generation {generation} of \
                 the device"
            ),
        }
    }
}

impl Error for UnknownDevice {}
