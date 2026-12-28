// SPDX-License-Identifier: GPL-3.0-only

use std::sync::Arc;

use ftlproxy_exec_local::SessionTables;
use ftlproxy_executor::discard_events;
use ftlproxy_host_driver::{HostDriver, Node, page_size};
use ftlproxy_log::{Event, Log, LogFile};
use ftlproxy_uapi::narrow;
use ftlproxy_uapi_xe::*;
use ftlproxy_wire::session::{ObjectId, Range};
use ftlproxy_wire::{Errno, SessionId};
use ftlproxy_xe_host::XeHost;
use zerocopy::{FromBytes, IntoBytes};

use super::bytes::{changes_in, read, read_changed, write_changes};
use super::{LocalSession, call, create_vm, no_extensions};
use crate::fake::{FIRST_HANDLE, FakeNode, node_file};
use crate::xe_vendor;

fn session_on(version: u16) -> (Arc<FakeNode>, LocalSession) {
    session_logging(version, None)
}

fn session_logging(version: u16, log: Option<Arc<Log>>) -> (Arc<FakeNode>, LocalSession) {
    let node = Arc::new(FakeNode::new(move |cmd, args| query(version, cmd, args)));
    let session = LocalSession::new(
        SessionId(1),
        xe_vendor(),
        node_file(&node),
        discard_events(),
        log,
        page_size(),
        SessionTables::default(),
    )
    .unwrap();
    (node, session)
}

fn chunk_len(version: u16) -> u64 {
    let node: Arc<dyn Node> = Arc::new(FakeNode::new(move |cmd, args| query(version, cmd, args)));
    let engine = XeHost.copy_engine(&node).unwrap().unwrap();
    engine.chunk_len()
}

fn copiers_off(file: &LogFile) -> Vec<(Option<String>, Option<u32>)> {
    let records = Log::read(file.path()).unwrap();
    let off = records.into_iter().filter_map(|record| match record.event {
        Event::CopierOff {
            session: 1,
            step,
            errno,
        } => Some((step, errno)),
        _ => None,
    });
    off.collect()
}

pub(super) fn query(version: u16, cmd: u32, args: &mut [u8]) -> Result<(), Errno> {
    let main = DrmXeGt {
        type_: narrow(DRM_XE_QUERY_GT_TYPE_MAIN),
        ip_ver_major: version,
        ..Default::default()
    };
    let gt_list = [[1u32, 0].as_bytes(), main.as_bytes()].concat();
    query_listing(&gt_list, cmd, args)
}

pub(super) fn query_listing(gt_list: &[u8], cmd: u32, args: &mut [u8]) -> Result<(), Errno> {
    assert_eq!(cmd, DRM_IOCTL_XE_DEVICE_QUERY);
    let mut query = DrmXeDeviceQuery::read_from_bytes(args).unwrap();
    let data = match query.query {
        DRM_XE_DEVICE_QUERY_GT_LIST => gt_list.to_vec(),
        DRM_XE_DEVICE_QUERY_ENGINES => {
            let copy = DrmXeEngine {
                instance: DrmXeEngineClassInstance {
                    engine_class: narrow(DRM_XE_ENGINE_CLASS_COPY),
                    ..Default::default()
                },
                ..Default::default()
            };
            [[1u32, 0].as_bytes(), copy.as_bytes()].concat()
        }
        _ => return Err(Errno::ENODEV),
    };
    if query.size == 0 {
        query.size = u32::try_from(data.len()).unwrap();
        args.copy_from_slice(query.as_bytes());
        return Ok(());
    }
    assert_eq!(query.size as usize, data.len());
    // SAFETY: the copier points the struct at a buffer of its size.
    let buffer = unsafe { std::slice::from_raw_parts_mut(query.data as *mut u8, data.len()) };
    buffer.copy_from_slice(&data);
    Ok(())
}

fn create(session: &mut LocalSession, size: u64, vm: u32) -> u32 {
    let create = DrmXeGemCreate {
        size,
        vm_id: vm,
        placement: 1,
        cpu_caching: 1,
        ..Default::default()
    };
    call(session, DRM_IOCTL_XE_GEM_CREATE, &create, &no_extensions())
        .unwrap()
        .handle
}

fn first(object: u32, len: u32) -> Range {
    Range {
        object: ObjectId::new(object).unwrap(),
        offset: 0,
        len,
    }
}

#[test]
fn object_bytes_move_through_the_copy_engine_at_any_offset_and_length() {
    let (node, mut session) = session_on(20);
    let (large, small) = (
        create(&mut session, 3 << 16, 0),
        create(&mut session, 4096, 0),
    );
    let bytes: Vec<u8> = (1..=250).cycle().take(70_000).collect();
    write_changes(&mut session, &[(small, 1000, &bytes[..5])]).unwrap();
    let changes = [
        (large, 3, &bytes[..600]),
        (small, 4095, &bytes[..1]),
        (large, 4352, &bytes[..]),
    ];
    write_changes(&mut session, &changes).unwrap();
    {
        let state = node.state();
        let (large, small) = (
            &state.objects[&FIRST_HANDLE],
            &state.objects[&(FIRST_HANDLE + 1)],
        );
        assert_eq!(large[3..603], bytes[..600]);
        assert_eq!(large[4352..4352 + bytes.len()], bytes[..]);
        assert_eq!((&small[1000..1005], small[4095]), (&bytes[..5], bytes[0]));
        let copied: u64 = state.copies.iter().sum();
        assert_eq!(
            copied,
            5 + 600 + 1 + 70_000,
            "each byte once, by the copy engine"
        );
        assert_eq!(state.destroyed_vms, Vec::<u32>::new());
    }

    node.state().copies.clear();
    let read_back = read(&mut session, large, 1, 700).unwrap();
    assert_eq!(read_back, [&[0, 0], &bytes[..600], &[0; 98][..]].concat());
    assert_eq!(
        node.state().copies.iter().sum::<u64>(),
        768,
        "the pages of 256 bytes around the bytes"
    );
    let unchanged = [first(large, 3 << 16), first(small, 4096)];
    assert_eq!(read_changed(&mut session, &unchanged), Ok(Vec::new()));
    node.store(FIRST_HANDLE + 1, 64, u64::MAX);
    let block = [&[0xff; 8][..], &[0; 56]].concat();
    assert_eq!(changes_in(&mut session, &unchanged), [(small, 64, block)]);
}

#[test]
fn a_transfer_beyond_the_staging_buffer_runs_several_batches() {
    let dir = tempfile::tempdir().unwrap();
    let file = LogFile::create(dir.path(), "test").unwrap();
    let log = file.log();
    let (node, mut session) = session_logging(20, Some(log.clone()));
    let len = 2 * chunk_len(20) + 3 * 4096;
    let object = create(&mut session, len, 0);
    let bytes: Vec<u8> = (1..=250)
        .cycle()
        .take(usize::try_from(len).unwrap())
        .collect();
    write_changes(&mut session, &[(object, 0, &bytes)]).unwrap();
    assert_eq!(node.state().objects[&FIRST_HANDLE], bytes);
    assert!(node.state().batches > 1, "more than one batch");
    node.state().batches = 0;
    let read_back = read(&mut session, object, 0, u32::try_from(len).unwrap());
    assert!(read_back == Ok(bytes), "the bytes of the object come back");
    assert!(node.state().batches > 1, "more than one batch");
    drop(session);
    assert_eq!(copiers_off(&file), [], "the copy engine stays on");
}

#[test]
fn an_object_of_one_vm_moves_by_the_cpu() {
    let (node, mut session) = session_on(20);
    let vm = create_vm(&mut session, 0);
    let private = create(&mut session, 4096, vm);
    write_changes(&mut session, &[(private, 8, &[1, 2, 3])]).unwrap();
    assert_eq!(read(&mut session, private, 7, 5), Ok(vec![0, 1, 2, 3, 0]));
    let state = node.state();
    assert_eq!(state.bound, Vec::<u32>::new());
    assert_eq!(
        state.copies,
        Vec::<u64>::new(),
        "no copy of the copy engine"
    );
}

#[test]
fn a_copy_that_fails_turns_the_copy_engine_off_for_the_session_and_logs_why() {
    let dir = tempfile::tempdir().unwrap();
    let file = LogFile::create(dir.path(), "test").unwrap();
    let log = file.log();
    let (node, mut session) = session_logging(30, Some(log.clone()));
    let object = create(&mut session, 4096, 0);
    write_changes(&mut session, &[(object, 0, &[1; 300])]).unwrap();
    let &[queue] = node.state().copy_queues.as_slice() else {
        panic!("one queue on the copy engine");
    };
    node.reset(queue);
    write_changes(&mut session, &[(object, 512, &[2; 300])]).unwrap();
    let expected = [&[1; 300][..], &[0; 212], &[2; 300]].concat();
    assert_eq!(read(&mut session, object, 0, 812), Ok(expected));
    assert_eq!(copiers_off(&file), [(Some("banned".to_owned()), None)]);
    let state = node.state();
    assert_eq!(state.destroyed_vms.len(), 1, "the copier closed");
    assert!(!state.queues.contains(&queue));
    let (bound, copies) = (state.bound.len(), state.copies.len());
    drop(state);
    write_changes(&mut session, &[(object, 1024, &[3; 300])]).unwrap();
    assert_eq!(read(&mut session, object, 1024, 2), Ok(vec![3, 3]));
    let state = node.state();
    assert_eq!(
        (state.bound.len(), state.copies.len()),
        (bound, copies),
        "nothing more through the copy engine"
    );
}

#[test]
fn the_cpu_moves_each_part_of_a_failed_copy_into_its_own_object() {
    let (node, mut session) = session_on(30);
    let objects = [4096, 8192, 12288].map(|size| create(&mut session, size, 0));
    write_changes(&mut session, &[(objects[0], 0, &[1; 300])]).unwrap();
    let &[queue] = node.state().copy_queues.as_slice() else {
        panic!("one queue on the copy engine");
    };
    node.reset(queue);
    let changes: [(u32, u64, &[u8]); 3] = [
        (objects[0], 100, &[4; 50]),
        (objects[1], 5000, &[5; 70]),
        (objects[2], 9000, &[6; 90]),
    ];
    write_changes(&mut session, &changes).unwrap();
    let around = |before: &[u8], bytes: &[u8], after: &[u8]| [before, bytes, after].concat();
    assert_eq!(
        read(&mut session, objects[0], 0, 300),
        Ok(around(&[1; 100], &[4; 50], &[1; 150]))
    );
    assert_eq!(
        read(&mut session, objects[1], 4990, 90),
        Ok(around(&[0; 10], &[5; 70], &[0; 10]))
    );
    assert_eq!(
        read(&mut session, objects[2], 8990, 110),
        Ok(around(&[0; 10], &[6; 90], &[0; 10]))
    );
}

#[test]
fn a_device_without_a_copy_engine_for_the_copier_moves_bytes_by_the_cpu() {
    const VERSION_WITHOUT_MEM_COPY: u16 = 12;
    const VERSION_WITH_OTHER_PAT_AND_MOCS_TABLES: u16 = 35;
    for version in [
        VERSION_WITHOUT_MEM_COPY,
        VERSION_WITH_OTHER_PAT_AND_MOCS_TABLES,
    ] {
        let dir = tempfile::tempdir().unwrap();
        let file = LogFile::create(dir.path(), "test").unwrap();
        let log = file.log();
        let (node, mut session) = session_logging(version, Some(log.clone()));
        let object = create(&mut session, 4096, 0);
        write_changes(&mut session, &[(object, 0, &[1; 300])]).unwrap();
        assert_eq!(read(&mut session, object, 299, 2), Ok(vec![1, 0]));
        assert_eq!(copiers_off(&file), [(None, None)], "version {version}");
        let state = node.state();
        assert_eq!(state.copy_queues, Vec::<u32>::new(), "version {version}");
        assert_eq!(state.bound, Vec::<u32>::new(), "version {version}");
    }
}

#[test]
fn a_session_that_ends_closes_its_copy_engine() {
    let (node, mut session) = session_on(20);
    let object = create(&mut session, 4096, 0);
    write_changes(&mut session, &[(object, 0, &[1; 300])]).unwrap();
    let state = node.state();
    let (queues, syncobjs) = (state.copy_queues.clone(), state.syncobjs.len());
    drop(state);
    drop(session);
    let state = node.state();
    assert_eq!(state.destroyed_vms.len(), 1, "the VM of the copier");
    assert!(queues.iter().all(|queue| !state.queues.contains(queue)));
    assert_eq!(
        state.syncobjs.len(),
        syncobjs - 1,
        "the timeline of the copier"
    );
}
