// SPDX-License-Identifier: GPL-3.0-only

use std::net::{Ipv4Addr, SocketAddr};
use std::panic::{self, AssertUnwindSafe};
use std::slice;
use std::sync::Arc;
use std::thread;

use ftlproxy_exec_transport::{Address, Listener, Remote, Server, Shutdown};
use ftlproxy_exec_wrappers::{Logged, Policed};
use ftlproxy_executor::{CallError, Executor, SessionGroup, discard_events};
use ftlproxy_log::{Event, Log, LogFile};
use ftlproxy_uapi_xe::DRM_XE_DEVICE_QUERY_CONFIG;
use ftlproxy_wire::{Errno, SessionFile};
use ftlproxy_xe::nr::DEVICE_QUERY;
use zerocopy::IntoBytes;

use super::super::device_query::query;
use super::fake_xe;
use crate::xe_vendor;

fn log_of_host_service(test: impl FnOnce(Address)) -> Vec<Event> {
    let dir = tempfile::tempdir().unwrap();
    let file = LogFile::create(dir.path(), "test-host").unwrap();
    let log = file.log();
    let executor = Logged::new(
        Policed::new(fake_xe(), xe_vendor()),
        log.clone(),
        xe_vendor(),
    );
    let listener = Listener::tcp(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
    let address = listener.address();
    let server = Server::new(Arc::new(executor), 7, log.clone());
    let (shutdown, handle) = Shutdown::on_request();
    thread::scope(|scope| {
        let listening = server.listen(slice::from_ref(&listener)).unwrap();
        let serving = scope.spawn(move || listening.serve(shutdown));
        let tested = panic::catch_unwind(AssertUnwindSafe(|| test(address)));
        handle.request();
        serving.join().unwrap().unwrap();
        tested.unwrap_or_else(|panic| panic::resume_unwind(panic));
    });
    Log::read(file.path())
        .unwrap()
        .into_iter()
        .map(|record| record.event)
        .collect()
}

#[test]
fn the_host_service_logs_a_session_from_its_open_through_its_calls_to_its_close() {
    let mut id = 0;
    let events = log_of_host_service(|address| {
        let remote = Remote::connect(address).unwrap();
        let mut session = remote
            .open(
                SessionGroup::distinct(),
                discard_events(),
                SessionFile::Render,
            )
            .unwrap();
        let args = query(DRM_XE_DEVICE_QUERY_CONFIG, 48);
        assert!(session.call(DEVICE_QUERY, args.as_bytes(), &[]).is_ok());
        let unknown = query(11, 0);
        assert!(matches!(
            session.call(DEVICE_QUERY, unknown.as_bytes(), &[]),
            Err(CallError::Refused(Errno::EINVAL))
        ));
        id = session.id().0;
    });
    let records: Vec<&Event> = events
        .iter()
        .filter(|event| match event {
            Event::SessionOpened { session }
            | Event::SessionStream { session, .. }
            | Event::Call { session, .. }
            | Event::CallDenied { session, .. }
            | Event::SessionClosed { session } => *session == id,
            _ => false,
        })
        .collect();
    assert!(
        matches!(
            records[..],
            [
                Event::SessionOpened { .. },
                Event::SessionStream { .. },
                Event::Call { errno: None, .. },
                Event::CallDenied { .. },
                Event::SessionClosed { .. },
            ]
        ),
        "{records:?}"
    );
}
