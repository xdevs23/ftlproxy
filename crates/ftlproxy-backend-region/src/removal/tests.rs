// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeMap;
use std::fs::File;
use std::thread;

use ftlproxy_log::{Event, RangeAfterRefusal, RegionStep, RegionUnmapOutcome, ReleaseAckOutcome};
use ftlproxy_wire::{Errno, SessionId};

use crate::SessionIds;
use crate::fake::{Running, Seen};
use crate::setup::{EXECUTOR, PAGE, Setup, files, never, object, source};
use crate::state::Phase;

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
fn a_mapping_that_the_frontend_dropped_at_a_reset_is_free_again() {
    let setup = Setup::new(PAGE.get());
    let files: [File; 2] = files();
    let _offset = setup.map(object(1, 1), &files[0], PAGE.get()).unwrap();
    setup.fake.drop_mappings();
    setup.region.reset(1);
    let _seen_before = setup.fake.seen();
    assert_eq!(setup.map_in(1, object(2, 2), &files[1], PAGE.get()), Ok(0));
    assert_eq!(
        setup.fake.seen(),
        [Seen::Map(0, PAGE.get())],
        "the unmap failed"
    );
    assert_eq!(setup.failures(), 0);
    let dropped = |event: &Event| {
        matches!(
            event,
            Event::Region {
                step: RegionStep::Unmap {
                    outcome: RegionUnmapOutcome::Refused {
                        range: RangeAfterRefusal::DroppedByFrontend,
                        ..
                    },
                    ..
                },
                ..
            }
        )
    };
    assert!(
        setup.events().iter().any(dropped),
        "the log shows the failed unmap"
    );
}

#[test]
fn removing_all_unmaps_each_abandoned_mapping_once_the_memory_table_dropped_the_one_before() {
    let setup = &Setup::new(2 * PAGE.get());
    let files: [File; 2] = files();
    let _offset = setup.map(object(1, 1), &files[0], PAGE.get()).unwrap();
    let _offset = setup.map(object(1, 2), &files[1], PAGE.get()).unwrap();
    let _seen_before = setup.fake.seen();
    setup.region.reset(1);
    setup.fake.hold_table();
    let seen = thread::scope(|scope| {
        let removal = scope.spawn(|| setup.region.remove_all(1, &Running(never)));
        setup.fake.wait_seen(1);
        let mut seen = setup.fake.seen();
        assert_eq!(seen.len(), 1, "the memory table still has the first");
        setup.fake.commit();
        assert_eq!(removal.join().unwrap(), Ok(()));
        seen.extend(setup.fake.seen());
        seen
    });
    let mut unmapped: Vec<u64> = seen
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
fn an_unmap_that_the_frontend_took_before_a_reset_goes_once_and_frees_with_the_next_table() {
    let setup = &Setup::new(PAGE.get());
    let [file]: [File; 1] = files();
    let mapped = object(1, 1);
    let offset = setup.map(mapped, &file, PAGE.get()).unwrap();
    let _seen_before = setup.fake.seen();
    setup.fake.hold_table();
    thread::scope(|scope| {
        let unmap = scope.spawn(|| setup.region.unmap(0, mapped, &Running(never)));
        setup.fake.wait_seen(1);
        setup.region.reset(1);
        unmap.join().unwrap();
    });
    assert_eq!(
        setup.region.state.lock().phase(mapped),
        Some(Phase::Unmapped)
    );
    let removed = thread::scope(|scope| {
        let removal = scope.spawn(|| setup.region.remove_all(1, &Running(never)));
        setup.fake.commit();
        removal.join().unwrap()
    });
    assert_eq!(removed, Ok(()));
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
    setup.region.reset(1);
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
    let _seen_before = setup.fake.seen();
    setup.region.reset(1);
    setup.fake.hold_table();
    let removed = thread::scope(|scope| {
        let removal = scope.spawn(|| setup.region.remove_all(1, &Running(never)));
        setup.fake.wait_seen(1);
        setup.region.reset(2);
        removal.join().unwrap()
    });
    assert_eq!(removed, Err(Errno::ECANCELED));
}

#[test]
fn a_removal_of_every_mapping_whose_unmap_the_frontend_fails_fails() {
    let setup = Setup::new(PAGE.get());
    let [file]: [File; 1] = files();
    let _offset = setup.map(object(1, 1), &file, PAGE.get()).unwrap();
    setup.region.reset(1);
    setup.fake.refuse_next(1);
    assert_eq!(setup.region.remove_all(1, &Running(never)), Err(Errno::EIO));
    assert_eq!(setup.failures(), 1);
}

#[test]
fn a_failed_unmap_leaves_the_range_allocated_and_is_logged() {
    let setup = Setup::new(2 * PAGE.get());
    let files: [File; 2] = files();
    let _offset = setup.map(object(1, 1), &files[0], PAGE.get()).unwrap();
    setup.fake.refuse_next(1);
    setup.region.unmap(0, object(1, 1), &Running(never));
    assert_eq!(setup.failures(), 1);
    assert_eq!(
        setup.map(object(1, 2), &files[1], PAGE.get()),
        Ok(PAGE.get())
    );
    let again = setup.map(object(1, 1), &files[0], PAGE.get());
    assert_eq!(again, Err(Errno::EIO), "the frontend still maps the bytes");
}
