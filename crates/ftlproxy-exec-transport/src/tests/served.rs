// SPDX-License-Identifier: GPL-3.0-only

use std::net::{Ipv6Addr, SocketAddr};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Barrier};
use std::thread;

use ftlproxy_executor::{CallError, Executor, SessionGroup, discard_events};
use ftlproxy_mutex_lock::lock;
use ftlproxy_wire::SessionFile;
use ftlproxy_wire::session::ExportId;

use super::{
    ECHOED, NO_ARGS, NO_SEGMENTS, OBJECT, StandInExecutor, WAITS_AT_BARRIER,
    WAITS_AT_BARRIER_TWICE, log_of_serving, loopback_tcp, meet, on_threads, open_sessions,
};
use crate::{Address, Listener, Remote, TcpAddress};

#[test]
fn one_server_serves_tcp_and_unix_listeners_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let listeners = [
        loopback_tcp(),
        Listener::unix(&dir.path().join("hostd.sock")).unwrap(),
    ];
    let executor = StandInExecutor {
        call_barrier: Some(Arc::new(Barrier::new(listeners.len()))),
        ..StandInExecutor::default()
    };
    let cycles = executor.barrier_cycles.clone();
    drop(log_of_serving(executor, &listeners, |addresses, _| {
        assert!(matches!(addresses[1], Address::Unix(_)));
        let remotes: Vec<Remote> = addresses
            .iter()
            .map(|address| Remote::connect(address.clone()).unwrap())
            .collect();
        on_threads(remotes.len(), |remote| {
            let mut session = remotes[remote]
                .open(
                    SessionGroup::distinct(),
                    discard_events(),
                    SessionFile::Render,
                )
                .unwrap();
            assert!(session.call(WAITS_AT_BARRIER, NO_ARGS, NO_SEGMENTS).is_ok());
        });
        let mut sessions: Vec<_> = (remotes.iter())
            .map(|remote| {
                remote
                    .open(
                        SessionGroup::distinct(),
                        discard_events(),
                        SessionFile::Render,
                    )
                    .unwrap()
            })
            .collect();
        assert_eq!(open_sessions(&remotes[0]), 2);
        for session in &mut sessions {
            assert!(session.call(ECHOED, NO_ARGS, NO_SEGMENTS).is_ok());
        }
    }));
    assert_eq!(*lock(&cycles), 1);
}

#[test]
fn the_remote_executor_reaches_the_host_service_by_host_name_and_by_ipv6() {
    let listeners = [
        loopback_tcp(),
        Listener::tcp(SocketAddr::from((Ipv6Addr::LOCALHOST, 0))).unwrap(),
    ];
    drop(log_of_serving(
        StandInExecutor::default(),
        &listeners,
        |addresses, _| {
            let Address::Tcp(TcpAddress::Socket(ipv4)) = &addresses[0] else {
                panic!("a TCP listener has a socket address");
            };
            let by_name: Address = format!("tcp:localhost:{}", ipv4.port()).parse().unwrap();
            let ipv6: Address = addresses[1].to_string().parse().unwrap();
            assert!(ipv6.to_string().starts_with("tcp:[::1]:"), "{ipv6}");
            for address in [by_name, ipv6] {
                let remote = Remote::connect(address).unwrap();
                let mut session = remote
                    .open(
                        SessionGroup::distinct(),
                        discard_events(),
                        SessionFile::Render,
                    )
                    .unwrap();
                assert!(session.call(ECHOED, NO_ARGS, NO_SEGMENTS).is_ok());
            }
        },
    ));
}

#[test]
fn a_shutdown_closes_the_open_sessions_and_releases_the_exports_before_serving_ends() {
    let executor = StandInExecutor::default();
    let dropped = executor.dropped.clone();
    let released = executor.releases();
    let mut held: Option<(Remote, Box<dyn ftlproxy_executor::Session>, ExportId)> = None;
    drop(log_of_serving(
        executor,
        &[loopback_tcp()],
        |addresses, shutdown| {
            let remote = Remote::connect(addresses[0].clone()).unwrap();
            let mut session = remote
                .open(
                    SessionGroup::distinct(),
                    discard_events(),
                    SessionFile::Render,
                )
                .unwrap();
            let export = session.export(OBJECT).unwrap();
            shutdown.request();
            held = Some((remote, session, export));
        },
    ));
    assert!(dropped.load(Ordering::SeqCst), "the session closed");
    let (remote, mut session, export) = held.unwrap();
    assert_eq!(released.try_recv(), Ok(export));
    assert!(matches!(
        session.call(ECHOED, NO_ARGS, NO_SEGMENTS),
        Err(CallError::Lost)
    ));
    assert!(remote.status().is_err());
    drop(session);
    drop(remote);
}

#[test]
fn a_second_shutdown_request_ends_serving_while_a_request_still_runs() {
    let barrier = Arc::new(Barrier::new(2));
    let executor = StandInExecutor {
        call_barrier: Some(barrier.clone()),
        ..StandInExecutor::default()
    };
    let cycles = executor.barrier_cycles.clone();
    let mut running_call = None;
    drop(log_of_serving(
        executor,
        &[loopback_tcp()],
        |addresses, shutdown| {
            let remote = Remote::connect(addresses[0].clone()).unwrap();
            let mut session = remote
                .open(
                    SessionGroup::distinct(),
                    discard_events(),
                    SessionFile::Render,
                )
                .unwrap();
            running_call = Some(thread::spawn(move || {
                let answer = session.call(WAITS_AT_BARRIER_TWICE, NO_ARGS, NO_SEGMENTS);
                drop(session);
                drop(remote);
                answer
            }));
            meet(&barrier, &cycles);
            shutdown.request();
            shutdown.request();
        },
    ));
    meet(&barrier, &cycles);
    let answer = running_call.unwrap().join().unwrap();
    assert!(matches!(answer, Err(CallError::Lost)), "{answer:?}");
    assert_eq!(*lock(&cycles), 2);
}
