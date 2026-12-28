// SPDX-License-Identifier: GPL-2.0-only

//! The ftlproxy driver, which presents a GPU of the host in the guest.

#![no_std]

mod character;
pub mod device;
pub mod display_device;
mod display_fence;
pub mod drm;
mod errno;
mod fence;
mod file_ref;
mod forward;
mod frame_fault;
pub mod function;
mod gem;
mod link;
pub mod pci_driver;
mod queue;
mod region;
mod share;
mod static_ops;
mod sys;
mod user_pages;
mod workqueue;

const __LOG_PREFIX: &[u8] = function::DRIVER_NAME.to_bytes_with_nul();
