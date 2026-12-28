// SPDX-License-Identifier: GPL-3.0-only

use std::sync::Arc;

use ftlproxy_core::rewrite::ClockId;
use ftlproxy_exec_local::SessionTables;
use ftlproxy_executor::{Session, discard_events};
use ftlproxy_host_driver::page_size;
use ftlproxy_uapi_xe::*;
use ftlproxy_wire::segment::Segments;
use ftlproxy_wire::{Called, Errno, SessionId};
use ftlproxy_xe::nr::DEVICE_QUERY;
use zerocopy::{FromBytes, IntoBytes};

use super::{LocalSession, list};
use crate::fake::{FakeNode, node_file};
use crate::xe_vendor;

pub(super) const ALL_CONFIG_FLAGS: u64 = 0x3f;

pub(super) fn engine(engine_class: u32, engine_instance: u16) -> DrmXeEngineClassInstance {
    DrmXeEngineClassInstance {
        engine_class: u16::try_from(engine_class).unwrap(),
        engine_instance,
        ..Default::default()
    }
}

fn xe_data(query: u32, sent: &[u8]) -> Result<Vec<u8>, Errno> {
    match query {
        DRM_XE_DEVICE_QUERY_ENGINES => {
            let mut data = [2u32, 0].as_bytes().to_vec();
            for eci in [
                engine(DRM_XE_ENGINE_CLASS_RENDER, 0),
                engine(DRM_XE_ENGINE_CLASS_COMPUTE, 1),
            ] {
                let engine = DrmXeEngine {
                    instance: eci,
                    ..Default::default()
                };
                data.extend_from_slice(engine.as_bytes());
            }
            Ok(data)
        }
        DRM_XE_DEVICE_QUERY_CONFIG => {
            let mut data = [5u32, 0].as_bytes().to_vec();
            data.extend_from_slice([0xe20b, ALL_CONFIG_FLAGS, 4096, 48, 2].as_bytes());
            Ok(data)
        }
        DRM_XE_DEVICE_QUERY_ENGINE_CYCLES => {
            let mut cycles = DrmXeQueryEngineCycles::read_from_bytes(sent).unwrap_or_default();
            (cycles.engine_cycles, cycles.width) = (1234, 36);
            (cycles.cpu_timestamp, cycles.cpu_delta) = (99, 5);
            Ok(cycles.as_bytes().to_vec())
        }
        DRM_XE_DEVICE_QUERY_PXP_STATUS => Ok(DrmXeQueryPxpStatus {
            status: 1,
            supported_session_types: 1 << DRM_XE_PXP_TYPE_HWDRM,
        }
        .as_bytes()
        .to_vec()),
        DRM_XE_DEVICE_QUERY_UC_FW_VERSION => {
            let mut version = DrmXeQueryUcFwVersion::read_from_bytes(sent).unwrap_or_default();
            if u32::from(version.uc_type) == XE_QUERY_UC_TYPE_HUC {
                return Err(Errno::ENODEV);
            }
            (version.major_ver, version.minor_ver) = (70, 44);
            Ok(version.as_bytes().to_vec())
        }
        _ => Err(Errno::ENODEV),
    }
}

pub(super) fn xe(cmd: u32, args: &mut [u8]) -> Result<(), Errno> {
    assert_eq!(cmd, DRM_IOCTL_XE_DEVICE_QUERY);
    let mut query = DrmXeDeviceQuery::read_from_bytes(args).unwrap();
    assert!(query.size == 0 || query.data != 0, "data without a buffer");
    let data = if query.size == 0 {
        &mut [][..]
    } else {
        // SAFETY: the rebuild pointed `data` at a host buffer of `size` bytes.
        unsafe {
            std::slice::from_raw_parts_mut(
                std::ptr::with_exposed_provenance_mut(usize::try_from(query.data).unwrap()),
                usize::try_from(query.size).unwrap(),
            )
        }
    };
    let reply = xe_data(query.query, data)?;
    let reply_len = u32::try_from(reply.len()).unwrap();
    match query.size {
        0 => query.size = reply_len,
        size if size == reply_len => data.copy_from_slice(&reply),
        _ => return Err(Errno::EINVAL),
    }
    args.copy_from_slice(query.as_bytes());
    Ok(())
}

pub(super) fn query(query: u32, size: u32) -> DrmXeDeviceQuery {
    DrmXeDeviceQuery {
        query,
        size,
        ..Default::default()
    }
}

fn run_on(
    kernel: impl Fn(u32, &mut [u8]) -> Result<(), Errno> + Send + Sync + 'static,
    args: DrmXeDeviceQuery,
    sent: &[&[u8]],
) -> Result<Called<Vec<u8>>, Errno> {
    let node = Arc::new(FakeNode::new(kernel));
    let mut session = LocalSession::new(
        SessionId(1),
        xe_vendor(),
        node_file(&node),
        discard_events(),
        None,
        page_size(),
        SessionTables::default(),
    )
    .unwrap();
    let executed = session
        .call(DEVICE_QUERY, args.as_bytes(), &list(sent))
        .map_err(|error| error.errno())?;
    Ok(executed.called)
}

pub(super) fn run(args: DrmXeDeviceQuery, sent: &[&[u8]]) -> Result<Called<Vec<u8>>, Errno> {
    run_on(xe, args, sent)
}

pub(super) fn returned(called: &mut Called<Vec<u8>>) -> Vec<Vec<u8>> {
    let segments = called.result.as_mut().expect("the call succeeded");
    Segments::new(segments)
        .map(|segment| segment.unwrap().to_vec())
        .collect()
}

#[test]
fn a_size_query_returns_the_size_and_no_pointer() {
    let mut called = run(query(DRM_XE_DEVICE_QUERY_ENGINES, 0), &[]).unwrap();
    let args = DrmXeDeviceQuery::read_from_bytes(&called.args).unwrap();
    assert_eq!((args.size, args.data), (72, 0));
    assert_eq!(returned(&mut called), Vec::<Vec<u8>>::new());
}

#[test]
fn returned_data_comes_back_as_a_segment() {
    let mut called = run(query(DRM_XE_DEVICE_QUERY_CONFIG, 48), &[]).unwrap();
    let args = DrmXeDeviceQuery::read_from_bytes(&called.args).unwrap();
    assert_eq!(
        (args.size, args.data),
        (48, 0),
        "the host pointer stays home"
    );
    let [data] = &returned(&mut called)[..] else {
        panic!("one segment returns");
    };
    let flags = u64::read_from_bytes(&data[16..24]).unwrap();
    assert_eq!(flags, ALL_CONFIG_FLAGS, "the local executor masks nothing");
}

#[test]
fn sent_data_reaches_the_kernel() {
    let input = DrmXeQueryEngineCycles {
        eci: engine(DRM_XE_ENGINE_CLASS_COMPUTE, 1),
        clockid: ClockId::Monotonic.id(),
        ..Default::default()
    };
    let args = query(DRM_XE_DEVICE_QUERY_ENGINE_CYCLES, 40);
    let mut called = run(args, &[input.as_bytes()]).unwrap();
    let [data] = &returned(&mut called)[..] else {
        panic!("one segment returns");
    };
    let cycles = DrmXeQueryEngineCycles::read_from_bytes(data).unwrap();
    assert_eq!(
        (cycles.eci.engine_instance, cycles.clockid),
        (1, ClockId::Monotonic.id())
    );
    assert_eq!((cycles.engine_cycles, cycles.width), (1234, 36));
}

#[test]
fn a_failed_ioctl_returns_its_errno() {
    let huc = DrmXeQueryUcFwVersion {
        uc_type: u16::try_from(XE_QUERY_UC_TYPE_HUC).unwrap(),
        ..Default::default()
    };
    let called = run(
        query(DRM_XE_DEVICE_QUERY_UC_FW_VERSION, 32),
        &[huc.as_bytes()],
    )
    .unwrap();
    assert_eq!(called.result, Err(Errno::ENODEV));
}

#[test]
fn a_size_other_than_the_reported_one_reaches_the_kernel_only_as_a_size_query() {
    let sizes = Arc::new(std::sync::Mutex::new(Vec::new()));
    let asked = {
        let sizes = sizes.clone();
        move |cmd: u32, args: &mut [u8]| {
            let size = DrmXeDeviceQuery::read_from_bytes(args).unwrap().size;
            sizes.lock().unwrap().push(size);
            xe(cmd, args)
        }
    };
    let args = query(DRM_XE_DEVICE_QUERY_ENGINES, u32::MAX);
    let called = run_on(asked, args, &[]).unwrap();
    assert_eq!(called.result, Err(Errno::EINVAL));
    assert_eq!(called.args, args.as_bytes());
    assert_eq!(*sizes.lock().unwrap(), [0]);
}

#[test]
fn a_pointer_from_the_peer_never_reaches_the_kernel() {
    let args = DrmXeDeviceQuery {
        data: 0xdead_0000,
        ..query(DRM_XE_DEVICE_QUERY_ENGINES, 0)
    };
    let seen = |_: u32, args: &mut [u8]| {
        assert_eq!(DrmXeDeviceQuery::read_from_bytes(args).unwrap().data, 0);
        Ok(())
    };
    let called = run_on(seen, args, &[]).unwrap();
    assert_eq!(called.result, Ok(Vec::new()), "the kernel ran the query");
}
