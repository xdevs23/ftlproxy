// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fs;

use ftlproxy_core::EngineClass;
use ftlproxy_wire::session::{SessionVm, VmId};
use time::OffsetDateTime;

use super::*;

fn range(offset: u64, len: u64) -> ObjectBytes {
    ObjectBytes {
        object: 1,
        offset,
        len,
    }
}

#[test]
fn an_expected_request_matches_a_record_of_exactly_what_it_asked_for() {
    let record = |request, errno| Event::Request {
        session: 3,
        request,
        errno,
        replied: None,
        micros: 1,
    };
    let write = |bytes| Requested::Write { bytes };
    let expected = Expected::Request(write(vec![range(0, 8)]));
    assert!(expected.matches(&record(write(vec![range(0, 8)]), None), None));
    let more = write(vec![range(0, 8), range(16, 8)]);
    assert!(
        !expected.matches(&record(more, None), None),
        "another range"
    );
    assert!(!expected.matches(&record(write(vec![range(0, 8)]), Some(5)), None));
    let read = Requested::Read { bytes: range(0, 8) };
    assert!(!expected.matches(&record(read, None), None));
}

fn call(nr: u32, queue: Option<CallQueue>) -> Event {
    Event::Call {
        session: 3,
        nr,
        selector: None,
        errno: None,
        micros: 1,
        queue,
    }
}

#[test]
fn a_call_on_a_queue_runs_on_the_engines_that_the_creation_of_the_queue_shows() {
    let created = |id, engine| Some(CallQueue::Created { id, engine });
    let submitted = |id| Some(CallQueue::Submitted { id });
    let events = [
        call(0x46, created(1, EngineClass::VideoDecode)),
        call(0x49, submitted(1)),
        call(0x49, submitted(2)),
        call(0x46, created(1, EngineClass::Render)),
        call(0x49, submitted(1)),
        call(0x49, Some(CallQueue::Unread)),
        call(0x40, None),
    ];
    let (video, render) = (Some(EngineClass::VideoDecode), Some(EngineClass::Render));
    assert_eq!(
        queue_engines(&events),
        [video, video, None, render, render, None, None]
    );
}

#[test]
fn an_expected_call_on_an_engine_matches_a_call_on_a_queue_of_that_class_only() {
    let exec = call(0x49, Some(CallQueue::Submitted { id: 1 }));
    let video = Expected::Call {
        nr: 0x49,
        engine: Some(EngineClass::VideoDecode),
    };
    assert!(video.matches(&exec, Some(EngineClass::VideoDecode)));
    assert!(!video.matches(&exec, Some(EngineClass::Render)));
    assert!(
        !video.matches(&exec, None),
        "a queue that the log does not show"
    );
    let any = Expected::Call {
        nr: 0x49,
        engine: None,
    };
    assert!(any.matches(&exec, Some(EngineClass::Render)) && any.matches(&exec, None));
}

#[test]
fn records_survive_their_log() {
    let events = [
        Event::SessionOpened { session: 3 },
        Event::Call {
            session: 3,
            nr: 0x40,
            selector: Some(2),
            errno: None,
            micros: 5,
            queue: None,
        },
        call(
            0x46,
            Some(CallQueue::Created {
                id: 1,
                engine: EngineClass::Unknown(9),
            }),
        ),
        call(0x49, Some(CallQueue::Submitted { id: 1 })),
        call(0x49, Some(CallQueue::Unread)),
        Event::Request {
            session: 3,
            request: Requested::Write {
                bytes: vec![range(4096, 8), range(8192, 1)],
            },
            errno: None,
            replied: None,
            micros: 2,
        },
        Event::Request {
            session: 3,
            request: Requested::Read {
                bytes: range(0, 16),
            },
            errno: None,
            replied: Some(16),
            micros: 2,
        },
        Event::Request {
            session: 3,
            request: Requested::ReadChanged {
                bytes: vec![range(0, 4096), range(8192, 64)],
            },
            errno: None,
            replied: Some(80),
            micros: 3,
        },
        Event::Request {
            session: 3,
            request: Requested::Watch,
            errno: Some(16),
            replied: None,
            micros: 1,
        },
        Event::SessionHeld {
            session: 3,
            confirm_micros: 40,
            micros: 90,
        },
        Event::CopierOff {
            session: 3,
            step: Some("bind".to_owned()),
            errno: Some(12),
        },
        Event::CopierOff {
            session: 4,
            step: None,
            errno: None,
        },
        Event::SessionFailed {
            session: 3,
            cause: Cause::Refused { errno: 5 },
        },
        Event::SessionFailed {
            session: 3,
            cause: Cause::Completion {
                step: CompletionStep::Watch,
                error: Some(Box::new(Cause::Refused { errno: 14 })),
            },
        },
        Event::SessionFailed {
            session: 3,
            cause: Cause::RecordsDiverged {
                nr: 0x43,
                created: RecordedId::Queue(3),
            },
        },
        Event::FrontendGone,
    ];
    assert_eq!(written_and_read(&events), events);
}

#[test]
fn memory_records_survive_their_log_with_the_vm_that_they_name() {
    let bytes = GpuBytes {
        addr: 0x10_0000,
        len: 4096,
    };
    let events = [
        Event::MemoryBound {
            session: 3,
            vm: SessionVm::Created(VmId::new(7).unwrap()),
            runs: vec![bytes],
            writable: true,
            error: None,
        },
        Event::MemoryUnbound {
            session: 3,
            vm: SessionVm::OfFile,
            bytes,
            error: Some("the session has no file vm".to_owned()),
        },
    ];
    assert_eq!(written_and_read(&events), events);
}

#[test]
fn a_logged_request_for_a_default_bind_queue_is_read_back_with_the_vm_set_in_the_request() {
    let request = |vm, errno| Event::Request {
        session: 3,
        request: Requested::DefaultBindQueue { vm },
        errno,
        replied: None,
        micros: 1,
    };
    let events = [
        request(SessionVm::OfFile, None),
        request(SessionVm::Created(VmId::new(7).unwrap()), Some(2)),
    ];
    assert_eq!(written_and_read(&events), events);
}

#[test]
fn a_bound_vm_is_written_as_its_integer_id_or_as_file() {
    let bound_line = r#"{"time":"1970-01-01T00:00:00Z","event":"memory_bound","session":3,"vm":9,"runs":[{"addr":1048576,"len":4096}],"writable":true,"error":null}"#;
    let bound_event = Event::MemoryBound {
        session: 3,
        vm: SessionVm::Created(VmId::new(9).unwrap()),
        runs: vec![GpuBytes {
            addr: 0x10_0000,
            len: 4096,
        }],
        writable: true,
        error: None,
    };
    let bound = serde_json::from_str::<Record>(bound_line).unwrap();
    assert_eq!(bound.event, bound_event);
    assert_eq!(serde_json::to_string(&bound).unwrap(), bound_line);

    let unbound_line = r#"{"time":"1970-01-01T00:00:00Z","event":"memory_unbound","session":3,"vm":"file","bytes":{"addr":1048576,"len":4096},"error":null}"#;
    let unbound_event = Event::MemoryUnbound {
        session: 3,
        vm: SessionVm::OfFile,
        bytes: GpuBytes {
            addr: 0x10_0000,
            len: 4096,
        },
        error: None,
    };
    let unbound = serde_json::from_str::<Record>(unbound_line).unwrap();
    assert_eq!(unbound.event, unbound_event);
    assert_eq!(serde_json::to_string(&unbound).unwrap(), unbound_line);

    for bad in [
        "0",
        r#""other""#,
        "null",
        "true",
        "-1",
        r#"{"kind":"of_file"}"#,
    ] {
        let line = format!(
            r#"{{"time":"1970-01-01T00:00:00Z","event":"memory_unbound","session":3,"vm":{bad},"bytes":{{"addr":1048576,"len":4096}},"error":null}}"#
        );
        assert!(
            serde_json::from_str::<Record>(&line).is_err(),
            "{bad} is not a bound VM"
        );
    }
}

#[test]
fn the_step_that_turned_a_copier_off_is_written_as_the_tag_of_its_vendor() {
    let off = |step: Option<&str>, errno| Event::CopierOff {
        session: 3,
        step: step.map(str::to_owned),
        errno,
    };
    let cases = [
        (
            off(Some("bind"), Some(12)),
            r#"{"event":"copier_off","session":3,"step":"bind","errno":12}"#,
        ),
        (
            off(Some("another_vendor_step"), None),
            r#"{"event":"copier_off","session":3,"step":"another_vendor_step","errno":null}"#,
        ),
        (
            off(None, None),
            r#"{"event":"copier_off","session":3,"step":null,"errno":null}"#,
        ),
    ];
    for (event, written) in cases {
        assert_eq!(serde_json::to_string(&event).unwrap(), written);
        assert_eq!(serde_json::from_str::<Event>(written).unwrap(), event);
    }
}

#[test]
fn busy_counters_survive_their_log() {
    let counter = |engine, unit, value| BusyCounter {
        engine,
        unit,
        value,
    };
    let events = [
        Event::EngineBusy {
            session: 3,
            counters: EngineCounters::Read {
                counters: vec![
                    counter(
                        CountedEngine::Class(CountedClass::VideoDecode),
                        BusyUnit::Cycles,
                        BusyValue::Counted(u64::MAX),
                    ),
                    counter(
                        CountedEngine::Class(CountedClass::VideoDecode),
                        BusyUnit::Nanoseconds,
                        BusyValue::Counted(1234),
                    ),
                    counter(
                        CountedEngine::Class(CountedClass::Compute),
                        BusyUnit::Cycles,
                        BusyValue::ListedTwice,
                    ),
                    counter(
                        CountedEngine::Unknown("other".into()),
                        BusyUnit::Nanoseconds,
                        BusyValue::NotANumber,
                    ),
                ],
            },
        },
        Event::EngineBusy {
            session: 4,
            counters: EngineCounters::Read {
                counters: Vec::new(),
            },
        },
        Event::EngineBusy {
            session: 5,
            counters: EngineCounters::Unread {
                step: FdinfoStep::Open,
                errno: Some(2),
            },
        },
    ];
    assert_eq!(written_and_read(&events), events);
}

#[test]
fn region_records_survive_their_log() {
    let region = |step| Event::Region {
        session: 3,
        object: 1,
        step,
    };
    let unmap = |outcome| RegionStep::Unmap {
        offset: 0,
        len: 65536,
        outcome,
    };
    let failed = |cause| RegionStep::Map(RegionMapOutcome::Failed { errno: 12, cause });
    let events = [
        region(RegionStep::Map(RegionMapOutcome::Added {
            offset: 0,
            len: 65536,
        })),
        region(RegionStep::Map(RegionMapOutcome::Kept { offset: 0 })),
        region(RegionStep::Release),
        region(RegionStep::ReleaseAck(ReleaseAckOutcome::Abandoned)),
        region(RegionStep::ReleaseAck(ReleaseAckOutcome::NoMapping)),
        region(unmap(RegionUnmapOutcome::Removed)),
        region(unmap(RegionUnmapOutcome::Refused {
            error: "gone".to_owned(),
            range: RangeAfterRefusal::StillAllocated,
        })),
        region(failed(RegionMapFailure::NoFreeRange { len: 65536 })),
        region(failed(RegionMapFailure::Refused {
            offset: 0,
            len: 65536,
            error: "refused".to_owned(),
        })),
        region(failed(RegionMapFailure::Cancelled)),
    ];
    assert_eq!(written_and_read(&events), events);
}

#[test]
fn the_step_of_a_region_is_written_beside_its_object() {
    let failed = Event::Region {
        session: 3,
        object: 1,
        step: RegionStep::Map(RegionMapOutcome::Failed {
            errno: 12,
            cause: RegionMapFailure::NoFreeRange { len: 65536 },
        }),
    };
    let written = r#"{"event":"region","session":3,"object":1,"step":"map","outcome":"failed","errno":12,"cause":"no_free_range","len":65536}"#;
    assert_eq!(serde_json::to_string(&failed).unwrap(), written);
}

#[test]
fn a_busy_counter_is_written_with_its_unit_and_its_value() {
    let counter = BusyCounter {
        engine: CountedEngine::Class(CountedClass::Render),
        unit: BusyUnit::Cycles,
        value: BusyValue::Counted(5),
    };
    let written = r#"{"engine":{"class":"render"},"unit":"cycles","value":{"counted":5}}"#;
    assert_eq!(serde_json::to_string(&counter).unwrap(), written);
    assert_eq!(
        serde_json::from_str::<BusyCounter>(written).unwrap(),
        counter
    );
}

fn assert_counter_list_does_not_read(engines: &str) {
    let line = format!(
        "{{\"time\":\"1970-01-01T00:00:00Z\",\"event\":\"engine_cycles\",\"session\":1,\
         \"counters\":\"read\",\"engines\":{engines}}}\n"
    );
    let error = read_text(&line).unwrap_err();
    let ReadError::Malformed {
        line: 1, source, ..
    } = &error
    else {
        panic!("a malformed counter list is reported as a malformed line: {error:?}");
    };
    assert!(source.is_data(), "{source}");
}

#[test]
fn a_log_written_before_counters_had_a_unit_reads_each_counter_in_cycles() {
    let written = r#"{"time":"1970-01-01T00:00:00Z","event":"engine_cycles","session":1,"counters":"read","engines":[{"engine":{"class":"render"},"cycles":{"counted":5}},{"engine":{"class":"copy"},"cycles":"not_a_number"}]}"#;
    let cycles = |class, value| BusyCounter {
        engine: CountedEngine::Class(class),
        unit: BusyUnit::Cycles,
        value,
    };
    let events: Vec<Event> = (read_text(written).unwrap().into_iter())
        .map(|record| record.event)
        .collect();
    assert_eq!(
        events,
        [Event::EngineBusy {
            session: 1,
            counters: EngineCounters::Read {
                counters: vec![
                    cycles(CountedClass::Render, BusyValue::Counted(5)),
                    cycles(CountedClass::Copy, BusyValue::NotANumber),
                ],
            },
        }]
    );
}

#[test]
fn a_counter_list_mixing_counters_with_and_without_a_unit_does_not_read() {
    assert_counter_list_does_not_read(
        r#"[{"engine":{"class":"render"},"unit":"nanoseconds","value":{"counted":5}},{"engine":{"class":"render"},"cycles":{"counted":7}}]"#,
    );
}

#[test]
fn a_busy_counter_with_a_unit_of_null_does_not_read() {
    assert_counter_list_does_not_read(
        r#"[{"engine":{"class":"render"},"unit":null,"value":{"counted":5}}]"#,
    );
}

#[test]
fn a_busy_counter_with_a_misspelled_unit_key_does_not_read() {
    assert_counter_list_does_not_read(
        r#"[{"engine":{"class":"render"},"unti":"nanoseconds","value":{"counted":5}}]"#,
    );
}

#[test]
fn a_busy_counter_with_a_unit_under_the_key_of_the_counters_before_units_does_not_read() {
    assert_counter_list_does_not_read(
        r#"[{"engine":{"class":"render"},"unit":"nanoseconds","cycles":{"counted":5}}]"#,
    );
}

#[test]
fn engine_classes_are_written_by_their_names() {
    let classes = [
        (EngineClass::Render, r#""render""#),
        (EngineClass::Copy, r#""copy""#),
        (EngineClass::VideoDecode, r#""video_decode""#),
        (EngineClass::VideoEnhance, r#""video_enhance""#),
        (EngineClass::Compute, r#""compute""#),
        (EngineClass::VmBind, r#""vm_bind""#),
        (EngineClass::Unknown(9), r#"{"unknown":9}"#),
    ];
    for (class, written) in classes {
        assert_eq!(serde_json::to_string(&class).unwrap(), written);
        assert_eq!(serde_json::from_str::<EngineClass>(written).unwrap(), class);
    }
}

#[test]
fn engine_classes_are_written_under_the_fields_that_name_them() {
    let created = CallQueue::Created {
        id: 1,
        engine: EngineClass::VideoDecode,
    };
    assert_eq!(
        serde_json::to_string(&created).unwrap(),
        r#"{"created":{"id":1,"engine":"video_decode"}}"#
    );
    let expected = Expected::Call {
        nr: 70,
        engine: Some(EngineClass::Render),
    };
    assert_eq!(
        serde_json::to_string(&expected).unwrap(),
        r#"{"event":"call","nr":70,"engine":"render"}"#
    );
    let enhance = CountedEngine::Class(CountedClass::VideoEnhance);
    assert_eq!(
        serde_json::to_string(&enhance).unwrap(),
        r#"{"class":"video_enhance"}"#
    );
}

#[test]
fn only_a_class_that_a_counter_reports_is_a_counted_class() {
    let counted_classes = [
        (CountedClass::Render, EngineClass::Render),
        (CountedClass::Copy, EngineClass::Copy),
        (CountedClass::VideoDecode, EngineClass::VideoDecode),
        (CountedClass::VideoEnhance, EngineClass::VideoEnhance),
        (CountedClass::Compute, EngineClass::Compute),
    ];
    for (counted, class) in counted_classes {
        assert_eq!(EngineClass::from(counted), class);
        assert_eq!(CountedClass::try_from(class), Ok(counted));
        let written = serde_json::to_string(&counted).unwrap();
        assert_eq!(written, serde_json::to_string(&class).unwrap());
        assert_eq!(
            serde_json::from_str::<CountedClass>(&written).unwrap(),
            counted
        );
    }
    for class in [EngineClass::VmBind, EngineClass::Unknown(9)] {
        assert_eq!(CountedClass::try_from(class), Err(UncountedClass(class)));
    }
}

#[test]
fn a_counted_engine_is_read_only_from_a_class_that_a_counter_reports() {
    let read = |written| serde_json::from_str::<CountedEngine>(written);
    assert_eq!(
        read(r#"{"class":"video_decode"}"#).unwrap(),
        CountedEngine::Class(CountedClass::VideoDecode)
    );
    assert_eq!(
        read(r#"{"unknown":"other"}"#).unwrap(),
        CountedEngine::Unknown("other".into())
    );
    for written in [r#"{"class":"vm_bind"}"#, r#"{"class":{"unknown":9}}"#] {
        let error = read(written).unwrap_err().to_string();
        assert!(error.contains("no counter of a driver reports"), "{error}");
    }
}

fn written_and_read(events: &[Event]) -> Vec<Event> {
    let dir = tempfile::tempdir().unwrap();
    let file = LogFile::create(dir.path(), "test").unwrap();
    for event in events {
        file.log().write(event.clone());
    }
    assert!(file.log().write_failure().is_none());
    let records = Log::read(file.path()).unwrap();
    records.into_iter().map(|record| record.event).collect()
}

fn line_of(event: &Event) -> String {
    let record = Record {
        time: OffsetDateTime::UNIX_EPOCH,
        event: event.clone(),
    };
    format!("{}\n", serde_json::to_string(&record).unwrap())
}

fn read_text(text: &str) -> Result<Vec<Record>, ReadError> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.jsonl");
    fs::write(&path, text).unwrap();
    Log::read(&path)
}

fn opened(session: u32) -> Event {
    Event::SessionOpened { session }
}

#[test]
fn a_log_of_valid_lines_is_read_whole() {
    let text = format!("{}{}", line_of(&opened(1)), line_of(&opened(2)));
    let events: Vec<Event> = (read_text(&text).unwrap().into_iter())
        .map(|record| record.event)
        .collect();
    assert_eq!(events, [opened(1), opened(2)]);
}

#[test]
fn a_last_line_that_ends_before_its_record_does_is_skipped() {
    let whole = line_of(&opened(2));
    let cut = &whole[..whole.len() / 2];
    let text = format!("{}{cut}", line_of(&opened(1)));
    let records = read_text(&text).unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].event, opened(1));
}

#[test]
fn a_last_line_without_a_line_end_is_read_when_its_record_is_whole() {
    let text = format!("{}{}", line_of(&opened(1)), line_of(&opened(2)).trim_end());
    assert_eq!(read_text(&text).unwrap().len(), 2);
}

#[test]
fn a_malformed_line_between_records_is_an_error_that_names_the_line() {
    let text = format!("{}not json\n{}", line_of(&opened(1)), line_of(&opened(2)));
    let error = read_text(&text).unwrap_err();
    let ReadError::Malformed { line, source, .. } = &error else {
        panic!("a malformed line is reported as one: {error:?}");
    };
    assert_eq!(*line, 2);
    assert!(source.is_syntax(), "{source}");
    assert!(error.source().is_some());
}

#[test]
fn a_malformed_last_line_with_a_line_end_is_an_error() {
    let text = format!("{}{{\"time\"\n", line_of(&opened(1)));
    let error = read_text(&text).unwrap_err();
    assert!(
        matches!(error, ReadError::Malformed { line: 2, .. }),
        "{error:?}"
    );
}

#[test]
fn a_line_of_an_unknown_event_is_an_error_also_as_the_last_line() {
    let known = line_of(&opened(1));
    let unknown = known.replace("session_opened", "session_vanished");
    assert_ne!(known, unknown);
    for text in [unknown.clone(), unknown.trim_end().to_owned()] {
        let error = read_text(&text).unwrap_err();
        let ReadError::Malformed { line, source, .. } = &error else {
            panic!("an unknown event is reported as a malformed line: {error:?}");
        };
        assert_eq!(*line, 1);
        assert!(source.is_data(), "{source}");
    }
}

#[test]
fn a_log_that_is_not_there_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let error = Log::read(&dir.path().join("none.jsonl")).unwrap_err();
    assert!(matches!(error, ReadError::Io { .. }), "{error:?}");
}
