// SPDX-License-Identifier: GPL-3.0-only

use std::sync::Arc;

use ftlproxy_exec_local::SessionTables;
use ftlproxy_executor::discard_events;
use ftlproxy_host_driver::page_size;
use ftlproxy_log::{EngineCounters, Event, Log, LogFile};
use ftlproxy_wire::SessionId;

use super::LocalSession;
use crate::fake::{FakeNode, node_file};
use crate::xe_vendor;

#[test]
fn a_session_records_the_busy_cycles_of_its_file_once_as_it_closes() {
    let dir = tempfile::tempdir().unwrap();
    let file = LogFile::create(dir.path(), "test").unwrap();
    let log = file.log();
    let node = Arc::new(FakeNode::without_queries());
    let session = LocalSession::new(
        SessionId(4),
        xe_vendor(),
        node_file(&node),
        discard_events(),
        Some(log.clone()),
        page_size(),
        SessionTables::default(),
    )
    .unwrap();
    let events = || -> Vec<Event> {
        let records = Log::read(file.path()).unwrap();
        records.into_iter().map(|record| record.event).collect()
    };
    assert_eq!(events(), []);
    drop(session);
    let counted = Event::EngineBusy {
        session: 4,
        counters: EngineCounters::Read {
            counters: Vec::new(),
        },
    };
    assert_eq!(events(), [counted]);
}
