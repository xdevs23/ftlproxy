// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

mod clients;
mod connect_error;
mod link;
mod remote;
mod server;
#[cfg(test)]
mod tests;

pub use connect_error::ConnectError;
pub use link::{Address, ParseAddressError};
pub use remote::Remote;
pub use server::{Listener, Server};
