// SPDX-License-Identifier: GPL-3.0-only

use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;

use tokio::io::Interest;
use tokio::runtime::Builder;

use crate::RegisteredFd;

#[test]
fn a_registered_socket_reports_its_readiness() {
    let runtime = Builder::new_current_thread().enable_io().build().unwrap();
    let (mut writer, reader) = UnixStream::pair().unwrap();
    reader.set_nonblocking(true).unwrap();
    runtime.block_on(async {
        let reader = RegisteredFd::register(OwnedFd::from(reader)).unwrap();
        writer.write_all(b"ready").unwrap();
        let mut bytes = [0; 5];
        let read = reader
            .async_io(Interest::READABLE, |fd| {
                UnixStream::from(fd.try_clone()?).read(&mut bytes)
            })
            .await
            .unwrap();
        assert_eq!(&bytes[..read], b"ready");
    });
}

#[test]
fn a_regular_file_is_refused() {
    let runtime = Builder::new_current_thread().enable_io().build().unwrap();
    let file = tempfile::tempfile().unwrap();
    runtime.block_on(async {
        assert!(RegisteredFd::register(OwnedFd::from(file)).is_err());
    });
}
