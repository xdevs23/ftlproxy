// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_uapi::drm::DRM_IOCTL_GEM_CLOSE;
use ftlproxy_uapi::ioc_nr;
use ftlproxy_uapi_xe::DRM_XE_VM_BIND_OP_MAP;

mod in_place;
mod long_running;
mod losses;
mod read_back;
mod recording_session;
mod region;
mod setup;
mod shares;
mod watches;
mod writes;

const PAGE_SIZE: u64 = ftlproxy_wire::pages::PAGE_SIZE as u64;
const GEM_CLOSE: u32 = ioc_nr(DRM_IOCTL_GEM_CLOSE);

const RAM: u64 = 0x10_0000;
const RAM_LEN: usize = 0x10_0000;

const MAP: u32 = DRM_XE_VM_BIND_OP_MAP;
