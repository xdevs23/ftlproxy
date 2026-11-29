// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

#[cfg(test)]
mod device;
#[cfg(test)]
mod direct;
#[cfg(test)]
mod objects;
#[cfg(test)]
mod recorded_requests;

#[cfg(test)]
const XE: ftlproxy_vendors::Vendor = ftlproxy_vendors::Vendor::Xe(ftlproxy_xe::Xe);

#[cfg(test)]
const HOST_PAGE: std::num::NonZeroU64 = std::num::NonZeroU64::new(4096).unwrap();

#[cfg(test)]
fn no_extensions() -> Vec<u8> {
    let mut list = Vec::new();
    ftlproxy_wire::segment::append(&mut list, &[]).unwrap();
    list
}
