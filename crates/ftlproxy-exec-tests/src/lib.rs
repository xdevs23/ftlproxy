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
fn xe_vendor() -> ftlproxy_vendors_host::Vendor {
    ftlproxy_vendors_host::Vendor::from_drm_name(ftlproxy_xe::DRIVER_NAME.as_bytes()).unwrap()
}

#[cfg(test)]
fn no_extensions() -> Vec<u8> {
    let mut list = Vec::new();
    ftlproxy_wire::segment::append(&mut list, &[]).unwrap();
    list
}
