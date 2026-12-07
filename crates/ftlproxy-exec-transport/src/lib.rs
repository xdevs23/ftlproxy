// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

mod address;
mod clients;
mod connect_error;
mod listener;
mod named_tasks;
mod remote;
mod runtime;
mod serve_error;
mod server;
mod shutdown;
mod stream;
#[cfg(test)]
mod tests;

pub use address::{Address, ParseAddressError, TcpAddress, Transport};
pub use connect_error::ConnectError;
pub use listener::Listener;
pub use remote::Remote;
pub use serve_error::ServeError;
pub use server::{Listening, Server};
pub use shutdown::{Shutdown, ShutdownHandle};
