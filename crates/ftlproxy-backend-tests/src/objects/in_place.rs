// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeSet;
use std::sync::Arc;

use ftlproxy_backend_objects::Failure;
use ftlproxy_residency::{ExecutorForm, New, Residency, Resident, Runs};
use ftlproxy_residency_mirrored::Mirrored;
use ftlproxy_uapi::narrow;
use ftlproxy_uapi_xe::*;
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::{Compare, ObjectId, SessionEvent, Watch, WatchId};
use ftlproxy_xe::nr::{EXEC, EXEC_QUEUE_DESTROY, GEM_CREATE, VM_BIND};
use vm_memory::GuestMemoryMmap;

use super::recording_session::{RecordedRequest, completion, fired, point, read_changed};
use super::setup::{Setup, run};
use super::{MAP, PAGE_SIZE, RAM};
use crate::no_extensions;

struct InPlace;

struct InPlaceObject(u64);

struct InPlacePages {
    size: u64,
    runs: Runs,
}

impl Residency for InPlace {
    fn resident(&self, new: New, _: &GuestMemoryMmap) -> Result<Box<dyn Resident>, Errno> {
        Ok(match new {
            New::GuestRam { size, runs } => Box::new(InPlacePages {
                size,
                runs: Runs::new(runs),
            }),
            New::Host { size } => Box::new(InPlaceObject(size)),
        })
    }
}

impl Resident for InPlaceObject {
    fn size(&self) -> u64 {
        self.0
    }

    fn executor_form(&mut self) -> ExecutorForm<'_> {
        ExecutorForm::Object
    }

    fn share(&self) -> Result<Box<dyn Resident>, Errno> {
        Ok(Box::new(InPlaceObject(self.0)))
    }
}

impl Resident for InPlacePages {
    fn size(&self) -> u64 {
        self.size
    }

    fn executor_form(&mut self) -> ExecutorForm<'_> {
        ExecutorForm::GuestPages(&self.runs)
    }

    fn share(&self) -> Result<Box<dyn Resident>, Errno> {
        Ok(Box::new(InPlacePages {
            size: self.size,
            runs: self.runs.clone(),
        }))
    }
}

#[test]
fn an_object_of_guest_pages_never_reaches_the_executor() {
    let mut setup = Setup::with_residency(Arc::new(InPlace));
    let create = DrmXeGemCreate {
        size: PAGE_SIZE,
        placement: 1,
        cpu_caching: const { narrow(DRM_XE_GEM_CPU_CACHING_WB) },
        ..Default::default()
    };
    let created = setup.call(GEM_CREATE, &create, &no_extensions(), Some(&[run(RAM, 1)]));
    assert!(matches!(
        created,
        Err(Failure::Refused {
            errno: Errno::EINVAL,
            ..
        })
    ));
    assert_eq!(setup.seen(), []);
}

#[test]
fn a_session_without_synced_objects_writes_reads_back_and_holds_nothing() {
    let mut setup = Setup::with_residency(Arc::new(InPlace));
    let object = setup.create_in_vram(1);
    let target = setup.create_in_vram(1);
    let (vm, long_running) = (setup.vm(), setup.long_running_vm());
    setup.bind(vm, MAP, object, 0, PAGE_SIZE);
    setup.bind(vm, MAP, target, 0x1_0000, PAGE_SIZE);
    setup.bind(long_running, MAP, object, 0, PAGE_SIZE);
    let (queue, long_running) = (setup.queue(vm), setup.queue(long_running));
    setup.executor.change(object, (0, vec![9; 8]));
    setup.forget_seen();

    setup.bind(vm, MAP, object, 0x2_0000, PAGE_SIZE);
    setup.exec(queue);
    setup.submit(long_running, 1, Some((0x40, 1)));
    let message = "no write, and no watch of the completion of the work";
    assert_eq!(
        setup.seen(),
        [
            RecordedRequest::Call(VM_BIND),
            RecordedRequest::Call(EXEC),
            RecordedRequest::Call(EXEC)
        ],
        "{message}"
    );

    let watch = Watch {
        watch: WatchId(1),
        object: ObjectId::new(object).unwrap(),
        offset: 8,
        value: 1,
        mask: u64::MAX,
        compare: Compare::Equal,
        queue: None,
    };
    let memory = setup.memory.clone();
    setup
        .objects
        .watch(&mut setup.executor, &memory, watch)
        .unwrap();
    assert_eq!(
        setup.seen(),
        [RecordedRequest::Watch(watch)],
        "the watch of the guest alone"
    );

    let events = [SessionEvent::FenceSignalled(point(1)), fired(1, Ok(()))];
    assert_eq!(setup.report(&events), events);
    setup.destroy(long_running);
    let message = "no read-back and no hold";
    assert_eq!(
        setup.seen(),
        [RecordedRequest::Call(EXEC_QUEUE_DESTROY)],
        "{message}"
    );
}

struct MirroredGuestRam;

impl Residency for MirroredGuestRam {
    fn resident(&self, new: New, memory: &GuestMemoryMmap) -> Result<Box<dyn Resident>, Errno> {
        match new {
            New::GuestRam { .. } => Mirrored.resident(new, memory),
            New::Host { .. } => InPlace.resident(new, memory),
        }
    }
}

#[test]
fn work_that_changes_no_synced_object_is_watched_only_while_earlier_work_did_not_come_back() {
    let mut setup = Setup::with_residency(Arc::new(MirroredGuestRam));
    let fence = setup.create_in_vram(1);
    let buffer = setup.create(&[run(RAM, 1)]);
    let vm = setup.long_running_vm();
    setup.bind(vm, MAP, fence, 0x1_0000, PAGE_SIZE);
    let queue = setup.queue(vm);
    setup.forget_seen();

    setup.submit(queue, 1, Some((0x1_0000, 1)));
    let message = "the work changes no synced object";
    assert_eq!(setup.seen(), [RecordedRequest::Call(EXEC)], "{message}");

    setup.bind(vm, MAP, buffer, 0x2_0000, PAGE_SIZE);
    setup.submit(queue, 1, Some((0x1_0000, 2)));
    setup.bind(vm, DRM_XE_VM_BIND_OP_UNMAP, 0, 0x2_0000, PAGE_SIZE);
    setup.submit(queue, 1, Some((0x1_0000, 3)));
    let seen = [
        RecordedRequest::Call(VM_BIND),
        RecordedRequest::Call(EXEC),
        completion(1, fence, 0, 2, queue),
        RecordedRequest::Call(VM_BIND),
        RecordedRequest::Call(EXEC),
        completion(2, fence, 0, 3, queue),
    ];
    let message = "the work of the second exec did not come back yet";
    assert_eq!(setup.seen(), seen, "{message}");

    assert_eq!(setup.report(&[fired(2, Ok(()))]), []);
    let mut seen = setup.seen();
    let message = "the third value overtook the second";
    assert_eq!(
        seen.remove(0),
        RecordedRequest::Cancel(WatchId(1)),
        "{message}"
    );
    assert_eq!(read_changed(seen), BTreeSet::from([buffer]));

    setup.submit(queue, 1, Some((0x1_0000, 4)));
    let message = "the work of every exec came back";
    assert_eq!(setup.seen(), [RecordedRequest::Call(EXEC)], "{message}");
}
