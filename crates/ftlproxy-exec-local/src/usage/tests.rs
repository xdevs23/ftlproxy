// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_core::EngineClass;
use ftlproxy_log::{CountedClass, FdinfoStep};

use super::*;

fn counted_engine(name: &str) -> CountedEngine {
    let class = match name {
        "render" => EngineClass::Render,
        "copy" => EngineClass::Copy,
        _ => return CountedEngine::Unknown(name.to_owned()),
    };
    CountedEngine::Class(CountedClass::try_from(class).unwrap())
}

fn cycles(name: &str, value: BusyValue) -> BusyCounter {
    BusyCounter {
        engine: counted_engine(name),
        unit: BusyUnit::Cycles,
        value,
    }
}

fn nanoseconds(name: &str, value: BusyValue) -> BusyCounter {
    BusyCounter {
        engine: counted_engine(name),
        unit: BusyUnit::Nanoseconds,
        value,
    }
}

#[test]
fn the_busy_cycles_of_each_engine_come_from_its_cycles_key_alone() {
    let fdinfo = b"pos:\t0\nflags:\t0100002\ndrm-client-name:\t\xff\n\
        drm-total-gtt:\t192 KiB\ndrm-cycles-render:\t28257900\n\
        drm-total-cycles-render:\t7655183225\ndrm-cycles-copy: 4100\n\
        drm-engine-capacity-copy:\t2\ndrm-cycles-other:\t17";
    assert_eq!(
        read_busy_counters(&fdinfo[..], counted_engine).unwrap(),
        [
            cycles("render", BusyValue::Counted(28_257_900)),
            cycles("copy", BusyValue::Counted(4100)),
            cycles("other", BusyValue::Counted(17)),
        ]
    );
}

#[test]
fn the_busy_nanoseconds_of_an_engine_come_from_its_engine_key_with_their_unit() {
    let fdinfo = b"drm-engine-render:\t1234 ns\n\
        drm-engine-capacity-render:\t2\ndrm-engine-copy: 5 us\ndrm-engine-other:\t7\n\
        drm-cycles-render:\t9\n";
    assert_eq!(
        read_busy_counters(&fdinfo[..], counted_engine).unwrap(),
        [
            nanoseconds("render", BusyValue::Counted(1234)),
            nanoseconds("copy", BusyValue::NotANumber),
            nanoseconds("other", BusyValue::NotANumber),
            cycles("render", BusyValue::Counted(9)),
        ]
    );
}

#[test]
fn a_value_that_is_not_a_number_and_an_engine_listed_twice_in_one_unit_are_marked_as_such() {
    let fdinfo = b"drm-cycles-render:\tmany\ndrm-cycles-copy:\t5\ndrm-cycles-copy:\t6\n\
        drm-engine-copy:\t7 ns\n";
    assert_eq!(
        read_busy_counters(&fdinfo[..], counted_engine).unwrap(),
        [
            cycles("render", BusyValue::NotANumber),
            cycles("copy", BusyValue::ListedTwice),
            nanoseconds("copy", BusyValue::Counted(7)),
        ]
    );
}

#[test]
fn an_fdinfo_that_cannot_be_opened_leaves_the_counters_unread_with_its_error_number() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        engine_counters_at(&dir.path().join("missing"), counted_engine),
        EngineCounters::Unread {
            step: FdinfoStep::Open,
            errno: Some(2),
        }
    );
}

#[test]
fn a_file_without_busy_counters_lists_no_engines() {
    let fdinfo = b"pos:\t0\nflags:\t02\nmnt_id:\t26\nino:\t685\n";
    assert_eq!(read_busy_counters(&fdinfo[..], counted_engine).unwrap(), []);
    let file = tempfile::tempfile().unwrap();
    assert_eq!(
        engine_counters(&file, counted_engine),
        EngineCounters::Read {
            counters: Vec::new()
        }
    );
}
