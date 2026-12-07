// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeMap;
use std::fs::File;
use std::thread;

use ftlproxy_log::{
    Event, RangeAfterRefusal, RegionMapFailure, RegionMapOutcome, RegionStep, RegionUnmapOutcome,
    ReleaseAckOutcome,
};
use ftlproxy_wire::{Errno, SessionId, SessionObject};

use crate::fake::{Running, Seen};
use crate::setup::{EXECUTOR, PAGE, Setup, files, never, object, source};
use crate::state::Phase;
use crate::{Reset, SessionIds};

#[test]
fn each_confirmation_of_a_release_is_logged_with_what_it_found() {
    let setup = Setup::new(PAGE.get());
    let [file] = files();
    let ids = SessionIds {
        device: SessionId(1),
        executor: EXECUTOR,
    };
    let session = setup.region.session(0, ids, Box::new(Running(never)));
    let _offset = session
        .map(object(1, 1).object, &source(&file, PAGE.get()))
        .unwrap();
    setup.region.acked(object(1, 1));
    setup.region.acked(object(1, 2));
    setup.region.acked(object(2, 1));
    let acks: Vec<_> = setup
        .events()
        .into_iter()
        .filter_map(|event| match event {
            Event::Region {
                session,
                object,
                step: RegionStep::ReleaseAck(outcome),
            } => Some((session, object, outcome)),
            _ => None,
        })
        .collect();
    let expected = [
        (EXECUTOR.0, 1, ReleaseAckOutcome::NotAsked),
        (EXECUTOR.0, 2, ReleaseAckOutcome::NoMapping),
    ];
    assert_eq!(
        acks, expected,
        "a session that the region does not serve has no id"
    );
}

#[test]
fn a_released_mapping_stays_until_the_guest_acknowledges() {
    let setup = Setup::new(PAGE.get());
    let files: [File; 2] = files();
    let _offset = setup.map(object(1, 1), &files[0], PAGE.get()).unwrap();
    let _seen_before = setup.fake.seen();
    let asked = |object| setup.fake.release(object);
    thread::scope(|scope| {
        let mapping = scope.spawn(|| {
            setup.region.map(
                0,
                EXECUTOR,
                object(1, 2),
                &source(&files[1], PAGE.get()),
                &Running(asked),
            )
        });
        setup.fake.wait_seen(1);
        assert_eq!(setup.fake.seen(), [Seen::Release(object(1, 1))]);
        assert_eq!(
            setup.region.map(
                0,
                EXECUTOR,
                object(1, 1),
                &source(&files[0], PAGE.get()),
                &Running(never)
            ),
            Ok(0)
        );
        setup.region.acked(object(1, 1));
        assert_eq!(mapping.join().unwrap(), Ok(0));
    });
    assert_eq!(
        setup.fake.seen(),
        [Seen::Unmap(0, PAGE.get()), Seen::Map(0, PAGE.get())]
    );
}

#[test]
fn an_object_whose_mapping_the_guest_gave_up_maps_again() {
    let setup = Setup::new(2 * PAGE.get());
    let files: [File; 3] = files();
    let _offset = setup.map(object(1, 1), &files[0], PAGE.get()).unwrap();
    let _offset = setup.map(object(2, 2), &files[1], PAGE.get()).unwrap();
    let _seen_before = setup.fake.seen();
    let asked = |object| setup.fake.release(object);
    thread::scope(|scope| {
        let mapping = scope.spawn(|| {
            setup.region.map(
                0,
                EXECUTOR,
                object(3, 3),
                &source(&files[2], PAGE.get()),
                &Running(asked),
            )
        });
        setup.fake.wait_seen(1);
        setup.region.unmap(0, object(2, 2), &Running(never));
        assert_eq!(mapping.join().unwrap(), Ok(PAGE.get()));
    });
    setup.region.acked(object(1, 1));
    assert_eq!(setup.map(object(1, 1), &files[0], PAGE.get()), Ok(0));
    let order = [
        Seen::Release(object(1, 1)),
        Seen::Unmap(PAGE.get(), PAGE.get()),
        Seen::Map(PAGE.get(), PAGE.get()),
        Seen::Unmap(0, PAGE.get()),
        Seen::Map(0, PAGE.get()),
    ];
    assert_eq!(setup.fake.seen(), order);
}

#[test]
fn an_unmapped_object_frees_its_range() {
    let setup = Setup::new(PAGE.get());
    let files: [File; 2] = files();
    let _offset = setup.map(object(1, 1), &files[0], PAGE.get()).unwrap();
    setup.region.unmap(0, object(1, 1), &Running(never));
    setup.region.unmap(0, object(1, 1), &Running(never));
    assert_eq!(setup.map(object(1, 2), &files[1], PAGE.get()), Ok(0));
    let order = [
        Seen::Map(0, PAGE.get()),
        Seen::Unmap(0, PAGE.get()),
        Seen::Map(0, PAGE.get()),
    ];
    assert_eq!(setup.fake.seen(), order);
}

#[test]
fn a_mapping_that_the_frontend_dropped_at_a_device_reset_is_free_again() {
    assert_dropped_mapping_is_free_again(&Setup::new(PAGE.get()));
}

#[test]
fn a_mapping_that_the_frontend_dropped_from_its_memory_table_at_a_device_reset_is_free_again() {
    let setup = Setup::new(PAGE.get());
    setup.fake.list_mappings_in_memory_table();
    assert_dropped_mapping_is_free_again(&setup);
}

fn assert_dropped_mapping_is_free_again(setup: &Setup) {
    let files: [File; 2] = files();
    let _offset = setup.map(object(1, 1), &files[0], PAGE.get()).unwrap();
    setup.fake.drop_mappings();
    setup.region.reset(1, Reset::DeviceReset);
    let _seen_before = setup.fake.seen();
    assert_eq!(setup.map_in(1, object(2, 2), &files[1], PAGE.get()), Ok(0));
    assert_eq!(
        setup.fake.seen(),
        [Seen::Map(0, PAGE.get())],
        "the unmap failed"
    );
    assert_eq!(setup.failures(), 0);
    assert_eq!(
        refusals(setup),
        [RangeAfterRefusal::DroppedByFrontend],
        "the log shows the failed unmap"
    );
}

#[test]
fn an_unmap_refused_after_a_device_reset_meanwhile_frees_the_range() {
    let setup = &Setup::new(PAGE.get());
    let files: [File; 2] = files();
    refuse_unmap_through_reset(setup, &files[0], Reset::DeviceReset);
    assert_eq!(setup.failures(), 0);
    assert_eq!(refusals(setup), [RangeAfterRefusal::DroppedByFrontend]);
    assert_eq!(setup.region.remove_all(1, &Running(never)), Ok(()));
    assert_eq!(setup.map_in(1, object(1, 2), &files[1], PAGE.get()), Ok(0));
}

#[test]
fn an_unmap_refused_after_a_release_of_the_region_meanwhile_keeps_the_range() {
    let setup = &Setup::new(PAGE.get());
    let files: [File; 1] = files();
    refuse_unmap_through_reset(setup, &files[0], Reset::DeviceRunning);
    assert_eq!(setup.failures(), 1);
    assert_eq!(refusals(setup), [RangeAfterRefusal::StillAllocated]);
    assert_eq!(setup.region.remove_all(1, &Running(never)), Err(Errno::EIO));
    assert_still_mapped(setup, 1, object(1, 1), &files[0]);
}

fn refuse_unmap_through_reset(setup: &Setup, file: &File, reset: Reset) {
    let mapped = object(1, 1);
    let _offset = setup.map(mapped, file, PAGE.get()).unwrap();
    setup.fake.refuse_next(1);
    let answer = setup.fake.hold_next_unmap_answer();
    thread::scope(|scope| {
        let unmap = scope.spawn(|| setup.region.unmap(0, mapped, &Running(never)));
        answer.wait_reached();
        setup.region.reset(1, reset);
        answer.release();
        unmap.join().unwrap();
    });
    assert_eq!(setup.region.state.lock().phase(mapped), None);
}

#[test]
fn removing_all_unmaps_every_abandoned_mapping_without_a_memory_table_update() {
    let setup = Setup::new(2 * PAGE.get());
    let files: [File; 2] = files();
    let _offset = setup.map(object(1, 1), &files[0], PAGE.get()).unwrap();
    let _offset = setup.map(object(1, 2), &files[1], PAGE.get()).unwrap();
    let _seen_before = setup.fake.seen();
    setup.region.reset(1, Reset::DeviceRunning);
    assert_eq!(setup.region.remove_all(1, &Running(never)), Ok(()));
    let mut unmapped: Vec<u64> = setup
        .fake
        .seen()
        .into_iter()
        .map(|seen| match seen {
            Seen::Unmap(offset, len) if len == PAGE.get() => offset,
            other => panic!("{other:?} is no unmap of a page"),
        })
        .collect();
    unmapped.sort_unstable();
    assert_eq!(unmapped, [0, PAGE.get()]);
    assert_eq!(
        setup.region.state.lock().free_ranges(),
        &BTreeMap::from([(0, 2 * PAGE.get())])
    );
}

#[test]
fn an_unmap_that_the_frontend_takes_during_a_reset_goes_once_and_frees_its_range() {
    let setup = &Setup::new(PAGE.get());
    let [file]: [File; 1] = files();
    let mapped = object(1, 1);
    let offset = setup.map(mapped, &file, PAGE.get()).unwrap();
    let _seen_before = setup.fake.seen();
    let answer = setup.fake.hold_next_unmap_answer();
    thread::scope(|scope| {
        let unmap = scope.spawn(|| setup.region.unmap(0, mapped, &Running(never)));
        answer.wait_reached();
        setup.region.reset(1, Reset::DeviceReset);
        answer.release();
        unmap.join().unwrap();
    });
    assert_eq!(setup.region.state.lock().phase(mapped), None);
    assert_eq!(setup.region.remove_all(1, &Running(never)), Ok(()));
    assert_eq!(setup.fake.seen(), [Seen::Unmap(offset, PAGE.get())]);
    assert_eq!(
        setup.region.state.lock().free_ranges(),
        &BTreeMap::from([(0, PAGE.get())])
    );
}

#[test]
fn an_unmap_of_a_mapping_being_sent_waits_until_the_mapping_completes() {
    let setup = &Setup::new(PAGE.get());
    let [file]: [File; 1] = files();
    let mapped = object(1, 1);
    let answer = setup.fake.hold_next_map_answer();
    thread::scope(|scope| {
        let mapping = scope.spawn(|| setup.map(mapped, &file, PAGE.get()));
        setup.fake.wait_seen(1);
        let unmap = scope.spawn(|| setup.region.unmap(0, mapped, &Running(never)));
        setup.region.state.wait_until_waiting(1);
        assert_eq!(
            setup.fake.seen(),
            [Seen::Map(0, PAGE.get())],
            "the unmap waits"
        );
        answer.release();
        assert_eq!(mapping.join().unwrap(), Ok(0));
        unmap.join().unwrap();
    });
    assert_eq!(setup.fake.seen(), [Seen::Unmap(0, PAGE.get())]);
    assert_eq!(setup.region.state.lock().phase(mapped), None);
    assert_eq!(
        setup.region.state.lock().free_ranges(),
        &BTreeMap::from([(0, PAGE.get())])
    );
}

#[test]
fn completing_a_mapping_wakes_the_removal_of_every_mapping_that_waits_for_it() {
    let setup = &Setup::new(PAGE.get());
    let [file]: [File; 1] = files();
    setup.region.reset(1, Reset::DeviceRunning);
    let answer = setup.fake.hold_next_map_answer();
    thread::scope(|scope| {
        let mapping = scope.spawn(|| setup.map_in(1, object(1, 1), &file, PAGE.get()));
        setup.fake.wait_seen(1);
        let removal = scope.spawn(|| setup.region.remove_all(1, &Running(never)));
        setup.region.state.wait_until_waiting(1);
        let phase = setup.region.state.lock().phase(object(1, 1));
        assert_eq!(phase, Some(Phase::Sending), "the removal waits");
        answer.release();
        assert_eq!(mapping.join().unwrap(), Ok(0));
        assert_eq!(
            removal.join().unwrap(),
            Err(Errno::EIO),
            "the new mapping keeps its range"
        );
    });
}

#[test]
fn a_reset_ends_the_removal_of_every_mapping() {
    let setup = &Setup::new(PAGE.get());
    let [file]: [File; 1] = files();
    let _offset = setup.map(object(1, 1), &file, PAGE.get()).unwrap();
    setup.region.reset(1, Reset::DeviceRunning);
    let answer = setup.fake.hold_next_unmap_answer();
    let removed = thread::scope(|scope| {
        let removal = scope.spawn(|| setup.region.remove_all(1, &Running(never)));
        answer.wait_reached();
        setup.region.reset(2, Reset::DeviceReset);
        answer.release();
        removal.join().unwrap()
    });
    assert_eq!(removed, Err(Errno::ECANCELED));
}

#[test]
fn a_release_of_the_region_whose_unmap_the_frontend_refuses_fails_and_keeps_the_range() {
    let setup = Setup::new(PAGE.get());
    let [file]: [File; 1] = files();
    let _offset = setup.map(object(1, 1), &file, PAGE.get()).unwrap();
    setup.region.reset(1, Reset::DeviceRunning);
    setup.fake.refuse_next(1);
    assert_eq!(setup.region.remove_all(1, &Running(never)), Err(Errno::EIO));
    assert_eq!(setup.failures(), 1);
    assert_eq!(refusals(&setup), [RangeAfterRefusal::StillAllocated]);
    assert_eq!(setup.region.remove_all(1, &Running(never)), Err(Errno::EIO));
    assert_still_mapped(&setup, 1, object(1, 1), &file);
}

#[test]
fn a_failed_unmap_leaves_the_range_allocated_and_is_logged() {
    let setup = Setup::new(2 * PAGE.get());
    let files: [File; 2] = files();
    let _offset = setup.map(object(1, 1), &files[0], PAGE.get()).unwrap();
    setup.fake.refuse_next(1);
    setup.region.unmap(0, object(1, 1), &Running(never));
    assert_eq!(setup.failures(), 1);
    assert_eq!(refusals(&setup), [RangeAfterRefusal::StillAllocated]);
    assert_eq!(
        setup.map(object(1, 2), &files[1], PAGE.get()),
        Ok(PAGE.get())
    );
    assert_still_mapped(&setup, 0, object(1, 1), &files[0]);
}

#[test]
fn a_range_kept_after_a_refused_unmap_is_free_again_after_a_device_reset() {
    let setup = Setup::new(PAGE.get());
    let [file]: [File; 1] = files();
    let mapped = object(1, 1);
    let _offset = setup.map(mapped, &file, PAGE.get()).unwrap();
    setup.fake.refuse_next(1);
    setup.region.unmap(0, mapped, &Running(never));
    assert_eq!(refusals(&setup), [RangeAfterRefusal::StillAllocated]);
    assert_still_mapped(&setup, 0, mapped, &file);
    assert_eq!(setup.region.state.lock().free_ranges(), &BTreeMap::new());
    setup.fake.drop_mappings();
    setup.region.reset(1, Reset::DeviceReset);
    assert_eq!(
        setup.region.state.lock().free_ranges(),
        &BTreeMap::from([(0, PAGE.get())])
    );
    assert_eq!(setup.map_in(1, mapped, &file, PAGE.get()), Ok(0));
}

fn refusals(setup: &Setup) -> Vec<RangeAfterRefusal> {
    let refusal = |event: Event| {
        let Event::Region {
            step: RegionStep::Unmap { outcome, .. },
            ..
        } = event
        else {
            return None;
        };
        match outcome {
            RegionUnmapOutcome::Refused { range, .. } => Some(range),
            RegionUnmapOutcome::Removed => None,
        }
    };
    setup.events().into_iter().filter_map(refusal).collect()
}

fn assert_still_mapped(setup: &Setup, generation: u64, mapped: SessionObject, file: &File) {
    let again = setup.map_in(generation, mapped, file, PAGE.get());
    assert_eq!(again, Err(Errno::EIO), "the frontend still maps the bytes");
    let failed = Event::Region {
        session: EXECUTOR.0,
        object: mapped.object.get(),
        step: RegionStep::Map(RegionMapOutcome::Failed {
            errno: Errno::EIO.get(),
            cause: RegionMapFailure::StillMapped,
        }),
    };
    assert_eq!(setup.events().last(), Some(&failed));
}
