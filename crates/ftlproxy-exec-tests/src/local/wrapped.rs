// SPDX-License-Identifier: GPL-3.0-only

use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use ftlproxy_core::EngineClass;
use ftlproxy_core::character::VendorFile;
use ftlproxy_exec_local::{Exports, GroupFiles, LocalSession, NodeFile, SessionTables};
use ftlproxy_exec_snapshot::{Origin, Snapshot};
use ftlproxy_exec_wrappers::{Logged, Policed};
use ftlproxy_executor::{
    BindCall, CallError, DisplayFiles, Events, Executor, GpuAccess, InProcessExecutor,
    InProcessSession, MemoryBind, MemoryError, ObjectFileError, Session, SessionGroup,
    discard_events,
};
use ftlproxy_host_driver::sweep::{Recorded, Replied};
use ftlproxy_host_driver::{HostDriver, page_size};
use ftlproxy_log::{CallQueue, Event, GpuBytes, Log, LogFile};
use ftlproxy_uapi_xe::*;
use ftlproxy_vendors_host::Vendor;
use ftlproxy_wire::session::{ExportId, ObjectId, SessionVm, VmId};
use ftlproxy_wire::{
    CharacterMinors, DeviceIdentity, DrmVersion, Errno, Health, PciConfigHeader, SessionFile,
    SessionId,
};
use ftlproxy_xe::Xe;
use ftlproxy_xe::nr::DEVICE_QUERY;
use ftlproxy_xe::nr::WAIT_USER_FENCE;
use ftlproxy_xe_host::XeHost;
use zerocopy::{FromBytes, IntoBytes};

use super::device_query::{engine, query, returned, run, xe};
use super::list;
use crate::fake::FakeNode;
use crate::xe_vendor;

struct FakeXe {
    ioctl: fn(u32, &mut [u8]) -> Result<(), Errno>,
    sessions: AtomicU32,
    exports: Arc<Exports>,
}

impl FakeXe {
    fn session(&self, events: Events) -> LocalSession<Vendor> {
        let id = SessionId(self.sessions.fetch_add(1, Ordering::Relaxed) + 1);
        let node = Arc::new(FakeNode::new(self.ioctl));
        let file = node.file().clone();
        let node = NodeFile { node, file };
        let exports = self.exports.clone();
        LocalSession::new(
            id,
            xe_vendor(),
            node,
            events,
            None,
            page_size(),
            SessionTables {
                exports,
                timelines: Arc::default(),
                character_files: GroupFiles::default(),
                gpu: None,
            },
        )
        .unwrap()
    }
}

impl InProcessExecutor for FakeXe {
    fn open_in_process(
        &self,
        _: SessionGroup,
        events: Events,
        _: SessionFile,
    ) -> Result<Box<dyn InProcessSession>, Errno> {
        Ok(Box::new(self.session(events)))
    }
}

fn fake_xe() -> FakeXe {
    FakeXe {
        ioctl: xe,
        sessions: AtomicU32::new(0),
        exports: Arc::default(),
    }
}

fn fake_identity() -> DeviceIdentity<Vec<u8>> {
    DeviceIdentity {
        pci_config: PciConfigHeader(std::array::from_fn(|index| u8::try_from(index).unwrap())),
        drm: DrmVersion {
            major: 1,
            minor: 1,
            patch: 0,
            name: b"xe".to_vec(),
            date: b"0".to_vec(),
            desc: b"Intel Xe2 Graphics".to_vec(),
        },
        character_minors: CharacterMinors::from_minors([]),
    }
}

impl Executor for FakeXe {
    fn identity(&self) -> Result<DeviceIdentity<Vec<u8>>, Errno> {
        Ok(fake_identity())
    }

    fn open(
        &self,
        _: SessionGroup,
        events: Events,
        _: SessionFile,
    ) -> Result<Box<dyn Session>, Errno> {
        Ok(Box::new(self.session(events)))
    }

    fn health(&self) -> Health {
        Health::Ok
    }

    fn replies(&self) -> bool {
        true
    }

    fn release_export(&self, export: ExportId) -> Result<(), Errno> {
        self.exports.release(export)
    }

    fn display_files(&self) -> Option<&dyn DisplayFiles> {
        None
    }
}

fn policed(ioctl: fn(u32, &mut [u8]) -> Result<(), Errno>) -> Box<dyn Session> {
    let executor = FakeXe {
        ioctl,
        sessions: AtomicU32::new(0),
        exports: Arc::default(),
    };
    Policed::new(executor, xe_vendor())
        .open(
            SessionGroup::distinct(),
            discard_events(),
            SessionFile::Render,
        )
        .unwrap()
}

#[test]
fn the_policy_masks_the_config_flags_that_return() {
    let args = query(DRM_XE_DEVICE_QUERY_CONFIG, 48);
    let mut executed = policed(xe)
        .call(DEVICE_QUERY, args.as_bytes(), &[])
        .unwrap();
    let [data] = &returned(&mut executed.called)[..] else {
        panic!("one segment returns");
    };
    let flags = u64::read_from_bytes(&data[16..24]).unwrap();
    let advertised = DRM_XE_QUERY_CONFIG_FLAG_HAS_VRAM
        | DRM_XE_QUERY_CONFIG_FLAG_HAS_LOW_LATENCY
        | DRM_XE_QUERY_CONFIG_FLAG_HAS_NO_COMPRESSION_HINT
        | DRM_XE_QUERY_CONFIG_FLAG_HAS_DISABLE_STATE_CACHE_PERF_FIX;
    assert_eq!(flags, u64::from(advertised));
}

#[test]
fn protected_content_is_unsupported_while_its_uses_are_denied() {
    let args = query(DRM_XE_DEVICE_QUERY_PXP_STATUS, 8);
    assert!(run(args, &[]).unwrap().result.is_ok(), "the device has it");
    let executed = policed(xe).call(DEVICE_QUERY, args.as_bytes(), &[]);
    assert_eq!(executed.unwrap().called.result, Err(Errno::ENODEV));
    let size = query(DRM_XE_DEVICE_QUERY_PXP_STATUS, 0);
    let asked = policed(xe).call(DEVICE_QUERY, size.as_bytes(), &[]);
    assert!(
        asked.unwrap().called.result.is_ok(),
        "as xe answers the size"
    );
}

#[test]
fn calls_against_the_policy_or_the_walk_never_reach_the_kernel() {
    fn never(_: u32, _: &mut [u8]) -> Result<(), Errno> {
        panic!("the kernel was reached")
    }
    let extended = DrmXeDeviceQuery {
        extensions: 1,
        ..query(DRM_XE_DEVICE_QUERY_ENGINES, 0)
    };
    let reserved = DrmXeDeviceQuery {
        reserved: [0, 1],
        ..query(DRM_XE_DEVICE_QUERY_ENGINES, 0)
    };
    let cycles = query(DRM_XE_DEVICE_QUERY_ENGINE_CYCLES, 40);
    let refused: [(DrmXeDeviceQuery, &[&[u8]]); 6] = [
        (extended, &[]),
        (reserved, &[]),
        (query(11, 0), &[]),
        (cycles, &[&[0; 39]]),
        (cycles, &[]),
        (query(DRM_XE_DEVICE_QUERY_ENGINES, 0), &[&[0; 8]]),
    ];
    let mut session = policed(never);
    for (args, sent) in refused {
        let result = session.call(DEVICE_QUERY, args.as_bytes(), &list(sent));
        assert!(matches!(result, Err(CallError::Denied(_))), "{args:?}");
    }
    let unregistered = WAIT_USER_FENCE;
    assert!(matches!(
        session.call(unregistered, &[0; 64], &[]),
        Err(CallError::Denied(_))
    ));
}

fn args_of(call: &Recorded) -> DrmXeDeviceQuery {
    DrmXeDeviceQuery::read_from_bytes(&call.args).unwrap()
}

fn synthetic() -> Origin {
    Origin::Synthetic {
        description: "a stand-in for xe".into(),
    }
}

#[test]
fn a_snapshot_records_every_query_as_userspace_issues_it() {
    let snapshot = Snapshot::capture(&fake_xe(), synthetic(), |call| XeHost.sweep(call)).unwrap();
    assert_eq!(snapshot.identity.drm.name, "xe");
    assert_eq!(snapshot.calls.len(), QUERIES_LEN + 10 + 2 + 3);
    let cycles: Vec<&Recorded> = snapshot
        .calls
        .iter()
        .filter(|call| args_of(call).query == DRM_XE_DEVICE_QUERY_ENGINE_CYCLES)
        .filter(|call| args_of(call).size == 40)
        .collect();
    assert_eq!(cycles.len(), 10);
    assert!(
        cycles
            .iter()
            .all(|call| matches!(call.reply, Replied::Returned { .. }))
    );
}

const QUERIES_LEN: usize = ftlproxy_xe::query::QUERIES.len();

#[test]
fn the_log_records_the_exec_queue_that_a_call_created_or_submitted_work_to() {
    let dir = tempfile::tempdir().unwrap();
    let file = LogFile::create(dir.path(), "test").unwrap();
    let log = file.log();
    let executor = Logged::new(fake_xe(), log.clone(), VendorFile::render(Xe));
    let mut session = executor
        .open(
            SessionGroup::distinct(),
            discard_events(),
            SessionFile::Render,
        )
        .unwrap();
    let mut call = |cmd, args: &[u8], segments: &[u8]| {
        let nr = ftlproxy_uapi::ioc_nr(cmd);
        let called = session.call(nr, args, segments).unwrap().called;
        assert_eq!(called.result, Ok(Vec::new()));
        called.args
    };
    let vm = DrmXeVmCreate::default();
    let created = call(DRM_IOCTL_XE_VM_CREATE, vm.as_bytes(), &[]);
    let vm = DrmXeVmCreate::read_from_bytes(&created).unwrap().vm_id;
    let mut queues = Vec::new();
    for class in [DRM_XE_ENGINE_CLASS_VIDEO_DECODE, DRM_XE_ENGINE_CLASS_RENDER] {
        let create = DrmXeExecQueueCreate {
            width: 1,
            num_placements: 1,
            vm_id: vm,
            ..Default::default()
        };
        let segments = list(&[&[], engine(class, 0).as_bytes()]);
        let created = call(DRM_IOCTL_XE_EXEC_QUEUE_CREATE, create.as_bytes(), &segments);
        let created = DrmXeExecQueueCreate::read_from_bytes(&created).unwrap();
        queues.push(created.exec_queue_id);
    }
    for exec_queue_id in queues.clone() {
        let exec = DrmXeExec {
            exec_queue_id,
            address: 0x10_0000,
            num_batch_buffer: 1,
            ..Default::default()
        };
        assert_eq!(
            call(DRM_IOCTL_XE_EXEC, exec.as_bytes(), &[]),
            exec.as_bytes()
        );
    }
    let destroy = DrmXeExecQueueDestroy {
        exec_queue_id: queues[0],
        ..Default::default()
    };
    let destroyed = call(DRM_IOCTL_XE_EXEC_QUEUE_DESTROY, destroy.as_bytes(), &[]);
    assert_eq!(destroyed, destroy.as_bytes());
    drop(session);
    let calls: Vec<(u32, Option<CallQueue>)> = Log::read(file.path())
        .unwrap()
        .into_iter()
        .filter_map(|record| match record.event {
            Event::Call { nr, queue, .. } => Some((nr, queue)),
            _ => None,
        })
        .collect();
    let created = |id, engine| Some(CallQueue::Created { id, engine });
    let submitted = |id| Some(CallQueue::Submitted { id });
    let nr = ftlproxy_uapi::ioc_nr;
    assert_eq!(
        calls,
        [
            (nr(DRM_IOCTL_XE_VM_CREATE), None),
            (
                nr(DRM_IOCTL_XE_EXEC_QUEUE_CREATE),
                created(queues[0], EngineClass::VideoDecode)
            ),
            (
                nr(DRM_IOCTL_XE_EXEC_QUEUE_CREATE),
                created(queues[1], EngineClass::Render)
            ),
            (nr(DRM_IOCTL_XE_EXEC), submitted(queues[0])),
            (nr(DRM_IOCTL_XE_EXEC), submitted(queues[1])),
            (nr(DRM_IOCTL_XE_EXEC_QUEUE_DESTROY), None),
        ]
    );
}

#[test]
fn the_log_records_each_operation_for_a_backend_in_the_process_with_its_result() {
    let dir = tempfile::tempdir().unwrap();
    let file = LogFile::create(dir.path(), "test").unwrap();
    let log = file.log();
    let executor = Logged::new(
        Policed::new(fake_xe(), xe_vendor()),
        log.clone(),
        VendorFile::render(Xe),
    );
    let mut session = executor
        .open_in_process(
            SessionGroup::distinct(),
            discard_events(),
            SessionFile::Render,
        )
        .unwrap();
    let vm = SessionVm::Created(VmId(NonZeroU32::new(9).unwrap()));
    let bind = MemoryBind {
        vm,
        runs: Vec::new(),
        access: GpuAccess::Read,
    };
    let unknown = MemoryError::UnknownVm(vm);
    assert_eq!(session.bind_memory(bind), Err(unknown));
    assert_eq!(session.unbind(vm, 4096, 8192), Err(unknown));
    let object = ObjectId::new(1).unwrap();
    let no_object = ObjectFileError::UnknownObject(object);
    assert_eq!(session.object_file(object).err(), Some(no_object));
    drop(session);
    let events: Vec<Event> = Log::read(file.path())
        .unwrap()
        .into_iter()
        .map(|record| record.event)
        .collect();
    let session = 1;
    assert_eq!(
        events[1..4],
        [
            Event::MemoryBound {
                session,
                vm,
                runs: Vec::new(),
                writable: false,
                error: Some(unknown.to_string()),
            },
            Event::MemoryUnbound {
                session,
                vm,
                bytes: GpuBytes {
                    addr: 4096,
                    len: 8192
                },
                error: Some(unknown.to_string()),
            },
            Event::ObjectFile {
                session,
                object: 1,
                offset: None,
                error: Some(no_object.to_string()),
            },
        ]
    );
}

#[test]
fn the_log_records_a_bind_call_by_the_ioctl_number_that_it_names() {
    let dir = tempfile::tempdir().unwrap();
    let file = LogFile::create(dir.path(), "test").unwrap();
    let log = file.log();
    let executor = Logged::new(fake_xe(), log.clone(), VendorFile::render(Xe));
    let mut session = executor
        .open_in_process(
            SessionGroup::distinct(),
            discard_events(),
            SessionFile::Render,
        )
        .unwrap();
    let nr = WAIT_USER_FENCE;
    let call = BindCall {
        nr,
        vm: SessionVm::Created(VmId(NonZeroU32::new(9).unwrap())),
        changes: Vec::new(),
        args: &[],
        segments: &[],
        max_return_segments: u32::MAX,
    };
    let Some(CallError::Denied(denied)) = session.bind_call(call).err() else {
        panic!("the registry lacks the ioctl");
    };
    drop(session);
    let events: Vec<Event> = Log::read(file.path())
        .unwrap()
        .into_iter()
        .map(|record| record.event)
        .collect();
    let call = Event::CallDenied {
        session: 1,
        nr,
        selector: None,
        denied: denied.to_string(),
    };
    assert_eq!(events[1], call);
}

mod served;

mod held {
    use std::io::{self, Read};
    use std::num::NonZeroU32;
    use std::os::unix::net::UnixStream;
    use std::thread;

    use ftlproxy_exec_held::{Held, HoldMessage, HoldStream};
    use ftlproxy_executor::{BindCall, Executor, InProcessExecutor, SessionGroup, discard_events};
    use ftlproxy_uapi_xe::DRM_XE_DEVICE_QUERY_CONFIG;
    use ftlproxy_wire::SessionFile;
    use ftlproxy_wire::session::{ObjectId, Range, SessionVm, VmId};
    use ftlproxy_xe::nr::DEVICE_QUERY;
    use ftlproxy_xe::nr::WAIT_USER_FENCE;
    use zerocopy::IntoBytes;

    use super::{fake_xe, query};

    #[test]
    fn a_held_call_runs_once_its_peer_lets_it() {
        let (ours, mut peer) = UnixStream::pair().unwrap();
        let held = Held::new(fake_xe(), &[DEVICE_QUERY], ours).unwrap();
        let mut session = held
            .open(
                SessionGroup::distinct(),
                discard_events(),
                SessionFile::Render,
            )
            .unwrap();
        let range = Range {
            object: ObjectId::new(1).unwrap(),
            offset: 0,
            len: 1,
        };
        assert!(session.read(range).is_err(), "a read runs at once");
        peer.set_nonblocking(true).unwrap();
        let nothing = peer.read(&mut [0]).unwrap_err();
        assert_eq!(nothing.kind(), io::ErrorKind::WouldBlock);
        peer.set_nonblocking(false).unwrap();
        let id = session.id().0;
        let call = thread::spawn(move || {
            let args = query(DRM_XE_DEVICE_QUERY_CONFIG, 0);
            session.call(DEVICE_QUERY, args.as_bytes(), &[])
        });
        let mut peer = HoldStream::new(peer).unwrap();
        let held = HoldMessage::Held {
            nr: DEVICE_QUERY,
            session: id,
        };
        assert_eq!(peer.receive().unwrap(), Some(held));
        peer.send(HoldMessage::Run).unwrap();
        assert_eq!(peer.receive().unwrap(), Some(HoldMessage::Ran));
        assert_eq!(call.join().unwrap().unwrap().called.result, Ok(Vec::new()));
    }

    #[test]
    fn a_bind_call_is_held_by_the_ioctl_number_that_it_names() {
        let nr = WAIT_USER_FENCE;
        let (ours, peer) = UnixStream::pair().unwrap();
        let held = Held::new(fake_xe(), &[nr], ours).unwrap();
        let mut session = held
            .open_in_process(
                SessionGroup::distinct(),
                discard_events(),
                SessionFile::Render,
            )
            .unwrap();
        drop(held);
        let id = session.id().0;
        let call = thread::spawn(move || {
            let call = BindCall {
                nr,
                vm: SessionVm::Created(VmId(NonZeroU32::new(9).unwrap())),
                changes: Vec::new(),
                args: &[],
                segments: &[],
                max_return_segments: u32::MAX,
            };
            session.bind_call(call)
        });
        let mut peer = HoldStream::new(peer).unwrap();
        let held = HoldMessage::Held { nr, session: id };
        assert_eq!(peer.receive().unwrap(), Some(held));
        peer.send(HoldMessage::Run).unwrap();
        assert_eq!(peer.receive().unwrap(), Some(HoldMessage::Ran));
        assert!(
            call.join().unwrap().is_err(),
            "the registry lacks the ioctl"
        );
    }
}
