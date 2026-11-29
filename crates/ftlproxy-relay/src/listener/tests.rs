// SPDX-License-Identifier: GPL-3.0-only

use std::os::unix::net::{UnixDatagram, UnixStream};

use rustix::io::Errno;
use rustix::net::socket;

use super::*;

#[test]
fn a_file_is_not_a_socket() {
    let file = OwnedFd::from(tempfile::tempfile().unwrap());
    let error = unix_listener(file).unwrap_err();
    let not_a_socket = Some(Errno::NOTSOCK.raw_os_error());
    assert!(
        matches!(&error, ListenerError::Call(call) if call.raw_os_error() == not_a_socket),
        "{error:?}"
    );
}

#[test]
fn a_socket_of_another_family_is_refused_with_its_family() {
    let inet = socket(AddressFamily::INET, SocketType::STREAM, None).unwrap();
    let error = unix_listener(inet).unwrap_err();
    assert!(
        matches!(error, ListenerError::Family(AddressFamily::INET)),
        "{error:?}"
    );
}

#[test]
fn a_unix_datagram_socket_is_refused_with_its_type() {
    let datagram = OwnedFd::from(UnixDatagram::unbound().unwrap());
    let error = unix_listener(datagram).unwrap_err();
    assert!(
        matches!(error, ListenerError::Type(SocketType::DGRAM)),
        "{error:?}"
    );
}

#[test]
fn a_connected_unix_stream_socket_is_not_listening() {
    let (stream, _peer) = UnixStream::pair().unwrap();
    let error = unix_listener(OwnedFd::from(stream)).unwrap_err();
    assert!(matches!(error, ListenerError::NotListening), "{error:?}");
}

#[test]
fn a_listening_unix_stream_socket_is_the_listener() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("relay.sock");
    let bound = UnixListener::bind(&path).unwrap();
    let listener = unix_listener(OwnedFd::from(bound)).unwrap();
    assert_eq!(
        listener.local_addr().unwrap().as_pathname(),
        Some(path.as_path())
    );
}
