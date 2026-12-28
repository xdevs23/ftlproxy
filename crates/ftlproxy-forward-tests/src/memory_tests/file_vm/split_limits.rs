// SPDX-License-Identifier: GPL-3.0-only

//! The split submission of a driver whose wait array takes [`WAITS`] entries and whose signal array
//! takes [`SIGNALS`] entries, the signal that the host appends among them.

use core::num::NonZeroU64;

use ftlproxy_core::driver::{Create, Driver, DriverState, GuestServices, Rewrite};
use ftlproxy_core::policy::{HostRewrite, Policy, UseDenied};
use ftlproxy_core::walk::{
    Completion, Feature, Ioctl, Name, Operation, Registry, Rule, Signal, SignalSyncs,
    SubmittedWork, SyncArray, Syncs, Visitor, WaitSyncs, Walk,
};
use ftlproxy_file_vm_stand_in::uapi::{
    IOCTL_SPLIT_SUBMIT, SYNC_SIGNAL, SYNC_USER_FENCE, SplitSubmit, SyncEntry,
};
use ftlproxy_file_vm_stand_in::{StandIn, SyncWalk};
use ftlproxy_uapi::ioc_nr;
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::{Fence, ObjectId};
use zerocopy::{FromBytes, IntoBytes};

use super::{FileVmSetup, Sent};
use crate::memory_tests::queue_id;

const WAITS: u32 = 2;

const SIGNALS: u32 = 4;

struct LimitedWaits;

impl Walk for LimitedWaits {
    type Struct = SyncEntry;

    fn walk<V: Visitor>(s: &mut SyncEntry, v: &mut V) -> Result<(), V::Error> {
        SyncWalk::walk(s, v)
    }
}

impl Syncs for LimitedWaits {
    const MAX_ENTRIES: Option<u32> = Some(WAITS);

    fn check(s: &SyncEntry, work: SubmittedWork) -> Result<(), &'static dyn Rule> {
        SyncWalk::check(s, work)
    }
}

impl WaitSyncs for LimitedWaits {
    fn wait_on_queue(queue: u32, point: u64) -> SyncEntry {
        SyncWalk::wait_on_queue(queue, point)
    }
}

struct LimitedSignals;

impl Walk for LimitedSignals {
    type Struct = SyncEntry;

    fn walk<V: Visitor>(s: &mut SyncEntry, v: &mut V) -> Result<(), V::Error> {
        SyncWalk::walk(s, v)
    }
}

impl Syncs for LimitedSignals {
    const MAX_ENTRIES: Option<u32> = Some(SIGNALS);

    fn check(s: &SyncEntry, work: SubmittedWork) -> Result<(), &'static dyn Rule> {
        SyncWalk::check(s, work)
    }
}

impl SignalSyncs for LimitedSignals {
    fn signal(signal: Signal) -> Result<SyncEntry, &'static dyn Rule> {
        SyncWalk::signal(signal)
    }
}

struct LimitedSplitSubmitWalk;

impl Walk for LimitedSplitSubmitWalk {
    type Struct = SplitSubmit;

    fn walk<V: Visitor>(s: &mut SplitSubmit, v: &mut V) -> Result<(), V::Error> {
        let queue = v.queue(s.queue, Errno::ENOENT)?;
        let submitted = SubmittedWork::Exec {
            queue: s.queue,
            completion: queue.map(|queue| queue.completion),
            writes_user_fences: Some(true),
        };
        v.names(
            &mut s.queue,
            Name::Queue {
                unknown: Errno::ENOENT,
            },
        )?;
        let waits = SyncArray {
            ptr: &mut s.waits,
            count: &mut s.num_waits,
        };
        let signals = SyncArray {
            ptr: &mut s.signals,
            count: &mut s.num_signals,
        };
        v.split_syncs::<LimitedWaits, LimitedSignals>(waits, signals, submitted)?;
        v.reserved(&s.pad)?;
        v.scalar(&mut s.address)
    }
}

/// The stand-in driver with a split submission whose arrays have limits, and whose signal array
/// has user fences that the GPU writes.
struct LimitedSplitArrays(StandIn);

impl Registry for LimitedSplitArrays {
    fn ioctl<V: Visitor>(&self, nr: u32) -> Option<Ioctl<V>> {
        let limited = Ioctl::new::<LimitedSplitSubmitWalk, IOCTL_SPLIT_SUBMIT>();
        if limited.nr() == nr {
            Some(limited)
        } else {
            self.0.ioctl(nr)
        }
    }

    fn file_vm(&self) -> Option<Completion> {
        self.0.file_vm()
    }
}

impl Policy for LimitedSplitArrays {
    fn check_use(&self, feature: &dyn Feature) -> Result<(), UseDenied> {
        self.0.check_use(feature)
    }

    fn host_rewrite(&self, operation: Operation) -> Option<HostRewrite> {
        self.0.host_rewrite(operation)
    }
}

impl Driver for LimitedSplitArrays {
    fn commands(&self) -> &'static [Option<ftlproxy_uapi::Ioctl>] {
        self.0.commands()
    }

    fn forwards(&self, nr: u32) -> bool {
        self.0.forwards(nr)
    }

    fn local(
        &self,
        nr: u32,
        args: &mut [u8],
        guest: &mut dyn GuestServices,
    ) -> Option<Result<(), Errno>> {
        self.0.local(nr, args, guest)
    }

    fn rewrite(&self, operation: Operation) -> Option<&'static Rewrite> {
        self.0.rewrite(operation)
    }

    fn create_memory_object(
        &self,
        size: u64,
        state: &mut DriverState,
        create: &mut Create<'_>,
    ) -> Result<ObjectId, Errno> {
        self.0.create_memory_object(size, state, create)
    }
}

struct LimitedSetup {
    setup: FileVmSetup<LimitedSplitArrays>,
    queue: u32,
}

impl LimitedSetup {
    fn new() -> LimitedSetup {
        let driver = LimitedSplitArrays(StandIn::new(Some(Completion::Syncobj)));
        let mut setup = FileVmSetup::of_driver(driver);
        let queue = setup.queue().unwrap();
        setup.host.sent.clear();
        LimitedSetup { setup, queue }
    }

    fn submit(&mut self, waits: &[SyncEntry], signals: &[SyncEntry]) -> Result<(), Errno> {
        let mut split = SplitSubmit {
            queue: self.queue,
            num_waits: u32::try_from(waits.len()).unwrap(),
            waits: self.setup.write_at(0, waits),
            num_signals: u32::try_from(signals.len()).unwrap(),
            pad: 0,
            signals: self.setup.write_at(0x200, signals),
            address: 0x10_0000,
        };
        self.setup.forward(IOCTL_SPLIT_SUBMIT, &mut split)
    }

    fn sent(&self) -> &Sent {
        let sent = self.setup.host.sent.last().unwrap();
        assert_eq!(sent.nr, ioc_nr(IOCTL_SPLIT_SUBMIT));
        sent
    }
}

fn wait(handle: u32) -> SyncEntry {
    SyncEntry {
        handle,
        flags: 0,
        point: 1,
        addr: 0,
    }
}

fn user_fence(addr: u64) -> SyncEntry {
    SyncEntry {
        handle: 0,
        flags: SYNC_SIGNAL | SYNC_USER_FENCE,
        point: 9,
        addr,
    }
}

#[test]
fn a_split_submission_sends_as_many_waits_on_host_fences_as_the_wait_array_takes() {
    let mut limited = LimitedSetup::new();
    for (handle, point) in [(11, 3), (12, 4), (13, 5)] {
        let fence = Fence {
            queue: queue_id(7),
            point: NonZeroU64::new(point).unwrap(),
        };
        assert_eq!(limited.setup.file.pending.insert(handle, fence), None);
    }

    let waits = [wait(11), wait(12), wait(13)];
    limited.submit(&waits, &[]).unwrap();
    let sent = limited.sent();
    let split = SplitSubmit::read_from_bytes(&sent.args).unwrap();
    assert_eq!((split.num_waits, split.num_signals), (WAITS, 0));
    let host_waits = [SyncWalk::wait_on_queue(7, 3), SyncWalk::wait_on_queue(7, 4)];
    assert_eq!(sent.segments, [host_waits.as_bytes().to_vec()]);
    assert_eq!(
        limited.setup.file.waited,
        [(13, Some(1))],
        "the guest waits for the fence that the wait array has no room for"
    );
}

#[test]
fn an_exec_sends_user_fences_in_its_signal_array_up_to_the_room_beside_the_signal_of_the_host() {
    let mut limited = LimitedSetup::new();
    let fits = [user_fence(0x1000), user_fence(0x2000), user_fence(0x3000)];
    limited.submit(&[], &fits).unwrap();
    let sent = limited.sent();
    let split = SplitSubmit::read_from_bytes(&sent.args).unwrap();
    assert_eq!((split.num_waits, split.num_signals), (0, SIGNALS - 1));
    assert_eq!(sent.segments, [fits.as_bytes().to_vec()]);

    limited.setup.host.sent.clear();
    let one_too_many = [fits.as_slice(), &[user_fence(0x4000)]].concat();
    assert_eq!(limited.submit(&[], &one_too_many), Err(Errno::EINVAL));
    assert!(limited.setup.host.sent.is_empty());
}
