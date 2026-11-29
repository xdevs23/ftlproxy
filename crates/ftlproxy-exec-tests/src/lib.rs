// SPDX-License-Identifier: GPL-3.0-only

#[cfg(test)]
mod emulated;
#[cfg(test)]
mod fake;
#[cfg(test)]
mod local;
#[cfg(test)]
mod source;

#[cfg(test)]
const XE: ftlproxy_vendors::Vendor = ftlproxy_vendors::Vendor::Xe(ftlproxy_xe::Xe);

#[cfg(test)]
fn no_extensions() -> Vec<u8> {
    let mut list = Vec::new();
    ftlproxy_wire::segment::append(&mut list, &[]).unwrap();
    list
}
