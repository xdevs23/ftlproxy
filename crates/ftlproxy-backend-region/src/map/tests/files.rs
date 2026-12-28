// SPDX-License-Identifier: GPL-3.0-only

use std::fs::File;

use ftlproxy_log::{Event, RegionMapOutcome, RegionStep, RegionUnmapOutcome};
use ftlproxy_wire::{Errno, SessionId};

use crate::fake::{Running, Seen};
use crate::setup::{EXECUTOR, PAGE, Setup, files, never, object, source};
use crate::{SessionIds, SessionRegion};

fn session(setup: &Setup, device: u32) -> SessionRegion {
    let ids = SessionIds {
        device: SessionId(device),
        executor: EXECUTOR,
    };
    setup.region.session(0, ids, Box::new(Running(never)))
}

fn map_file(session: &SessionRegion, file: &File, len: u64) -> Result<u64, Errno> {
    session.map_file(&source(file, len), true)
}

#[test]
fn the_files_of_two_sessions_on_one_host_file_map_side_by_side() {
    let setup = Setup::new(4 * PAGE.get());
    let [file] = files();
    assert_eq!(map_file(&session(&setup, 1), &file, PAGE.get()), Ok(0));
    assert_eq!(
        map_file(&session(&setup, 2), &file, PAGE.get()),
        Ok(PAGE.get())
    );
    let mapped = [Seen::Map(0, PAGE.get()), Seen::Map(PAGE.get(), PAGE.get())];
    assert_eq!(setup.fake.seen(), mapped);
}

#[test]
fn a_mapping_without_room_releases_objects_and_never_a_file() {
    let setup = Setup::new(2 * PAGE.get());
    let files: [File; 3] = files();
    assert_eq!(map_file(&session(&setup, 1), &files[0], PAGE.get()), Ok(0));
    assert_eq!(
        setup.map(object(2, 1), &files[1], PAGE.get()),
        Ok(PAGE.get())
    );
    let mapped = [Seen::Map(0, PAGE.get()), Seen::Map(PAGE.get(), PAGE.get())];
    assert_eq!(setup.fake.seen(), mapped);
    assert_eq!(
        setup.map(object(2, 2), &files[2], PAGE.get()),
        Ok(PAGE.get())
    );
    let order = [
        Seen::Release(object(2, 1)),
        Seen::Unmap(PAGE.get(), PAGE.get()),
        Seen::Map(PAGE.get(), PAGE.get()),
    ];
    assert_eq!(setup.fake.seen(), order);
}

#[test]
fn a_region_full_of_files_has_no_room() {
    let setup = Setup::new(PAGE.get());
    let files: [File; 2] = files();
    assert_eq!(map_file(&session(&setup, 1), &files[0], PAGE.get()), Ok(0));
    assert_eq!(setup.fake.seen(), [Seen::Map(0, PAGE.get())]);
    assert_eq!(
        setup.map(object(2, 1), &files[1], PAGE.get()),
        Err(Errno::ENOMEM)
    );
    assert_eq!(setup.fake.seen(), []);
}

#[test]
fn a_file_mapped_again_keeps_its_mapping_unless_the_length_differs() {
    let setup = Setup::new(4 * PAGE.get());
    let [file] = files();
    let session = session(&setup, 1);
    assert_eq!(session.kept_file(PAGE.get()), Ok(None));
    assert_eq!(map_file(&session, &file, PAGE.get()), Ok(0));
    assert_eq!(setup.fake.seen(), [Seen::Map(0, PAGE.get())]);
    assert_eq!(map_file(&session, &file, PAGE.get()), Ok(0));
    assert_eq!(map_file(&session, &file, 2 * PAGE.get()), Err(Errno::EBUSY));
    assert_eq!(setup.fake.seen(), []);
}

#[test]
fn a_kept_file_tells_its_offset_and_writability_without_a_new_mapping() {
    let setup = Setup::new(4 * PAGE.get());
    let files: [File; 2] = files();
    let (writable, read_only) = (session(&setup, 1), session(&setup, 2));
    assert_eq!(
        writable.map_file(&source(&files[0], PAGE.get()), true),
        Ok(0)
    );
    assert_eq!(
        read_only.map_file(&source(&files[1], PAGE.get()), false),
        Ok(PAGE.get())
    );
    assert_eq!(setup.fake.seen().len(), 2);
    assert_eq!(writable.kept_file(PAGE.get() - 1), Ok(Some((0, true))));
    assert_eq!(
        read_only.kept_file(PAGE.get()),
        Ok(Some((PAGE.get(), false)))
    );
    assert_eq!(read_only.kept_file(2 * PAGE.get()), Err(Errno::EBUSY));
    assert_eq!(setup.fake.seen(), []);
}

#[test]
fn an_unmapped_file_frees_its_range_and_is_logged_as_the_file_of_its_session() {
    let setup = Setup::new(PAGE.get());
    let files: [File; 2] = files();
    let first = session(&setup, 1);
    assert_eq!(map_file(&first, &files[0], PAGE.get()), Ok(0));
    first.unmap_file();
    assert_eq!(first.kept_file(PAGE.get()), Ok(None));
    assert_eq!(map_file(&session(&setup, 2), &files[1], PAGE.get()), Ok(0));
    let file_step = |step| Event::FileRegion {
        session: EXECUTOR.0,
        step,
    };
    let added = RegionMapOutcome::Added {
        offset: 0,
        len: PAGE.get(),
    };
    let removed = RegionStep::Unmap {
        offset: 0,
        len: PAGE.get(),
        outcome: RegionUnmapOutcome::Removed,
    };
    assert_eq!(
        setup.events(),
        [
            file_step(RegionStep::Map(added.clone())),
            file_step(removed),
            file_step(RegionStep::Map(added)),
        ]
    );
}

#[test]
fn a_file_maps_for_writes_only_as_its_host_file_allows() {
    let setup = Setup::new(2 * PAGE.get());
    let files: [File; 2] = files();
    let (writable, read_only) = (session(&setup, 1), session(&setup, 2));
    let source = |file| source(file, PAGE.get());
    assert_eq!(writable.map_file(&source(&files[0]), true), Ok(0));
    assert_eq!(
        read_only.map_file(&source(&files[1]), false),
        Ok(PAGE.get())
    );
    assert!(setup.fake.mapped_writable(0));
    assert!(!setup.fake.mapped_writable(PAGE.get()));
}

#[test]
fn a_file_length_whose_rounding_overflows_fails_with_enomem() {
    let setup = Setup::new(PAGE.get());
    let [file] = files();
    let session = session(&setup, 1);
    assert_eq!(session.kept_file(u64::MAX), Err(Errno::ENOMEM));
    assert_eq!(map_file(&session, &file, u64::MAX), Err(Errno::ENOMEM));
    assert_eq!(setup.fake.seen(), []);
}
