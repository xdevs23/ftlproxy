// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeMap;
use std::fs::File;
use std::num::NonZeroU64;
use std::thread;

use ftlproxy_log::{
    Event, RegionMapFailure, RegionMapOutcome, RegionStep, RegionUnmapOutcome, ReleaseAckOutcome,
};
use ftlproxy_wire::Errno;

use crate::Reset;
use crate::fake::{Running, Seen};
use crate::setup::{EXECUTOR, PAGE, Setup, files, never, object, source};
use crate::state::Phase;

const LARGE: NonZeroU64 = NonZeroU64::new(16 * 1024).unwrap();

#[test]
fn a_mapping_completes_once_the_frontend_answers_without_a_memory_table_update() {
    let setup = Setup::new(16 * PAGE.get());
    let [file] = files();
    let answer = setup.fake.hold_next_map_answer();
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
        answer.wait_reached();
        assert_eq!(
            setup.fake.seen(),
            [Seen::Map(0, 2 * PAGE.get())],
            "whole pages"
        );
        let phase = setup.region.state.lock().phase(object(1, 1));
        assert_eq!(phase, Some(Phase::Sending), "the frontend has not answered");
        answer.release();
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
    assert_refused_logged(&setup, 1, 0, PAGE.get());
    assert_eq!(setup.map(object(1, 2), &files[1], PAGE.get()), Ok(0));
    assert_eq!(
        setup.fake.seen(),
        [Seen::Map(0, PAGE.get())],
        "nothing was released"
    );
}

#[test]
fn a_mapping_refused_at_the_frontend_limit_evicts_the_oldest_and_retries() {
    assert_evicts_at_frontend_limit(&Setup::new(16 * PAGE.get()));
}

#[test]
fn a_mapping_refused_at_the_frontend_limit_evicts_when_the_memory_table_lists_mappings() {
    let setup = Setup::new(16 * PAGE.get());
    setup.fake.list_mappings_in_memory_table();
    assert_evicts_at_frontend_limit(&setup);
}

fn assert_evicts_at_frontend_limit(setup: &Setup) {
    setup.fake.limit_mappings(2);
    let files: [File; 3] = files();
    assert_eq!(setup.map(object(1, 1), &files[0], PAGE.get()), Ok(0));
    assert_eq!(
        setup.map(object(1, 2), &files[1], PAGE.get()),
        Ok(PAGE.get())
    );
    let mapped = [Seen::Map(0, PAGE.get()), Seen::Map(PAGE.get(), PAGE.get())];
    assert_eq!(setup.fake.seen(), mapped);
    assert_eq!(setup.map(object(1, 3), &files[2], PAGE.get()), Ok(0));
    let order = [
        Seen::Release(object(1, 1)),
        Seen::Unmap(0, PAGE.get()),
        Seen::Map(0, PAGE.get()),
    ];
    assert_eq!(setup.fake.seen(), order);
    assert_eq!(setup.failures(), 0);
}

#[test]
fn a_mapping_whose_unmap_the_frontend_refused_keeps_its_slot() {
    let setup = Setup::new(16 * PAGE.get());
    setup.fake.limit_mappings(2);
    let files: [File; 3] = files();
    assert_eq!(setup.map(object(1, 1), &files[0], PAGE.get()), Ok(0));
    setup.fake.refuse_next(1);
    setup.region.unmap(0, object(1, 1), &Running(never));
    assert_eq!(
        setup.map(object(1, 2), &files[1], PAGE.get()),
        Ok(PAGE.get())
    );
    assert_eq!(
        setup.fake.seen(),
        [Seen::Map(0, PAGE.get()), Seen::Map(PAGE.get(), PAGE.get())]
    );
    assert_eq!(
        setup.map(object(1, 3), &files[2], PAGE.get()),
        Ok(PAGE.get())
    );
    let order = [
        Seen::Release(object(1, 2)),
        Seen::Unmap(PAGE.get(), PAGE.get()),
        Seen::Map(PAGE.get(), PAGE.get()),
    ];
    assert_eq!(setup.fake.seen(), order);
}

#[test]
fn a_refused_mapping_with_only_retained_mappings_left_fails_and_is_logged() {
    let setup = Setup::new(16 * PAGE.get());
    setup.fake.limit_mappings(1);
    let files: [File; 2] = files();
    assert_eq!(setup.map(object(1, 1), &files[0], PAGE.get()), Ok(0));
    setup.fake.refuse_next(1);
    setup.region.unmap(0, object(1, 1), &Running(never));
    assert_eq!(
        setup.map(object(1, 2), &files[1], PAGE.get()),
        Err(Errno::EIO)
    );
    assert_refused_logged(&setup, 2, PAGE.get(), PAGE.get());
}

#[test]
fn a_refused_mapping_evicts_the_next_mapping_when_the_oldest_unmap_is_refused() {
    let setup = Setup::new(16 * PAGE.get());
    setup.fake.limit_mappings(2);
    let files: [File; 3] = files();
    assert_eq!(setup.map(object(1, 1), &files[0], PAGE.get()), Ok(0));
    assert_eq!(
        setup.map(object(1, 2), &files[1], PAGE.get()),
        Ok(PAGE.get())
    );
    assert_eq!(
        setup.fake.seen(),
        [Seen::Map(0, PAGE.get()), Seen::Map(PAGE.get(), PAGE.get())]
    );
    setup.fake.refuse_next(2);
    assert_eq!(
        setup.map(object(1, 3), &files[2], PAGE.get()),
        Ok(PAGE.get())
    );
    let order = [
        Seen::Release(object(1, 1)),
        Seen::Release(object(1, 2)),
        Seen::Unmap(PAGE.get(), PAGE.get()),
        Seen::Map(PAGE.get(), PAGE.get()),
    ];
    assert_eq!(setup.fake.seen(), order);
    assert_eq!(setup.failures(), 1);
}

#[test]
fn a_permanently_refusing_frontend_evicts_one_mapping_and_fails() {
    let setup = Setup::new(16 * PAGE.get());
    let files: [File; 4] = files();
    assert_eq!(setup.map(object(1, 1), &files[0], PAGE.get()), Ok(0));
    assert_eq!(
        setup.map(object(1, 2), &files[1], PAGE.get()),
        Ok(PAGE.get())
    );
    assert_eq!(
        setup.map(object(1, 3), &files[2], PAGE.get()),
        Ok(2 * PAGE.get())
    );
    assert_eq!(
        setup.fake.seen(),
        [
            Seen::Map(0, PAGE.get()),
            Seen::Map(PAGE.get(), PAGE.get()),
            Seen::Map(2 * PAGE.get(), PAGE.get()),
        ]
    );
    setup.fake.limit_mappings(0);
    assert_eq!(
        setup.map(object(1, 4), &files[3], PAGE.get()),
        Err(Errno::EIO)
    );
    assert_eq!(
        setup.fake.seen(),
        [Seen::Release(object(1, 1)), Seen::Unmap(0, PAGE.get())]
    );
    assert_eq!(
        setup.region.state.lock().free_ranges(),
        &BTreeMap::from([(0, PAGE.get()), (3 * PAGE.get(), 13 * PAGE.get())])
    );
    assert_eq!(setup.failures(), 1);
    assert_refused_logged(&setup, 4, 0, PAGE.get());
    assert_eq!(
        setup.map(object(1, 2), &files[1], PAGE.get()),
        Ok(PAGE.get())
    );
    assert_eq!(
        setup.map(object(1, 3), &files[2], PAGE.get()),
        Ok(2 * PAGE.get())
    );
    assert_eq!(setup.fake.seen(), []);
}

#[test]
fn a_refused_mapping_retries_without_eviction_after_a_concurrent_unmap() {
    let setup = &Setup::new(16 * PAGE.get());
    setup.fake.limit_mappings(2);
    let files: [File; 3] = files();
    assert_eq!(setup.map(object(1, 1), &files[0], PAGE.get()), Ok(0));
    assert_eq!(
        setup.map(object(1, 2), &files[1], PAGE.get()),
        Ok(PAGE.get())
    );
    assert_eq!(
        setup.fake.seen(),
        [Seen::Map(0, PAGE.get()), Seen::Map(PAGE.get(), PAGE.get())]
    );
    let answer = setup.fake.hold_next_map_answer();
    thread::scope(|scope| {
        let mapping = scope.spawn(|| {
            setup.region.map(
                0,
                EXECUTOR,
                object(1, 3),
                &source(&files[2], PAGE.get()),
                &Running(never),
            )
        });
        answer.wait_reached();
        setup.region.unmap(0, object(1, 1), &Running(never));
        answer.release();
        assert_eq!(mapping.join().unwrap(), Ok(0));
    });
    assert_eq!(
        setup.fake.seen(),
        [Seen::Unmap(0, PAGE.get()), Seen::Map(0, PAGE.get())]
    );
    assert_eq!(
        setup.map(object(1, 2), &files[1], PAGE.get()),
        Ok(PAGE.get())
    );
    assert_eq!(setup.fake.seen(), []);
    assert_eq!(setup.failures(), 0);
}

#[test]
fn two_mappings_refused_concurrently_at_the_frontend_limit_both_succeed() {
    let setup = &Setup::new(16 * PAGE.get());
    setup.fake.limit_mappings(2);
    let files: [File; 4] = files();
    assert_eq!(setup.map(object(1, 1), &files[0], PAGE.get()), Ok(0));
    assert_eq!(
        setup.map(object(1, 2), &files[1], PAGE.get()),
        Ok(PAGE.get())
    );
    assert_eq!(
        setup.fake.seen(),
        [Seen::Map(0, PAGE.get()), Seen::Map(PAGE.get(), PAGE.get())]
    );
    let first_answer = setup.fake.hold_next_map_answer();
    thread::scope(|scope| {
        let first = scope.spawn(|| setup.map(object(1, 3), &files[2], PAGE.get()));
        first_answer.wait_reached();
        let second_answer = setup.fake.hold_next_map_answer();
        let second = scope.spawn(|| setup.map(object(1, 4), &files[3], PAGE.get()));
        second_answer.wait_reached();
        first_answer.release();
        setup.region.state.wait_until_waiting(1);
        second_answer.release();
        assert_eq!(first.join().unwrap(), Ok(0));
        assert_eq!(second.join().unwrap(), Ok(PAGE.get()));
    });
    let order = [
        Seen::Release(object(1, 1)),
        Seen::Unmap(0, PAGE.get()),
        Seen::Map(0, PAGE.get()),
        Seen::Release(object(1, 2)),
        Seen::Unmap(PAGE.get(), PAGE.get()),
        Seen::Map(PAGE.get(), PAGE.get()),
    ];
    assert_eq!(setup.fake.seen(), order);
    assert_eq!(setup.failures(), 0);
}

#[test]
fn a_reset_before_a_refused_mapping_finishes_cancels_it_and_the_next_generation_maps() {
    let setup = &Setup::new(16 * PAGE.get());
    setup.fake.limit_mappings(1);
    let files: [File; 3] = files();
    assert_eq!(setup.map(object(1, 1), &files[0], PAGE.get()), Ok(0));
    assert_eq!(setup.fake.seen(), [Seen::Map(0, PAGE.get())]);
    let answer = setup.fake.hold_next_map_answer();
    thread::scope(|scope| {
        let mapping = scope.spawn(|| {
            setup.region.map(
                0,
                EXECUTOR,
                object(1, 2),
                &source(&files[1], PAGE.get()),
                &Running(never),
            )
        });
        answer.wait_reached();
        setup.region.reset(1, Reset::DeviceRunning);
        answer.release();
        assert_eq!(mapping.join().unwrap(), Err(Errno::ECANCELED));
    });
    assert_eq!(setup.map_in(1, object(2, 1), &files[2], PAGE.get()), Ok(0));
    assert_eq!(
        setup.fake.seen(),
        [Seen::Unmap(0, PAGE.get()), Seen::Map(0, PAGE.get())]
    );
}

#[test]
fn a_refused_mapping_waits_for_the_released_mapping_to_be_acknowledged_before_retrying() {
    let setup = Setup::new(16 * PAGE.get());
    setup.fake.limit_mappings(1);
    let files: [File; 2] = files();
    assert_eq!(setup.map(object(1, 1), &files[0], PAGE.get()), Ok(0));
    assert_eq!(setup.fake.seen(), [Seen::Map(0, PAGE.get())]);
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
        setup.region.state.wait_until_waiting(1);
        setup.region.acked(object(1, 1));
        assert_eq!(mapping.join().unwrap(), Ok(0));
    });
    assert_eq!(
        setup.fake.seen(),
        [Seen::Unmap(0, PAGE.get()), Seen::Map(0, PAGE.get())]
    );
}

fn assert_refused_logged(setup: &Setup, object: u32, offset: u64, len: u64) {
    assert!(
        matches!(
            setup.events().last(),
            Some(Event::Region {
                session,
                object: logged,
                step: RegionStep::Map(RegionMapOutcome::Failed {
                    errno,
                    cause: RegionMapFailure::Refused {
                        offset: logged_offset,
                        len: logged_len,
                        ..
                    },
                }),
            }) if *session == EXECUTOR.0
                && *logged == object
                && *errno == Errno::EIO.get()
                && *logged_offset == offset
                && *logged_len == len
        ),
        "events: {:?}",
        setup.events()
    );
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
fn a_map_without_a_free_range_is_logged_with_that_cause() {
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
fn a_map_of_another_session_completes_while_the_frontend_holds_the_answer_to_one() {
    let setup = &Setup::new(2 * PAGE.get());
    let files: [File; 2] = files();
    let answer = setup.fake.hold_next_map_answer();
    thread::scope(|scope| {
        let held = scope.spawn(|| setup.map(object(1, 1), &files[0], PAGE.get()));
        answer.wait_reached();
        assert_eq!(
            setup.map(object(2, 2), &files[1], PAGE.get()),
            Ok(PAGE.get())
        );
        answer.release();
        assert_eq!(held.join().unwrap(), Ok(0));
    });
}

#[test]
fn a_reset_while_the_frontend_maps_cancels_the_mapping_and_leaves_it_to_the_next_mapping() {
    let setup = Setup::new(PAGE.get());
    let files: [File; 2] = files();
    let answer = setup.fake.hold_next_map_answer();
    thread::scope(|scope| {
        let mapping = scope.spawn(|| setup.map(object(1, 1), &files[0], PAGE.get()));
        answer.wait_reached();
        setup.region.reset(1, Reset::DeviceReset);
        answer.release();
        assert_eq!(mapping.join().unwrap(), Err(Errno::ECANCELED));
    });
    assert_eq!(
        setup.region.state.lock().free_ranges(),
        &BTreeMap::new(),
        "the frontend still maps the range"
    );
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
fn a_mapping_answered_after_resets_is_abandoned_as_dropped_once_one_reset_the_device() {
    let abandoned = |resets: &[Reset]| {
        let setup = Setup::new(PAGE.get());
        let [file]: [File; 1] = files();
        let answer = setup.fake.hold_next_map_answer();
        thread::scope(|scope| {
            let mapping = scope.spawn(|| setup.map(object(1, 1), &file, PAGE.get()));
            answer.wait_reached();
            for (generation, &reset) in (1..).zip(resets) {
                setup.region.reset(generation, reset);
            }
            answer.release();
            assert_eq!(mapping.join().unwrap(), Err(Errno::ECANCELED));
        });
        setup.region.state.lock().phase(object(1, 1))
    };
    let dropped = Some(Phase::Abandoned(Reset::DeviceReset));
    let kept = Some(Phase::Abandoned(Reset::DeviceRunning));
    assert_eq!(abandoned(&[Reset::DeviceReset]), dropped);
    assert_eq!(abandoned(&[Reset::DeviceRunning]), kept);
    assert_eq!(
        abandoned(&[Reset::DeviceReset, Reset::DeviceRunning]),
        dropped
    );
    assert_eq!(
        abandoned(&[Reset::DeviceRunning, Reset::DeviceReset]),
        dropped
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

#[test]
fn huge_mapping_aligns_to_huge_page_and_small_mappings_fill_prefix_gap() {
    let huge = LARGE.get();
    let setup = Setup::with_huge_page(3 * huge, PAGE, Some(LARGE));
    let files: [File; 4] = files();
    assert_eq!(setup.map(object(1, 1), &files[0], PAGE.get()), Ok(0));
    assert_eq!(setup.map(object(1, 2), &files[1], huge), Ok(huge));
    assert_eq!(
        setup.map(object(1, 3), &files[2], PAGE.get()),
        Ok(PAGE.get())
    );
    assert_eq!(
        setup.map(object(1, 4), &files[3], 2 * PAGE.get()),
        Ok(2 * PAGE.get())
    );
    let mapped = [
        Seen::Map(0, PAGE.get()),
        Seen::Map(huge, huge),
        Seen::Map(PAGE.get(), PAGE.get()),
        Seen::Map(2 * PAGE.get(), 2 * PAGE.get()),
    ];
    assert_eq!(setup.fake.seen(), mapped);
}

#[test]
fn huge_mapping_falls_back_to_page_aligned_gap_without_evicting() {
    let huge = LARGE.get();
    let setup = Setup::with_huge_page(huge + 2 * PAGE.get(), PAGE, Some(LARGE));
    let files: [File; 2] = files();
    assert_eq!(setup.map(object(1, 1), &files[0], PAGE.get()), Ok(0));
    assert_eq!(setup.map(object(1, 2), &files[1], huge), Ok(PAGE.get()));
    let mapped = [Seen::Map(0, PAGE.get()), Seen::Map(PAGE.get(), huge)];
    assert_eq!(setup.fake.seen(), mapped);
}

#[test]
fn invalid_huge_page_sizes_are_ignored() {
    let non_power_of_two = NonZeroU64::new(3 * PAGE.get()).unwrap();
    let setup = Setup::with_huge_page(8 * PAGE.get(), PAGE, Some(non_power_of_two));
    let [first, second]: [File; 2] = files();
    assert_eq!(setup.map(object(1, 1), &first, PAGE.get()), Ok(0));
    assert_eq!(
        setup.map(object(1, 2), &second, non_power_of_two.get()),
        Ok(PAGE.get())
    );

    let odd_page = NonZeroU64::new(3).unwrap();
    let non_multiple = NonZeroU64::new(4).unwrap();
    let setup = Setup::with_huge_page(32, odd_page, Some(non_multiple));
    let [third, fourth]: [File; 2] = files();
    assert_eq!(setup.map(object(1, 1), &third, odd_page.get()), Ok(0));
    assert_eq!(
        setup.map(object(1, 2), &fourth, 2 * odd_page.get()),
        Ok(odd_page.get())
    );
}

mod files;
