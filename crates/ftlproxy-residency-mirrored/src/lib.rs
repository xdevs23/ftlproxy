// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

mod copied;
mod mirrored;
#[cfg(test)]
mod tests;

pub use mirrored::Mirrored;
