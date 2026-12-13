// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

mod client;
mod protocol;
mod server;
#[cfg(test)]
mod tests;

pub use client::{ClientError, RedeemClient};
pub use ftlproxy_inherited_fd::PeerCredentials;
pub use protocol::PROTOCOL_VERSION;
pub use server::{Redeemer, Server, ServerError, Shutdown};
