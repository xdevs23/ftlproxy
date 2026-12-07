// SPDX-License-Identifier: GPL-3.0-only

use std::env;
use std::fs;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::PathBuf;
use std::slice;
use std::sync::Arc;

use ftlproxy_log::LogFile;
use rustix::io::Errno;
use rustix::net::{Shutdown, shutdown};

use super::Bound;
use crate::tests::StandInExecutor;
use crate::{Address, Listener, ServeError, Server, TcpAddress};

const PERMISSION_BITS: u32 = 0o777;

#[test]
fn a_unix_listener_is_for_its_owner_alone_and_removes_its_file_once_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hostd.sock");
    let listener = Listener::unix(&path).unwrap();
    let metadata = fs::symlink_metadata(&path).unwrap();
    assert!(metadata.file_type().is_socket());
    assert_eq!(metadata.permissions().mode() & PERMISSION_BITS, 0o600);
    assert_eq!(listener.address(), Address::Unix(path.clone()));
    assert!(!listener.is_unauthenticated_remote());
    drop(listener);
    assert!(
        fs::symlink_metadata(&path).is_err(),
        "the socket file is gone"
    );
}

#[test]
fn a_unix_listener_leaves_a_file_that_was_at_its_path() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hostd.sock");
    fs::write(&path, "kept").unwrap();
    assert!(Listener::unix(&path).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "kept");
}

#[test]
fn a_unix_listener_at_a_relative_path_names_its_socket_by_an_absolute_path() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hostd.sock");
    let current = env::current_dir().unwrap();
    let up_to_root: PathBuf = current.components().skip(1).map(|_| "..").collect();
    let relative = up_to_root.join(path.strip_prefix("/").unwrap());
    assert!(relative.is_relative());
    let listener = Listener::unix(&relative).unwrap();
    let Address::Unix(named) = listener.address() else {
        panic!("a Unix listener has a socket path");
    };
    assert!(named.is_absolute(), "{}", named.display());
    assert!(
        fs::symlink_metadata(&named)
            .unwrap()
            .file_type()
            .is_socket()
    );
    drop(listener);
    assert!(
        fs::symlink_metadata(&path).is_err(),
        "the socket file is gone"
    );
}

#[test]
fn a_tcp_listener_gives_the_port_that_it_was_bound_to() {
    let listener = Listener::tcp(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
    let Address::Tcp(TcpAddress::Socket(bound)) = listener.address() else {
        panic!("a TCP listener has a socket address");
    };
    assert_eq!(bound.ip(), Ipv4Addr::LOCALHOST);
    assert_ne!(bound.port(), 0);
}

#[test]
fn only_a_tcp_listener_beyond_the_loopback_interface_is_an_unauthenticated_remote() {
    let tcp = |address: SocketAddr| Listener::tcp(address).unwrap();
    assert!(!tcp((Ipv4Addr::LOCALHOST, 0).into()).is_unauthenticated_remote());
    assert!(!tcp((Ipv6Addr::LOCALHOST, 0).into()).is_unauthenticated_remote());
    let mapped_loopback = Ipv4Addr::LOCALHOST.to_ipv6_mapped();
    assert!(!tcp((mapped_loopback, 0).into()).is_unauthenticated_remote());
    let every = tcp((Ipv4Addr::UNSPECIFIED, 0).into());
    assert!(every.is_unauthenticated_remote());
    assert!(
        every
            .to_string()
            .ends_with("for every machine that reaches it"),
        "{every}"
    );
}

#[test]
fn a_peer_reaches_a_listener_on_every_address_by_the_host_name() {
    let dir = tempfile::tempdir().unwrap();
    let peer = |listener: Listener| listener.peer_address("gpu-box");
    let by_host = |listener: &Listener| {
        let Address::Tcp(TcpAddress::Socket(bound)) = listener.address() else {
            panic!("a TCP listener has a socket address");
        };
        Address::Tcp(TcpAddress::Host {
            host: "gpu-box".to_owned(),
            port: bound.port(),
        })
    };
    for every in [Ipv4Addr::UNSPECIFIED.into(), Ipv6Addr::UNSPECIFIED.into()] {
        let listener = Listener::tcp(SocketAddr::new(every, 0)).unwrap();
        let expected = by_host(&listener);
        assert_eq!(peer(listener), expected);
    }
    for loopback in [Ipv4Addr::LOCALHOST.into(), Ipv6Addr::LOCALHOST.into()] {
        let listener = Listener::tcp(SocketAddr::new(loopback, 0)).unwrap();
        let bound = listener.address();
        assert_eq!(peer(listener), bound);
    }
    let path = dir.path().join("hostd.sock");
    assert_eq!(peer(Listener::unix(&path).unwrap()), Address::Unix(path));
}

#[test]
fn a_listener_that_stops_accepting_ends_serving_with_its_address() {
    let dir = tempfile::tempdir().unwrap();
    let log = LogFile::create(dir.path(), "test-host").unwrap();
    let listener = Listener::tcp(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
    let address = listener.address();
    let server = Server::new(Arc::new(StandInExecutor::default()), 7, log.log().clone());
    let listening = server.listen(slice::from_ref(&listener)).unwrap();
    let Bound::Tcp {
        listener: socket, ..
    } = &listener.0
    else {
        panic!("a TCP listener is bound to a TCP socket");
    };
    shutdown(socket, Shutdown::Read).unwrap();
    let (stop, handle) = crate::Shutdown::on_request();
    let error = listening.serve(stop).unwrap_err();
    drop(handle);
    assert!(
        matches!(
            &error,
            ServeError::Broken { listener, error }
                if *listener == address && error.raw_os_error() == Some(Errno::INVAL.raw_os_error())
        ),
        "{error:?}"
    );
}
