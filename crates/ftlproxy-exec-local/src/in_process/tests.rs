// SPDX-License-Identifier: GPL-3.0-only

use std::ffi::c_void;
use std::num::NonZeroU64;
use std::ops::Range as Span;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::os::unix::thread::RawPthread;
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};

use ftlproxy_core::character::FileRegistry;
use ftlproxy_core::driver::Condition;
use ftlproxy_core::policy::{HostRewrite, Policy, UseDenied};
use ftlproxy_core::walk::{
    Backing, Binding, BoundObject, Completion, Feature, Ioctl, Operation, Registry, Rule, Signal,
    SignalSyncs, SubmittedWork, SyncArray, Syncs, Visitor, WaitSyncs, Walk,
};
use ftlproxy_executor::{
    BindCall, CallError, GpuAccess, InProcess, MemoryChange, MemoryRun, Session, discard_events,
};
use ftlproxy_host_driver::bind::{
    BindCompletion, BindError, MemoryBindError, MemoryBinder, MemoryMap,
};
use ftlproxy_host_driver::copy::{CopyEngine, CopyFailure};
use ftlproxy_host_driver::region::RegionSizeError;
use ftlproxy_host_driver::{
    DeviceFile, FileCall, HostDriver, Mapped, Node, SessionCall, UserFenceWait, page_size,
};
use ftlproxy_log::CountedEngine;
use ftlproxy_mutex_lock::lock;
use ftlproxy_uapi::iow;
use ftlproxy_wire::session::SessionVm;
use ftlproxy_wire::{Errno, SessionId};
use vm_memory::MmapRegion;
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

use crate::{LocalSession, NodeFile, SessionTables};

const BIND_NR: u32 = 0x40;
const BIND_CMD: u32 = iow::<TestBindArgs>(b'd', 0x40);
const OP_MAP: u32 = 1;
const OP_UNMAP: u32 = 2;
const ADDR: u64 = 0x10_0000;
const READ_WRITE: i32 = libc::PROT_READ | libc::PROT_WRITE;

#[derive(Clone, Copy, Default, IntoBytes, FromBytes, Immutable, KnownLayout)]
#[repr(C)]
struct TestBindArgs {
    op: u32,
    sync_count: u32,
    addr: u64,
    range: u64,
    userptr: u64,
    syncs: u64,
}

#[derive(Clone, Copy, Default, IntoBytes, FromBytes, Immutable, KnownLayout)]
#[repr(C)]
struct TestSync {
    addr: u64,
    value: u64,
}

impl Walk for TestSync {
    type Struct = TestSync;

    fn walk<V: Visitor>(s: &mut Self::Struct, visitor: &mut V) -> Result<(), V::Error> {
        visitor.scalar(&mut s.addr)?;
        visitor.scalar(&mut s.value)
    }
}

impl Syncs for TestSync {
    const MAX_ENTRIES: Option<u32> = None;

    fn check(_: &Self::Struct, _: SubmittedWork) -> Result<(), &'static dyn Rule> {
        Ok(())
    }
}

impl WaitSyncs for TestSync {
    fn wait_on_queue(handle: u32, point: u64) -> Self::Struct {
        TestSync {
            addr: u64::from(handle),
            value: point,
        }
    }
}

impl SignalSyncs for TestSync {
    fn signal(signal: Signal) -> Result<Self::Struct, &'static dyn Rule> {
        Ok(match signal {
            Signal::UserFence { addr, value } => TestSync { addr, value },
            Signal::Timeline { handle, point } => TestSync {
                addr: u64::from(handle),
                value: point,
            },
        })
    }
}

impl Walk for TestBindArgs {
    type Struct = TestBindArgs;

    fn walk<V: Visitor>(s: &mut Self::Struct, visitor: &mut V) -> Result<(), V::Error> {
        visitor.file_vm()?;
        let mut handle = 0u32;
        let binding = match s.op {
            OP_MAP => Binding::Map {
                addr: s.addr,
                range: s.range,
                backing: Backing::Memory { addr: s.userptr },
                writable: true,
            },
            OP_UNMAP => Binding::Unmap {
                addr: s.addr,
                range: s.range,
            },
            _ => unreachable!("test uses only OP_MAP and OP_UNMAP"),
        };
        visitor.binds(BoundObject::Handle(&mut handle), binding)?;
        visitor.syncs::<TestSync>(
            SyncArray {
                ptr: &mut s.syncs,
                count: &mut s.sync_count,
            },
            SubmittedWork::Bind {
                queue: None,
                completion: None,
                empty: false,
            },
        )
    }
}

struct TestDriverState {
    fail_wait: AtomicBool,
    panic_wait: AtomicBool,
    waits: AtomicUsize,
    observed_region: Mutex<Option<Weak<MmapRegion>>>,
    strong_during_wait: AtomicUsize,
}

impl TestDriverState {
    const fn new() -> Self {
        Self {
            fail_wait: AtomicBool::new(false),
            panic_wait: AtomicBool::new(false),
            waits: AtomicUsize::new(0),
            observed_region: Mutex::new(None),
            strong_during_wait: AtomicUsize::new(0),
        }
    }
}

#[derive(Clone, Copy)]
struct TestVendor {
    state: &'static TestDriverState,
}

impl FileRegistry for TestVendor {}

impl Registry for TestVendor {
    fn ioctl<V: Visitor>(&self, nr: u32) -> Option<Ioctl<V>> {
        (nr == BIND_NR).then_some(Ioctl::new::<TestBindArgs, BIND_CMD>())
    }

    fn file_vm(&self) -> Option<Completion> {
        Some(Completion::Syncobj)
    }
}

impl Policy for TestVendor {
    fn check_use(&self, _: &dyn Feature) -> Result<(), UseDenied> {
        Ok(())
    }

    fn host_rewrite(&self, _: Operation) -> Option<HostRewrite> {
        None
    }
}

struct TestBindCompletion {
    state: &'static TestDriverState,
}

impl BindCompletion for TestBindCompletion {
    fn signal(&self) -> Signal {
        Signal::UserFence { addr: 0, value: 1 }
    }

    fn wait(self: Box<Self>, _: &dyn Node) -> Result<(), Errno> {
        assert!(
            self.state.waits.fetch_add(1, Ordering::AcqRel) < usize::MAX,
            "test wait count overflowed"
        );
        if let Some(weak) = lock(&self.state.observed_region).as_ref() {
            self.state
                .strong_during_wait
                .store(weak.strong_count(), Ordering::Release);
        }
        assert!(
            !self.state.panic_wait.load(Ordering::Acquire),
            "injected test bind wait panic"
        );
        if self.state.fail_wait.load(Ordering::Acquire) {
            Err(Errno::EIO)
        } else {
            Ok(())
        }
    }
}

struct NoopBinder;

impl MemoryBinder for NoopBinder {
    fn bind(&mut self, _: SessionVm, _: &[MemoryMap]) -> Result<(), MemoryBindError> {
        Ok(())
    }

    fn unbind(&mut self, _: SessionVm, _: &[Span<u64>]) -> Result<(), BindError> {
        Ok(())
    }
}

impl HostDriver for TestVendor {
    fn mmap_offset(&self, _: &dyn Node, _: u32) -> Result<u64, Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    fn user_fence_wait(
        &self,
        _: u64,
        _: Condition,
        _: Option<u32>,
    ) -> Result<Arc<dyn UserFenceWait>, Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    fn counted_engine(&self, name: &str) -> CountedEngine {
        CountedEngine::Unknown(name.to_owned())
    }

    fn memory_binder(&self, _: &Arc<dyn Node>) -> Result<Box<dyn MemoryBinder>, MemoryBindError> {
        Ok(Box::new(NoopBinder))
    }

    fn bind_completion(&self, _: Option<u32>) -> Result<Box<dyn BindCompletion>, Errno> {
        Ok(Box::new(TestBindCompletion { state: self.state }))
    }

    fn copy_engine(&self, _: &Arc<dyn Node>) -> Result<Option<Box<dyn CopyEngine>>, CopyFailure> {
        Ok(None)
    }

    fn sweep(&self, _: &mut SessionCall<'_>) {}

    fn shared_region_size(
        &self,
        _: &mut FileCall<'_>,
    ) -> Result<Option<NonZeroU64>, RegionSizeError> {
        Ok(None)
    }

    fn queue_banned(&self, _: &dyn Node, _: u32) -> Result<bool, Errno> {
        Err(Errno::EOPNOTSUPP)
    }
}

struct FakeNode;

impl DeviceFile for FakeNode {
    unsafe fn ioctl(&self, _: u32, _: *mut c_void) -> Result<(), Errno> {
        Ok(())
    }
}

impl Node for FakeNode {
    fn map(&self, _: u32, _: u64) -> Result<Arc<dyn Mapped>, Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    fn interrupt(&self, _: RawPthread) -> Result<(), Errno> {
        Ok(())
    }

    fn handle_to_fd(&self, _: u32) -> Result<OwnedFd, Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    fn fd_to_handle(&self, _: BorrowedFd<'_>) -> Result<u32, Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    fn reopen(&self) -> Result<Arc<dyn Node>, Errno> {
        Err(Errno::EOPNOTSUPP)
    }
}

fn page_len() -> usize {
    usize::try_from(page_size().get()).unwrap()
}

fn test_memory() -> Arc<MmapRegion> {
    let flags = libc::MAP_ANONYMOUS | libc::MAP_PRIVATE;
    Arc::new(MmapRegion::build(None, page_len(), READ_WRITE, flags).unwrap())
}

fn test_session(state: &'static TestDriverState) -> LocalSession<TestVendor> {
    let file = Arc::new(tempfile::tempfile().unwrap());
    let node: Arc<dyn Node> = Arc::new(FakeNode);
    LocalSession::new(
        SessionId(1),
        TestVendor { state },
        NodeFile { node, file },
        discard_events(),
        None,
        page_size(),
        SessionTables::default(),
    )
    .unwrap()
}

fn map_deferred(
    session: &mut LocalSession<TestVendor>,
    region: &Arc<MmapRegion>,
    addr: u64,
) -> ftlproxy_executor::DeferredBind {
    let len = page_len();
    let args = TestBindArgs {
        op: OP_MAP,
        addr,
        range: len as u64,
        userptr: region.as_ptr().addr() as u64,
        ..Default::default()
    };
    let run = MemoryRun {
        memory: region.clone(),
        offset: 0,
        len,
        addr,
    };
    let outcome = session
        .bind_call_deferred(BindCall {
            nr: BIND_NR,
            vm: SessionVm::OfFile,
            changes: vec![MemoryChange::Map {
                run,
                access: GpuAccess::ReadWrite,
            }],
            args: args.as_bytes(),
            segments: &[],
            max_return_segments: u32::MAX,
        })
        .unwrap();
    let ftlproxy_executor::CallOutcome::DeferredBind { executed, bind } = outcome else {
        panic!("expected CallOutcome::DeferredBind");
    };
    assert!(executed.called.result.is_ok());
    bind
}

fn unmap_deferred(
    session: &mut LocalSession<TestVendor>,
    addr: u64,
) -> ftlproxy_executor::DeferredBind {
    let len = page_len() as u64;
    let args = TestBindArgs {
        op: OP_UNMAP,
        addr,
        range: len,
        ..Default::default()
    };
    let outcome = session
        .bind_call_deferred(BindCall {
            nr: BIND_NR,
            vm: SessionVm::OfFile,
            changes: vec![MemoryChange::Unmap(addr..addr + len)],
            args: args.as_bytes(),
            segments: &[],
            max_return_segments: u32::MAX,
        })
        .unwrap();
    let ftlproxy_executor::CallOutcome::DeferredBind { executed, bind } = outcome else {
        panic!("expected CallOutcome::DeferredBind");
    };
    assert!(executed.called.result.is_ok());
    bind
}

#[test]
fn unmapped_region_stays_alive_until_deferred_bind_completes() {
    static STATE: TestDriverState = TestDriverState::new();
    let mut session = test_session(&STATE);
    let region = test_memory();
    assert_eq!(Arc::strong_count(&region), 1);

    let map_bind = map_deferred(&mut session, &region, ADDR);
    assert_eq!(Arc::strong_count(&region), 3);
    map_bind.wait().unwrap();
    assert_eq!(Arc::strong_count(&region), 2);

    let unmap_bind = unmap_deferred(&mut session, ADDR);
    assert_eq!(
        Arc::strong_count(&region),
        2,
        "removed region must stay alive inside DeferredBind while GPU unbind is pending"
    );
    unmap_bind.wait().unwrap();
    assert_eq!(
        Arc::strong_count(&region),
        1,
        "removed region drops once DeferredBind::wait returns Ok"
    );
}

#[test]
fn dropping_deferred_bind_runs_completion_before_releasing_regions() {
    static STATE: TestDriverState = TestDriverState::new();
    let mut session = test_session(&STATE);
    let region = test_memory();

    map_deferred(&mut session, &region, ADDR).wait().unwrap();
    assert_eq!(STATE.waits.load(Ordering::Acquire), 1);
    assert_eq!(Arc::strong_count(&region), 2);

    let unmap_bind = unmap_deferred(&mut session, ADDR);
    assert_eq!(STATE.waits.load(Ordering::Acquire), 1);
    assert_eq!(Arc::strong_count(&region), 2);

    let weak = Arc::downgrade(&region);
    assert!(lock(&STATE.observed_region).replace(weak.clone()).is_none());
    drop(region);
    assert_eq!(weak.strong_count(), 1);

    drop(unmap_bind);
    assert_eq!(
        STATE.waits.load(Ordering::Acquire),
        2,
        "dropping DeferredBind without wait() must still run its completion closure"
    );
    assert_eq!(
        STATE.strong_during_wait.load(Ordering::Acquire),
        1,
        "removed region must stay alive while Drop runs completion.wait()"
    );
    assert_eq!(
        weak.strong_count(),
        0,
        "removed region drops once Drop finishes waiting"
    );
}

#[test]
fn failed_non_userptr_deferred_bind_marks_session_lost() {
    static STATE: TestDriverState = TestDriverState::new();
    STATE.fail_wait.store(true, Ordering::Release);
    let mut session = test_session(&STATE);
    let args = TestBindArgs {
        op: OP_UNMAP,
        addr: ADDR,
        range: page_len() as u64,
        ..Default::default()
    };

    let ftlproxy_executor::CallOutcome::DeferredBind { bind, .. } = session
        .call_deferred(BIND_NR, args.as_bytes(), &[])
        .unwrap()
    else {
        panic!("expected CallOutcome::DeferredBind");
    };
    assert_eq!(bind.wait(), Err(Errno::EIO));

    STATE.fail_wait.store(false, Ordering::Release);
    assert!(matches!(
        session.call_deferred(BIND_NR, args.as_bytes(), &[]),
        Err(CallError::Lost)
    ));
}

#[test]
fn failed_deferred_bind_marks_session_lost_and_leaks_regions() {
    static STATE: TestDriverState = TestDriverState::new();
    let mut session = test_session(&STATE);
    let first = test_memory();
    let second = test_memory();

    map_deferred(&mut session, &first, ADDR).wait().unwrap();
    assert_eq!(Arc::strong_count(&first), 2);

    STATE.fail_wait.store(true, Ordering::Release);
    let replace_bind = map_deferred(&mut session, &second, ADDR);
    assert_eq!(Arc::strong_count(&first), 2);
    assert_eq!(Arc::strong_count(&second), 3);

    assert_eq!(replace_bind.wait(), Err(Errno::EIO));

    let probe = TestBindArgs {
        op: OP_UNMAP,
        addr: ADDR,
        range: page_len() as u64,
        ..Default::default()
    };
    assert!(matches!(
        session.call_deferred(BIND_NR, probe.as_bytes(), &[]),
        Err(CallError::Lost)
    ));

    drop(session);
    assert_eq!(
        Arc::strong_count(&first),
        2,
        "removed region is leaked when DeferredBind fails"
    );
    assert_eq!(
        Arc::strong_count(&second),
        2,
        "added region is leaked when DeferredBind fails"
    );
}

#[test]
fn panicking_deferred_bind_marks_session_lost_and_leaks_regions() {
    static STATE: TestDriverState = TestDriverState::new();
    let mut session = test_session(&STATE);
    let first = test_memory();
    let second = test_memory();

    map_deferred(&mut session, &first, ADDR).wait().unwrap();
    assert_eq!(Arc::strong_count(&first), 2);

    STATE.panic_wait.store(true, Ordering::Release);
    let replace_bind = map_deferred(&mut session, &second, ADDR);
    assert_eq!(Arc::strong_count(&first), 2);
    assert_eq!(Arc::strong_count(&second), 3);

    let panicked = panic::catch_unwind(AssertUnwindSafe(|| replace_bind.wait()));
    assert!(panicked.is_err());

    let probe = TestBindArgs {
        op: OP_UNMAP,
        addr: ADDR,
        range: page_len() as u64,
        ..Default::default()
    };
    assert!(matches!(
        session.call(BIND_NR, probe.as_bytes(), &[]),
        Err(CallError::Lost)
    ));

    drop(session);
    assert_eq!(
        Arc::strong_count(&first),
        2,
        "removed region is leaked when DeferredBind panics"
    );
    assert_eq!(
        Arc::strong_count(&second),
        2,
        "added region is leaked when DeferredBind panics"
    );
}
