// SPDX-License-Identifier: GPL-3.0-only

use std::sync::Arc;

use ftlproxy_backend_region::SessionIds;
use ftlproxy_core::character::FileRegistry;
use ftlproxy_core::drm::{GemClose, GemCloseArgs};
use ftlproxy_core::policy::{HostRewrite, UseDenied};
use ftlproxy_core::walk::{Feature, Ioctl, Operation, Registry, Signal, Syncs};
use ftlproxy_uapi::drm::{DRM_IOCTL_BASE, DRM_IOCTL_GEM_CLOSE};
use ftlproxy_uapi::{ioc_nr, iowr};
use ftlproxy_wire::segment;
use zerocopy::{Immutable, KnownLayout};

use super::*;
use crate::executor_sessions::ExecutorSessions;

#[test]
fn the_create_of_an_object_whose_walk_reports_no_new_object_fails() {
    let close = Ioctl::<NewObjectId>::new::<GemClose, DRM_IOCTL_GEM_CLOSE>();
    let mut args = GemCloseArgs { handle: 7, pad: 0 }.as_bytes().to_vec();
    let id = ObjectId::new(9).unwrap();
    assert_eq!(write_new_object_id(&close, &mut args, id), Err(Errno::EIO));
}

/// The session of the device that a call names, and the executor session behind it.
const NAMED: SessionIds = SessionIds {
    device: SessionId(2),
    executor: SessionId(9),
};

/// The arguments of a call that names files in a chain of links and in an array of sync entries.
#[derive(Clone, Copy, Default, FromBytes, IntoBytes, Immutable, KnownLayout)]
#[repr(C)]
struct NamingArgs {
    links: u64,
    syncs: u64,
    sync_count: u32,
    pad: u32,
}

/// A link of a chain or a sync entry, which names a file.
#[derive(Clone, Copy, Default, FromBytes, IntoBytes, Immutable, KnownLayout)]
#[repr(C)]
struct Named {
    fd: u32,
    pad: u32,
    next: u64,
}

const NAMING: u32 = iowr::<NamingArgs>(DRM_IOCTL_BASE, 0x61);

struct NamingWalk;

impl Walk for NamingWalk {
    type Struct = NamingArgs;

    fn walk<V: Visitor>(s: &mut NamingArgs, v: &mut V) -> Result<(), V::Error> {
        v.chain::<NamedWalk>(&mut s.links)?;
        let syncs = SyncArray {
            ptr: &mut s.syncs,
            count: &mut s.sync_count,
        };
        let binds = SubmittedWork::Bind {
            queue: None,
            completion: None,
            empty: false,
        };
        v.syncs::<NamedWalk>(syncs, binds)?;
        v.reserved(&s.pad)
    }
}

struct NamedWalk;

impl Walk for NamedWalk {
    type Struct = Named;

    fn walk<V: Visitor>(s: &mut Named, v: &mut V) -> Result<(), V::Error> {
        v.names(&mut s.fd, Name::CharacterFile)?;
        v.reserved(&s.pad)
    }
}

impl Link for NamedWalk {
    const MAX_LINKS: usize = 1;

    fn next(s: &mut Named) -> &mut u64 {
        &mut s.next
    }
}

impl Syncs for NamedWalk {
    const MAX_ENTRIES: Option<u32> = None;

    fn check(_: &Named, _: SubmittedWork) -> Result<(), &'static dyn Rule> {
        Ok(())
    }
}

impl WaitSyncs for NamedWalk {
    fn wait_on_queue(_: u32, _: u64) -> Named {
        unreachable!("the walk of a call makes no entries")
    }
}

impl SignalSyncs for NamedWalk {
    fn signal(_: Signal) -> Result<Named, &'static dyn Rule> {
        unreachable!("the walk of a call makes no entries")
    }
}

/// A vendor with the call [`NAMING`] alone.
#[derive(Clone, Copy)]
struct Naming;

impl Registry for Naming {
    fn ioctl<V: Visitor>(&self, nr: u32) -> Option<Ioctl<V>> {
        let naming = Ioctl::new::<NamingWalk, NAMING>();
        (naming.nr() == nr).then_some(naming)
    }
}

impl FileRegistry for Naming {}

impl Policy for Naming {
    fn check_use(&self, _: &dyn Feature) -> Result<(), UseDenied> {
        Ok(())
    }

    fn host_rewrite(&self, _: Operation) -> Option<HostRewrite> {
        None
    }
}

/// The files that a call of [`NAMING`] names in its link and its sync entry once the backend
/// walked it with checks `check`.
fn named_files(check: bool) -> [u32; 2] {
    let listed = Arc::<ExecutorSessions>::default().list(NAMED).unwrap();
    let named = Named {
        fd: NAMED.device.0,
        ..Named::default()
    };
    let mut segments = Vec::new();
    for _ in 0..2 {
        segment::push(&mut segments, size_of::<Named>().try_into().unwrap())
            .unwrap()
            .copy_from_slice(named.as_bytes());
    }
    let args = NamingArgs {
        sync_count: 1,
        ..NamingArgs::default()
    };
    let call = CallArgs {
        nr: ioc_nr(NAMING),
        args: args.as_bytes(),
        segments: &segments,
        pages: &mut [],
        max_return_segments: u32::MAX,
    };
    let usage = Usage::new(None);
    let Ok(walked) = Sent::read(&Naming, &usage, &listed, call, check) else {
        panic!("the walk refuses the call");
    };
    let mut sent_segments = walked.segments;
    let mut sent = Segments::new(&mut sent_segments);
    [(); 2].map(|()| {
        let bytes = sent.next().unwrap().unwrap();
        Named::read_from_bytes(bytes).unwrap().fd
    })
}

#[test]
fn a_file_that_a_link_or_a_sync_entry_names_crosses_as_its_executor_session() {
    let executor = NAMED.executor.0;
    assert_eq!(named_files(true), [executor, executor]);
}

#[test]
fn a_file_that_a_link_or_a_sync_entry_names_crosses_as_its_executor_session_without_checks() {
    let executor = NAMED.executor.0;
    assert_eq!(named_files(false), [executor, executor]);
}
