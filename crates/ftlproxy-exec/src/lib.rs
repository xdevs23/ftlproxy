// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

mod open_error;
mod policed_local;
mod source;
#[cfg(test)]
mod tests;

pub use open_error::OpenError;
pub use policed_local::open_policed_local;
pub use source::{Opened, Source, SourceKind};

pub const DEVICE_UNANSWERED_NEXT_STEP: &str =
    "check the device of the executor, such as in the kernel log of its machine";
