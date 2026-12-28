// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

#[cfg(test)]
mod device;
#[cfg(test)]
mod direct;
#[cfg(test)]
mod file_vm;
#[cfg(test)]
mod objects;
#[cfg(test)]
mod recorded_requests;

#[cfg(test)]
fn xe_vendor() -> ftlproxy_vendors_host::Vendor {
    ftlproxy_vendors_host::Vendor::from_drm_name(ftlproxy_xe::DRIVER_NAME.as_bytes()).unwrap()
}

#[cfg(test)]
const HOST_PAGE: std::num::NonZeroU64 = std::num::NonZeroU64::new(4096).unwrap();

#[cfg(test)]
fn unshared() -> std::sync::Arc<ftlproxy_backend_objects::Shares> {
    let release = |export| panic!("{export:?} was released without a share");
    std::sync::Arc::new(ftlproxy_backend_objects::Shares::new(std::sync::Arc::new(
        release,
    )))
}

#[cfg(test)]
fn listed_alone() -> ftlproxy_backend_objects::Listed {
    let ids = ftlproxy_backend_region::SessionIds {
        device: ftlproxy_wire::SessionId(1),
        executor: ftlproxy_wire::SessionId(1),
    };
    std::sync::Arc::<ftlproxy_backend_objects::ExecutorSessions>::default()
        .list(ids)
        .unwrap()
}

#[cfg(test)]
fn no_extensions() -> Vec<u8> {
    let mut list = Vec::new();
    ftlproxy_wire::segment::append(&mut list, &[]).unwrap();
    list
}
