// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeMap;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};

use ftlproxy_core::character::VendorFile;
use ftlproxy_exec_emulated::Emulated;
use ftlproxy_exec_held::Held;
use ftlproxy_exec_local::{Exports, GroupFiles, LocalSession, SessionTables, Timelines};
use ftlproxy_exec_snapshot::{Origin, Replay, Snapshot, SnapshotDrm, SnapshotIdentity};
use ftlproxy_exec_wrappers::{Logged, Policed};
use ftlproxy_executor::{CallError, DisplayFiles, Events, Executor, Session, SessionGroup};
use ftlproxy_host_driver::page_size;
use ftlproxy_log::Log;
use ftlproxy_vendors_host::Vendor;
use ftlproxy_wire::session::{ExportId, SessionEvent, TimelineId};
use ftlproxy_wire::{DeviceIdentity, Errno, Health, PciConfigHeader, SessionFile, SessionId};
use ftlproxy_xe::Xe;

use super::{create_queue, create_vm, exec, fence};
use crate::fake::{FakeNode, node_file};
use crate::xe_vendor;

fn session_with_timelines(
    node: &Arc<FakeNode>,
    id: SessionId,
    timelines: Arc<Timelines>,
) -> (LocalSession<Vendor>, Receiver<SessionEvent>) {
    let (sender, events) = mpsc::channel();
    let session = LocalSession::new(
        id,
        xe_vendor(),
        node_file(node),
        Arc::new(move |event| sender.send(event).unwrap()),
        None,
        page_size(),
        SessionTables {
            exports: Arc::new(Exports::default()),
            timelines,
            character_files: GroupFiles::default(),
            gpu: None,
        },
    )
    .unwrap();
    (session, events)
}

#[test]
fn export_signal_binary_and_timeline_and_watch_display_timelines() {
    let node = Arc::new(FakeNode::without_queries());
    let timelines = Arc::new(Timelines::default());
    let (mut session, events) = session_with_timelines(&node, SessionId(1), timelines.clone());

    let timeline = session.export_timeline().unwrap();
    let fd = timelines.clone_fd(timeline).unwrap();
    assert_eq!(node.query_syncobj_fd(fd.as_fd()), (0, false));
    assert!(
        node.state().syncobj_aliases.is_empty(),
        "export_timeline destroys its temporary syncobj handle immediately"
    );

    // Watch point 3 twice to verify deduplication (only one eventfd registered).
    session.watch_timeline(timeline, 3).unwrap();
    let eventfds_after_first = node.state().eventfds;
    session.watch_timeline(timeline, 3).unwrap();
    assert_eq!(
        node.state().eventfds,
        eventfds_after_first,
        "duplicate watch on the same (timeline, point) must not open a second eventfd"
    );
    assert!(
        node.state().syncobj_aliases.is_empty(),
        "watch_timeline destroys its temporary import handle immediately"
    );

    // Failing query_timeline proves display timeline completion relies directly on the kernel
    // syncobj eventfd firing (so out-of-order signalled points cannot get stuck).
    node.state().query_fails = Some(Errno::EINVAL);
    session.signal_timeline(timeline, 3, None).unwrap();
    assert!(
        node.state().syncobj_aliases.is_empty(),
        "signal_timeline destroys its temporary import handle immediately"
    );
    assert_eq!(node.query_syncobj_fd(fd.as_fd()), (3, false));
    assert_eq!(
        events.recv(),
        Ok(SessionEvent::TimelineSignalled { timeline, point: 3 })
    );
    node.state().query_fails = None;

    let binary = session.export_timeline().unwrap();
    let binary_fd = timelines.clone_fd(binary).unwrap();
    session.watch_timeline(binary, 0).unwrap();
    session.signal_timeline(binary, 0, None).unwrap();
    assert_eq!(node.query_syncobj_fd(binary_fd.as_fd()), (0, true));
    assert_eq!(
        events.recv(),
        Ok(SessionEvent::TimelineSignalled {
            timeline: binary,
            point: 0,
        })
    );
    assert!(node.state().syncobj_aliases.is_empty());
}

#[test]
fn signal_timeline_after_queue_fence_transfers_from_rendering_session_without_exporting_queue() {
    let presenter_node = Arc::new(FakeNode::without_queries());
    let render_node = Arc::new(presenter_node.sibling());
    let timelines = Arc::new(Timelines::default());
    let (mut presenter, presenter_events) =
        session_with_timelines(&presenter_node, SessionId(1), timelines.clone());
    let (mut renderer, renderer_events) =
        session_with_timelines(&render_node, SessionId(2), timelines.clone());

    let vm = create_vm(&mut renderer, 0);
    let queue = create_queue(&mut renderer, vm);
    let submitted = exec(&mut renderer, queue, &[]).unwrap().unwrap();
    assert_eq!(submitted, fence(queue, 1));

    let timeline = presenter.export_timeline().unwrap();
    let redeemed_fd = timelines.clone_fd(timeline).unwrap();
    presenter.watch_timeline(timeline, 7).unwrap();

    renderer
        .signal_timeline(timeline, 7, Some(submitted))
        .unwrap();
    assert!(
        render_node.state().syncobj_aliases.is_empty(),
        "cross-session signal_timeline destroys its temporary import handle immediately"
    );
    assert_eq!(
        presenter_node.query_syncobj_fd(redeemed_fd.as_fd()),
        (0, false),
        "point 7 waits until the queue fence completes"
    );

    render_node.complete();
    assert_eq!(
        renderer_events.recv(),
        Ok(SessionEvent::FenceSignalled(submitted))
    );
    assert_eq!(
        presenter_events.recv(),
        Ok(SessionEvent::TimelineSignalled { timeline, point: 7 })
    );
    assert_eq!(
        presenter_node.query_syncobj_fd(redeemed_fd.as_fd()),
        (7, false)
    );
}

#[test]
fn external_host_signal_wakes_watched_display_timeline_and_release_cancels_pending_watches() {
    let node = Arc::new(FakeNode::without_queries());
    let timelines = Arc::new(Timelines::default());
    let (mut session, events) = session_with_timelines(&node, SessionId(1), timelines.clone());

    let timeline = session.export_timeline().unwrap();
    let host_fd = timelines.clone_fd(timeline).unwrap();
    session.watch_timeline(timeline, 5).unwrap();

    node.signal_syncobj_fd(host_fd.as_fd(), 5);
    assert_eq!(
        events.recv(),
        Ok(SessionEvent::TimelineSignalled { timeline, point: 5 })
    );

    // Arm a pending watch on `timeline` (point 9) and another on `second` (point 1).
    let second = session.export_timeline().unwrap();
    let second_fd = timelines.clone_fd(second).unwrap();
    session.watch_timeline(timeline, 9).unwrap();
    session.watch_timeline(second, 1).unwrap();

    // Releasing `timeline` wakes the reporter and cancels the pending point 9 watch before any
    // subsequent mail/events.
    timelines.release(timeline);
    timelines.release(timeline);
    assert_eq!(timelines.clone_fd(timeline).unwrap_err(), Errno::ENOENT);
    assert!(matches!(
        session.signal_timeline(timeline, 6, None),
        Err(CallError::Refused(Errno::ENOENT))
    ));
    assert!(matches!(
        session.watch_timeline(timeline, 6),
        Err(CallError::Refused(Errno::ENOENT))
    ));
    let missing = TimelineId::new(999).unwrap();
    assert!(matches!(
        session.signal_timeline(missing, 1, None),
        Err(CallError::Refused(Errno::ENOENT))
    ));

    // Synchronize on a second timeline watch so we know the reporter processed the release wakeup,
    // then signal the released timeline's old fd and confirm no event is emitted for it.
    node.signal_syncobj_fd(second_fd.as_fd(), 1);
    assert_eq!(
        events.recv(),
        Ok(SessionEvent::TimelineSignalled {
            timeline: second,
            point: 1,
        })
    );
    node.signal_syncobj_fd(host_fd.as_fd(), 9);

    drop(session);
    assert!(
        events.recv().is_err(),
        "dropping session stops the watcher without emitting cancelled timeline events"
    );
}

struct DummyDisplayExecutor;

impl DisplayFiles for DummyDisplayExecutor {
    fn redeem_buffer(&self, _: ExportId) -> Result<OwnedFd, Errno> {
        Err(Errno::ENOENT)
    }

    fn redeem_timeline(&self, _: TimelineId) -> Result<OwnedFd, Errno> {
        Err(Errno::ENOENT)
    }

    fn release_timeline(&self, _: TimelineId) {}
}

impl Executor for DummyDisplayExecutor {
    fn identity(&self) -> Result<DeviceIdentity<Vec<u8>>, Errno> {
        Err(Errno::ENODEV)
    }

    fn open(&self, _: SessionGroup, _: Events, _: SessionFile) -> Result<Box<dyn Session>, Errno> {
        Err(Errno::ENODEV)
    }

    fn health(&self) -> Health {
        Health::Ok
    }

    fn replies(&self) -> bool {
        false
    }

    fn release_export(&self, _: ExportId) -> Result<(), Errno> {
        Err(Errno::ENOENT)
    }

    fn display_files(&self) -> Option<&dyn DisplayFiles> {
        Some(self)
    }
}

#[test]
fn display_files_forwards_through_wrappers_and_is_none_for_replay_and_emulated() {
    let boxed: Box<dyn Executor> = Box::new(DummyDisplayExecutor);
    assert!(boxed.display_files().is_some());

    let shared: Arc<dyn Executor> = Arc::new(DummyDisplayExecutor);
    assert!(shared.display_files().is_some());

    let policed = Policed::new(DummyDisplayExecutor, xe_vendor());
    assert!(policed.display_files().is_some());

    let logged = Logged::new(
        policed,
        Arc::new(Log::lifecycle_on_stderr()),
        VendorFile::render(Xe),
    );
    assert!(logged.display_files().is_some());

    let (ours, peer) = UnixStream::pair().unwrap();
    let held = Held::new(logged, &[], ours).unwrap();
    assert!(held.display_files().is_some());
    drop(peer);

    let snapshot = Snapshot {
        format: Snapshot::FORMAT,
        origin: Origin::Synthetic {
            description: "display files check".into(),
        },
        identity: SnapshotIdentity {
            pci_config: PciConfigHeader([0; 64]),
            drm: SnapshotDrm {
                major: 1,
                minor: 0,
                patch: 0,
                name: "xe".into(),
                date: "0".into(),
                desc: "test".into(),
            },
            character_minors: Vec::new(),
        },
        calls: Vec::new(),
        character_calls: BTreeMap::new(),
    };
    let replay = Replay::new(snapshot.clone());
    assert!(replay.display_files().is_none());

    let emulated = Emulated::new(VendorFile::render(Xe), snapshot, page_size());
    assert!(emulated.display_files().is_none());
}
