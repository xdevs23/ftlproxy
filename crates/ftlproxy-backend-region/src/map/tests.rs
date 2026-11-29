// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeMap;
use std::fs::File;
use std::num::NonZeroU64;
use std::thread;

use ftlproxy_log::{
    Event, RegionMapFailure, RegionMapOutcome, RegionStep, RegionUnmapOutcome, ReleaseAckOutcome,
};
use ftlproxy_wire::Errno;

use super::SLOTS;
use crate::fake::{Running, Seen};
use crate::setup::{EXECUTOR, PAGE, Setup, files, never, object, source};
use crate::state::Phase;

const LARGE: NonZeroU64 = NonZeroU64::new(16 * 1024).unwrap();

#[test]
fn a_mapping_completes_once_the_memory_table_has_its_source() {
    let setup = Setup::new(16 * PAGE.get());
    setup.fake.hold_table();
    let [file] = files();
    thread::scope(|scope| {
        let mapping = scope.spawn(|| {
            setup.region.map(
                0,
                EXECUTOR,
                object(1, 1),
                &source(&file, PAGE.get() + 1),
                &Running(never),
            )
        });
        setup.fake.wait_seen(1);
        assert_eq!(
            setup.fake.seen(),
            [Seen::Map(0, 2 * PAGE.get())],
            "whole pages"
        );
        let phase = setup.region.state.lock().phase(object(1, 1));
        assert_eq!(phase, Some(Phase::Sending), "the table has no update yet");
        setup.fake.commit();
        assert_eq!(mapping.join().unwrap(), Ok(0));
    });
    let again = setup.region.map(
        0,
        EXECUTOR,
        object(1, 1),
        &source(&file, PAGE.get() + 1),
        &Running(never),
    );
    assert_eq!(again, Ok(0), "an object gets its mapping again");
    assert_eq!(setup.fake.seen(), []);
}

#[test]
fn a_mapping_takes_whole_pages_of_a_host_with_larger_pages() {
    let large = LARGE.get();
    let setup = Setup::with_page(2 * large, LARGE);
    let [first, second] = files();
    assert_eq!(setup.map(object(1, 1), &first, PAGE.get() + 1), Ok(0));
    assert_eq!(setup.map(object(1, 2), &second, 1), Ok(large));
    let mapped = [Seen::Map(0, large), Seen::Map(large, large)];
    assert_eq!(setup.fake.seen(), mapped);
}

#[test]
fn a_mapping_without_room_releases_the_oldest_first() {
    let setup = Setup::new(2 * PAGE.get());
    let files: [File; 3] = files();
    assert_eq!(setup.map(object(1, 1), &files[0], PAGE.get()), Ok(0));
    assert_eq!(
        setup.map(object(1, 2), &files[1], PAGE.get()),
        Ok(PAGE.get())
    );
    let _seen_before = setup.fake.seen();
    assert_eq!(setup.map(object(1, 3), &files[2], PAGE.get()), Ok(0));
    let order = [
        Seen::Release(object(1, 1)),
        Seen::Unmap(0, PAGE.get()),
        Seen::Map(0, PAGE.get()),
    ];
    assert_eq!(setup.fake.seen(), order);
}

#[test]
fn a_refused_mapping_fails_frees_its_range_and_is_logged() {
    let setup = Setup::new(PAGE.get());
    let files: [File; 2] = files();
    setup.fake.refuse_next(1);
    assert_eq!(
        setup.map(object(1, 1), &files[0], PAGE.get()),
        Err(Errno::EIO)
    );
    assert_eq!(setup.failures(), 1);
    assert_eq!(setup.map(object(1, 2), &files[1], PAGE.get()), Ok(0));
    assert_eq!(
        setup.fake.seen(),
        [Seen::Map(0, PAGE.get())],
        "nothing was released"
    );
}

#[test]
fn a_mapping_needs_a_free_memory_slot() {
    assert_mappings_fill_slots(&Setup::new(16 * PAGE.get()), SLOTS);
}

#[test]
fn a_mapping_needs_a_region_that_the_kernel_vhost_devices_accept() {
    let setup = Setup::new(16 * PAGE.get());
    setup.kernel_vhost.load(3);
    assert_mappings_fill_slots(&setup, 3);
}

#[test]
fn kernel_vhost_devices_with_more_regions_leave_the_slots_of_the_backend() {
    let setup = Setup::new(16 * PAGE.get());
    setup.kernel_vhost.load(u16::try_from(SLOTS).unwrap() + 1);
    assert_mappings_fill_slots(&setup, SLOTS);
}

#[test]
fn an_unknown_kernel_vhost_limit_fails_the_mapping_and_is_logged() {
    let setup = Setup::new(16 * PAGE.get());
    let [file] = files();
    setup.kernel_vhost.fail_next_read();
    assert_eq!(setup.map(object(1, 1), &file, PAGE.get()), Err(Errno::EIO));
    assert_eq!(setup.failures(), 1);
    assert_eq!(setup.fake.seen(), [], "nothing was mapped");
    assert_eq!(setup.map(object(1, 1), &file, PAGE.get()), Ok(0));
}

fn assert_mappings_fill_slots(setup: &Setup, slots: usize) {
    let files: [File; 3] = files();
    setup.fake.add_ram(slots as u64 - 2);
    assert_eq!(setup.map(object(1, 1), &files[0], PAGE.get()), Ok(0));
    assert_eq!(
        setup.map(object(1, 2), &files[1], PAGE.get()),
        Ok(PAGE.get())
    );
    let mapped = [Seen::Map(0, PAGE.get()), Seen::Map(PAGE.get(), PAGE.get())];
    assert_eq!(setup.fake.seen(), mapped, "the last slot is free");
    assert_eq!(setup.map(object(1, 3), &files[2], PAGE.get()), Ok(0));
    let order = [
        Seen::Release(object(1, 1)),
        Seen::Unmap(0, PAGE.get()),
        Seen::Map(0, PAGE.get()),
    ];
    assert_eq!(setup.fake.seen(), order);
}

#[test]
fn the_log_shows_each_map_release_and_unmap_under_the_id_of_the_executor() {
    let setup = Setup::new(PAGE.get());
    let files: [File; 2] = files();
    let _offset = setup.map(object(1, 1), &files[0], PAGE.get()).unwrap();
    let _offset = setup.map(object(1, 1), &files[0], PAGE.get()).unwrap();
    let _offset = setup.map(object(1, 2), &files[1], PAGE.get()).unwrap();
    let region = |object, step| Event::Region {
        session: EXECUTOR.0,
        object,
        step,
    };
    let added = RegionStep::Map(RegionMapOutcome::Added {
        offset: 0,
        len: PAGE.get(),
    });
    let logged = [
        region(1, added.clone()),
        region(1, RegionStep::Map(RegionMapOutcome::Kept { offset: 0 })),
        region(1, RegionStep::Release),
        region(1, RegionStep::ReleaseAck(ReleaseAckOutcome::Abandoned)),
        region(
            1,
            RegionStep::Unmap {
                offset: 0,
                len: PAGE.get(),
                outcome: RegionUnmapOutcome::Removed,
            },
        ),
        region(2, added),
    ];
    assert_eq!(setup.events(), logged);
}

#[test]
fn a_map_without_a_free_slot_or_a_mapping_to_release_is_logged_with_its_cause() {
    let setup = Setup::new(16 * PAGE.get());
    setup.kernel_vhost.load(1);
    setup.fake.add_ram(1);
    let [file] = files();
    assert_eq!(
        setup.map(object(1, 1), &file, PAGE.get()),
        Err(Errno::ENOMEM)
    );
    let failed = Event::Region {
        session: EXECUTOR.0,
        object: 1,
        step: RegionStep::Map(RegionMapOutcome::Failed {
            errno: Errno::ENOMEM.get(),
            cause: RegionMapFailure::NoSlot { used: 1, slots: 1 },
        }),
    };
    assert_eq!(setup.events(), [failed]);
}

#[test]
fn a_map_that_finds_slots_but_no_free_range_is_logged_with_that_cause() {
    let setup = Setup::new(PAGE.get());
    let files: [File; 2] = files();
    let _offset = setup.map(object(1, 1), &files[0], PAGE.get()).unwrap();
    setup.fake.refuse_next(1);
    setup.region.unmap(0, object(1, 1), &Running(never));
    assert_eq!(
        setup.map(object(1, 2), &files[1], PAGE.get()),
        Err(Errno::ENOMEM)
    );
    let failed = Event::Region {
        session: EXECUTOR.0,
        object: 2,
        step: RegionStep::Map(RegionMapOutcome::Failed {
            errno: Errno::ENOMEM.get(),
            cause: RegionMapFailure::NoFreeRange { len: PAGE.get() },
        }),
    };
    assert_eq!(setup.events().last(), Some(&failed));
}

#[test]
fn a_mapping_that_fits_nowhere_fails() {
    let setup = Setup::new(PAGE.get());
    let [file] = files();
    assert_eq!(
        setup.map(object(1, 1), &file, 2 * PAGE.get()),
        Err(Errno::ENOMEM)
    );
}

#[test]
fn maps_of_two_sessions_complete_together() {
    let setup = &Setup::new(2 * PAGE.get());
    setup.fake.hold_table();
    let files: [File; 2] = files();
    thread::scope(|scope| {
        let mappings = [(1, &files[0]), (2, &files[1])].map(|(id, file)| {
            scope.spawn(move || {
                setup.region.map(
                    0,
                    EXECUTOR,
                    object(id, id),
                    &source(file, PAGE.get()),
                    &Running(never),
                )
            })
        });
        setup.fake.wait_seen(2);
        setup.fake.commit();
        let mut offsets = mappings.map(|mapping| mapping.join().unwrap().unwrap());
        offsets.sort_unstable();
        assert_eq!(offsets, [0, PAGE.get()]);
    });
}

#[test]
fn a_reset_ends_the_wait_for_a_mapping_and_leaves_it_to_the_next_mapping() {
    let setup = Setup::new(PAGE.get());
    setup.fake.hold_table();
    let files: [File; 2] = files();
    thread::scope(|scope| {
        let mapping = scope.spawn(|| setup.map(object(1, 1), &files[0], PAGE.get()));
        setup.fake.wait_seen(1);
        setup.region.reset(1);
        assert_eq!(mapping.join().unwrap(), Err(Errno::ECANCELED));
    });
    assert_eq!(
        setup.region.state.lock().free_ranges(),
        &BTreeMap::new(),
        "the frontend still maps the range"
    );
    setup.fake.commit();
    let _seen_before = setup.fake.seen();
    assert_eq!(
        setup.map(object(1, 1), &files[0], PAGE.get()),
        Err(Errno::ECANCELED),
        "old"
    );
    assert_eq!(setup.map_in(1, object(2, 2), &files[1], PAGE.get()), Ok(0));
    assert_eq!(
        setup.fake.seen(),
        [Seen::Unmap(0, PAGE.get()), Seen::Map(0, PAGE.get())]
    );
}

#[test]
fn completing_a_mapping_wakes_a_map_of_its_object_that_waits_for_it() {
    let setup = &Setup::new(PAGE.get());
    let [file]: [File; 1] = files();
    let answer = setup.fake.hold_next_map_answer();
    thread::scope(|scope| {
        let sending = scope.spawn(|| setup.map(object(1, 1), &file, PAGE.get()));
        setup.fake.wait_seen(1);
        let waiting = scope.spawn(|| setup.map(object(1, 1), &file, PAGE.get()));
        setup.region.state.wait_until_waiting(1);
        let phase = setup.region.state.lock().phase(object(1, 1));
        assert_eq!(phase, Some(Phase::Sending), "the map waits for the mapping");
        answer.release();
        assert_eq!(sending.join().unwrap(), Ok(0));
        assert_eq!(waiting.join().unwrap(), Ok(0));
    });
    assert_eq!(setup.fake.seen(), [Seen::Map(0, PAGE.get())]);
}

#[test]
fn completing_a_mapping_wakes_a_map_that_waits_for_room() {
    let setup = &Setup::new(PAGE.get());
    let files: [File; 2] = files();
    let answer = setup.fake.hold_next_map_answer();
    thread::scope(|scope| {
        let sending = scope.spawn(|| setup.map(object(1, 1), &files[0], PAGE.get()));
        setup.fake.wait_seen(1);
        let waiting = scope.spawn(|| setup.map(object(1, 2), &files[1], PAGE.get()));
        setup.region.state.wait_until_waiting(1);
        let phase = setup.region.state.lock().phase(object(1, 1));
        assert_eq!(phase, Some(Phase::Sending), "the map waits for room");
        answer.release();
        assert_eq!(sending.join().unwrap(), Ok(0));
        assert_eq!(waiting.join().unwrap(), Ok(0));
    });
    let made_room = [
        Seen::Map(0, PAGE.get()),
        Seen::Release(object(1, 1)),
        Seen::Unmap(0, PAGE.get()),
        Seen::Map(0, PAGE.get()),
    ];
    assert_eq!(setup.fake.seen(), made_room);
}
