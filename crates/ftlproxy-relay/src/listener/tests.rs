// SPDX-License-Identifier: GPL-3.0-only

use std::ffi::OsStr;
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixDatagram, UnixStream};

use rustix::io::Errno;
use rustix::net::{SocketAddrUnix, SocketFlags, bind, listen, socket, socket_with};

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

fn parse(
    pid: u32,
    listen_pid: Option<&str>,
    fds: Option<&str>,
    names: Option<&str>,
) -> Result<Option<ActivatedFds>, ListenerError> {
    parse_listen_env(
        pid,
        listen_pid.map(OsStr::new),
        fds.map(OsStr::new),
        names.map(OsStr::new),
    )
}

#[test]
fn listen_env_absent_or_mismatched_pid_falls_back_to_stdin() {
    assert_eq!(parse(100, None, None, None).unwrap(), None);
    assert_eq!(parse(100, Some("100"), None, None).unwrap(), None);
    assert_eq!(
        parse(100, Some("200"), Some("1"), Some("vhost-user")).unwrap(),
        None
    );
    assert_eq!(
        parse(100, None, Some("1"), Some("vhost-user")).unwrap(),
        None
    );
    assert_eq!(
        parse(100, Some("not-a-pid"), Some("1"), Some("vhost-user")).unwrap(),
        None
    );
}

#[test]
fn listen_fdnames_parses_explicit_names_in_either_order() {
    assert_eq!(
        parse(42, Some("42"), Some("1"), Some("vhost-user")).unwrap(),
        Some(ActivatedFds::Named {
            vhost_user: 3,
            display_export: None,
        })
    );
    assert_eq!(
        parse(42, Some("42"), Some("2"), Some("vhost-user:display-export")).unwrap(),
        Some(ActivatedFds::Named {
            vhost_user: 3,
            display_export: Some(4),
        })
    );
    assert_eq!(
        parse(42, Some("42"), Some("2"), Some("display-export:vhost-user")).unwrap(),
        Some(ActivatedFds::Named {
            vhost_user: 4,
            display_export: Some(3),
        })
    );
}

#[test]
fn listen_fdnames_rejects_unknown_duplicate_missing_and_mismatched_counts() {
    assert!(matches!(
        parse(42, Some("42"), Some("0"), Some("")),
        Err(ListenerError::InvalidListenFds(_))
    ));
    assert!(matches!(
        parse(42, Some("42"), Some("1"), None),
        Err(ListenerError::MissingListenFdNames)
    ));
    assert!(matches!(
        parse(42, Some("42"), Some("2"), Some("vhost-user")),
        Err(ListenerError::FdNameCountMismatch {
            expected: 2,
            actual: 1
        })
    ));
    assert!(matches!(
        parse(42, Some("42"), Some("1"), Some("bogus")),
        Err(ListenerError::UnknownFdName(name)) if name == "bogus"
    ));
    assert!(matches!(
        parse(42, Some("42"), Some("2"), Some("vhost-user:bogus")),
        Err(ListenerError::UnknownFdName(name)) if name == "bogus"
    ));
    assert!(matches!(
        parse(42, Some("42"), Some("2"), Some("vhost-user:vhost-user")),
        Err(ListenerError::DuplicateFdName("vhost-user"))
    ));
    assert!(matches!(
        parse(
            42,
            Some("42"),
            Some("2"),
            Some("display-export:display-export")
        ),
        Err(ListenerError::DuplicateFdName("display-export"))
    ));
    assert!(matches!(
        parse(42, Some("42"), Some("1"), Some("display-export")),
        Err(ListenerError::MissingVhostUserSocket)
    ));
}

#[test]
fn single_socket_unit_disambiguates_stream_and_seqpacket_by_socket_type() {
    assert_eq!(
        parse(
            42,
            Some("42"),
            Some("2"),
            Some("ftlproxy-relay-vm1.socket:ftlproxy-relay-vm1.socket")
        )
        .unwrap(),
        Some(ActivatedFds::SingleSocketUnit {
            unit: "ftlproxy-relay-vm1.socket".to_owned(),
            fds: vec![3, 4],
        })
    );

    let dir = tempfile::tempdir().unwrap();
    let stream_path = dir.path().join("vhost.sock");
    let stream = OwnedFd::from(UnixListener::bind(&stream_path).unwrap());
    let seqpacket_path = dir.path().join("display.sock");
    let seqpacket = bind_seqpacket(&seqpacket_path);

    let adopted = adopt_by_socket_type(
        "ftlproxy-relay-vm1.socket",
        &[seqpacket.as_raw_fd(), stream.as_raw_fd()],
    )
    .unwrap();
    assert_eq!(
        adopted.vhost_user.local_addr().unwrap().as_pathname(),
        Some(stream_path.as_path())
    );
    assert!(adopted.display_export.is_some());

    let duplicate_stream = adopt_by_socket_type(
        "ftlproxy-relay-vm1.socket",
        &[stream.as_raw_fd(), stream.as_raw_fd()],
    );
    assert!(matches!(
        duplicate_stream,
        Err(ListenerError::DuplicateSocketType(SocketType::STREAM))
    ));

    let duplicate_seqpacket = adopt_by_socket_type(
        "ftlproxy-relay-vm1.socket",
        &[seqpacket.as_raw_fd(), seqpacket.as_raw_fd()],
    );
    assert!(matches!(
        duplicate_seqpacket,
        Err(ListenerError::DuplicateSocketType(SocketType::SEQPACKET))
    ));

    let missing_stream =
        adopt_by_socket_type("ftlproxy-relay-vm1.socket", &[seqpacket.as_raw_fd()]);
    assert!(matches!(
        missing_stream,
        Err(ListenerError::MissingVhostUserSocket)
    ));

    let dgram = OwnedFd::from(UnixDatagram::unbound().unwrap());
    let wrong_type = adopt_by_socket_type("ftlproxy-relay-vm1.socket", &[dgram.as_raw_fd()]);
    assert!(matches!(wrong_type, Err(ListenerError::Adopt { .. })));
}

fn bind_seqpacket(path: &std::path::Path) -> OwnedFd {
    let addr = SocketAddrUnix::new(path).unwrap();
    let fd = socket_with(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC,
        None,
    )
    .unwrap();
    bind(&fd, &addr).unwrap();
    listen(&fd, -1).unwrap();
    fd
}
