// SPDX-License-Identifier: GPL-3.0-only

use std::net::TcpListener;
use std::num::NonZeroI32;
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::path::Path;

use rustix::io::{FdFlags, fcntl_getfd};
use rustix::net::{
    AddressFamily, SocketAddrUnix, SocketFlags, SocketType, bind, listen, socket_with, socketpair,
};
use rustix::process::{getgid, getpid, getuid};

use crate::{AdoptError, ListenerKind, PeerCredentials, clone_unix_listener, peer_credentials};

fn bind_unix(path: &Path, socket_type: SocketType) -> OwnedFd {
    let fd = socket_with(AddressFamily::UNIX, socket_type, SocketFlags::empty(), None).unwrap();
    let addr = SocketAddrUnix::new(path).unwrap();
    bind(&fd, &addr).unwrap();
    fd
}

#[test]
fn clones_listening_seqpacket_socket_with_cloexec() {
    let dir = tempfile::tempdir().unwrap();
    let socket = bind_unix(&dir.path().join("display.sock"), SocketType::SEQPACKET);
    listen(&socket, 4).unwrap();
    assert!(!fcntl_getfd(&socket).unwrap().contains(FdFlags::CLOEXEC));

    let cloned = clone_unix_listener(socket.as_raw_fd(), ListenerKind::Seqpacket).unwrap();
    assert_ne!(cloned.as_raw_fd(), socket.as_raw_fd());
    assert!(fcntl_getfd(&cloned).unwrap().contains(FdFlags::CLOEXEC));
    drop(cloned);
    // Original descriptor remains open and owned by `socket`.
    assert!(fcntl_getfd(&socket).is_ok());
}

#[test]
fn clones_listening_stream_socket() {
    let dir = tempfile::tempdir().unwrap();
    let socket = bind_unix(&dir.path().join("stream.sock"), SocketType::STREAM);
    listen(&socket, 4).unwrap();

    let cloned = clone_unix_listener(socket.as_raw_fd(), ListenerKind::Stream).unwrap();
    assert_ne!(cloned.as_raw_fd(), socket.as_raw_fd());
    assert!(fcntl_getfd(&cloned).unwrap().contains(FdFlags::CLOEXEC));
}

#[test]
fn rejects_non_socket_fd() {
    let file = tempfile::tempfile().unwrap();
    let err = clone_unix_listener(file.as_raw_fd(), ListenerKind::Seqpacket).unwrap_err();
    assert!(matches!(err, AdoptError::SocketOption { fd, .. } if fd == file.as_raw_fd()));
    assert!(fcntl_getfd(&file).is_ok());
}

#[test]
fn rejects_wrong_address_family() {
    let tcp = TcpListener::bind("127.0.0.1:0").unwrap();
    let err = clone_unix_listener(tcp.as_raw_fd(), ListenerKind::Stream).unwrap_err();
    assert!(matches!(
        err,
        AdoptError::WrongFamily { fd, family }
            if fd == tcp.as_raw_fd() && family == AddressFamily::INET
    ));
    assert!(fcntl_getfd(&tcp).is_ok());
}

#[test]
fn rejects_non_listening_socket_without_closing_it() {
    let dir = tempfile::tempdir().unwrap();
    let socket = bind_unix(&dir.path().join("bound.sock"), SocketType::SEQPACKET);

    let err = clone_unix_listener(socket.as_raw_fd(), ListenerKind::Seqpacket).unwrap_err();
    assert!(matches!(err, AdoptError::NotListening(fd) if fd == socket.as_raw_fd()));
    assert!(fcntl_getfd(&socket).is_ok());
}

#[test]
fn rejects_wrong_socket_type_without_closing_it() {
    let dir = tempfile::tempdir().unwrap();
    let socket = bind_unix(&dir.path().join("stream.sock"), SocketType::STREAM);
    listen(&socket, 4).unwrap();

    let err = clone_unix_listener(socket.as_raw_fd(), ListenerKind::Seqpacket).unwrap_err();
    assert!(matches!(
        err,
        AdoptError::WrongType {
            actual,
            expected,
            ..
        } if actual == SocketType::STREAM && expected == SocketType::SEQPACKET
    ));
    assert!(fcntl_getfd(&socket).is_ok());
}

#[test]
fn rejects_stdio_and_negative_fds() {
    for fd in [-1, 0, 1, 2] {
        let err = clone_unix_listener(fd, ListenerKind::Seqpacket).unwrap_err();
        assert!(matches!(err, AdoptError::ReservedFd(got) if got == fd));
    }
}

#[test]
fn rejects_closed_fd() {
    // Out-of-range descriptor number so concurrent tests cannot reuse it; fcntl fails with EBADF.
    let closed = i32::MAX;
    let err = clone_unix_listener(closed, ListenerKind::Seqpacket).unwrap_err();
    assert!(matches!(err, AdoptError::Duplicate { fd, .. } if fd == closed));
}

#[test]
fn reads_peer_credentials_from_connected_unix_socket() {
    let (left, _right) = socketpair(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC,
        None,
    )
    .unwrap();
    let creds = peer_credentials(left.as_fd()).unwrap();
    assert_eq!(
        creds,
        PeerCredentials {
            pid: NonZeroI32::new(getpid().as_raw_nonzero().get()),
            uid: getuid().as_raw(),
            gid: getgid().as_raw(),
        }
    );
}
