// SPDX-License-Identifier: GPL-3.0-only

use std::fs::File;
use std::io::Write;
use std::num::NonZeroU64;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};

use ftlproxy_core::character::FileRegistry;
use ftlproxy_core::driver::Condition;
use ftlproxy_core::policy::{HostRewrite, Policy, UseDenied};
use ftlproxy_core::walk::{Feature, Ioctl, Operation, Registry, Visitor};
use ftlproxy_exec_local::{LocalSession as ExecLocalSession, NodeFile, SessionTables};
use ftlproxy_executor::{CallError, Session};
use ftlproxy_file_vm_stand_in::StandIn;
use ftlproxy_host_driver::bind::{BindCompletion, MemoryBindError, MemoryBinder};
use ftlproxy_host_driver::copy::{CopyEngine, CopyFailure};
use ftlproxy_host_driver::region::RegionSizeError;
use ftlproxy_host_driver::{FileCall, HostDriver, Node, SessionCall, UserFenceWait, page_size};
use ftlproxy_log::CountedEngine;
use ftlproxy_wire::session::{SessionEvent, SessionReply, SessionRequest, WatchId};
use ftlproxy_wire::{Errno, SessionFile, SessionId};

use super::LocalSession;
use crate::fake::FakeNode;
use crate::xe_vendor;

#[derive(Clone, Copy)]
struct CharacterStandIn;

impl Registry for CharacterStandIn {
    fn ioctl<V: Visitor>(&self, nr: u32) -> Option<Ioctl<V>> {
        StandIn::new(None).ioctl(nr)
    }
}

impl FileRegistry for CharacterStandIn {
    fn on(self, file: SessionFile) -> Option<Self> {
        matches!(file, SessionFile::Character(0)).then_some(self)
    }

    fn file(&self) -> SessionFile {
        SessionFile::Character(0)
    }
}

impl Policy for CharacterStandIn {
    fn check_use(&self, used: &dyn Feature) -> Result<(), UseDenied> {
        StandIn::new(None).check_use(used)
    }

    fn host_rewrite(&self, operation: Operation) -> Option<HostRewrite> {
        StandIn::new(None).host_rewrite(operation)
    }
}

impl HostDriver for CharacterStandIn {
    fn mmap_offset(&self, node: &dyn Node, handle: u32) -> Result<u64, Errno> {
        StandIn::new(None).mmap_offset(node, handle)
    }

    fn user_fence_wait(
        &self,
        addr: u64,
        condition: Condition,
        queue: Option<u32>,
    ) -> Result<Arc<dyn UserFenceWait>, Errno> {
        StandIn::new(None).user_fence_wait(addr, condition, queue)
    }

    fn counted_engine(&self, name: &str) -> CountedEngine {
        StandIn::new(None).counted_engine(name)
    }

    fn memory_binder(
        &self,
        node: &Arc<dyn Node>,
    ) -> Result<Box<dyn MemoryBinder>, MemoryBindError> {
        StandIn::new(None).memory_binder(node)
    }

    fn bind_completion(&self, queue: Option<u32>) -> Result<Box<dyn BindCompletion>, Errno> {
        StandIn::new(None).bind_completion(queue)
    }

    fn copy_engine(
        &self,
        node: &Arc<dyn Node>,
    ) -> Result<Option<Box<dyn CopyEngine>>, CopyFailure> {
        StandIn::new(None).copy_engine(node)
    }

    fn sweep(&self, call: &mut SessionCall<'_>) {
        StandIn::new(None).sweep(call);
    }

    fn shared_region_size(
        &self,
        query: &mut FileCall<'_>,
    ) -> Result<Option<NonZeroU64>, RegionSizeError> {
        StandIn::new(None).shared_region_size(query)
    }

    fn queue_banned(&self, node: &dyn Node, handle: u32) -> Result<bool, Errno> {
        StandIn::new(None).queue_banned(node, handle)
    }
}

fn session_on_socket() -> (
    ExecLocalSession<CharacterStandIn>,
    Receiver<SessionEvent>,
    UnixStream,
) {
    let (file, peer) = UnixStream::pair().unwrap();
    let (sender, events) = mpsc::channel();
    let session = ExecLocalSession::new(
        SessionId(1),
        CharacterStandIn,
        NodeFile {
            node: Arc::new(FakeNode::without_queries()),
            file: Arc::new(File::from(OwnedFd::from(file))),
        },
        Arc::new(move |event| sender.send(event).unwrap()),
        None,
        page_size(),
        SessionTables::default(),
    )
    .unwrap();
    (session, events, peer)
}

fn watch_file(session: &mut ExecLocalSession<CharacterStandIn>, watch: u32) {
    let started = session.run(SessionRequest::WatchFile(WatchId(watch)));
    assert_eq!(started.unwrap(), SessionReply::Done);
}

fn fired(watch: u32, result: Result<(), Errno>) -> SessionEvent {
    SessionEvent::WatchFired {
        watch: WatchId(watch),
        result,
    }
}

#[test]
fn a_watch_of_the_host_file_fires_once_a_read_of_it_finds_data() {
    let (mut session, events, mut peer) = session_on_socket();
    watch_file(&mut session, 3);
    peer.write_all(&[1]).unwrap();
    assert_eq!(events.recv(), Ok(fired(3, Ok(()))));
    watch_file(&mut session, 3);
    assert_eq!(events.recv(), Ok(fired(3, Ok(()))), "the data is unread");
}

#[test]
fn a_cancelled_watch_of_the_host_file_never_fires() {
    let (mut session, events, mut peer) = session_on_socket();
    watch_file(&mut session, 3);
    let cancel = SessionRequest::CancelWatch { watch: WatchId(3) };
    assert_eq!(session.run(cancel).unwrap(), SessionReply::Done);
    peer.write_all(&[1]).unwrap();
    assert_eq!(events.try_recv(), Err(TryRecvError::Empty));
}

#[test]
fn a_watch_of_a_host_file_that_hangs_up_fails_with_eio() {
    let (mut session, events, peer) = session_on_socket();
    watch_file(&mut session, 3);
    drop(peer);
    assert_eq!(events.recv(), Ok(fired(3, Err(Errno::EIO))));
}

#[test]
fn a_session_watches_its_host_file_once_at_a_time() {
    let (mut session, events, mut peer) = session_on_socket();
    watch_file(&mut session, 3);
    let second = session.run(SessionRequest::WatchFile(WatchId(4)));
    assert!(
        matches!(second, Err(CallError::Refused(Errno::EBUSY))),
        "{second:?}"
    );
    peer.write_all(&[1]).unwrap();
    assert_eq!(events.recv(), Ok(fired(3, Ok(()))));
    watch_file(&mut session, 4);
    assert_eq!(events.recv(), Ok(fired(4, Ok(()))));
}

#[test]
fn a_watch_of_the_host_file_on_a_render_session_is_refused_with_enodev() {
    let (file, _peer) = UnixStream::pair().unwrap();
    let (sender, _events) = mpsc::channel();
    let mut session = LocalSession::new(
        SessionId(1),
        xe_vendor(),
        NodeFile {
            node: Arc::new(FakeNode::without_queries()),
            file: Arc::new(File::from(OwnedFd::from(file))),
        },
        Arc::new(move |event| sender.send(event).unwrap()),
        None,
        page_size(),
        SessionTables::default(),
    )
    .unwrap();
    let refused = session.run(SessionRequest::WatchFile(WatchId(1)));
    assert!(
        matches!(refused, Err(CallError::Refused(Errno::ENODEV))),
        "{refused:?}"
    );
}
