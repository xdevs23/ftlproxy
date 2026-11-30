// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_wire::pages;

mod binds;
mod completions;
mod policy;
mod recording_session;
mod region;
mod setup;
mod shares;
mod watches;

const PAGE: u64 = pages::PAGE_SIZE as u64;
const RAM: u64 = 0x10_0000;
