// SPDX-License-Identifier: GPL-3.0-only

use std::fs::File;
use std::io::Write;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::sync::Arc;

use ftlproxy_host_driver::WaitEnd;
use ftlproxy_wire::Errno;

use super::FileReadiness;

/// The read end of a pipe, as a file to wait on, and its write end.
fn pipe() -> (Arc<File>, File) {
    let (read, write) = rustix::pipe::pipe().unwrap();
    (Arc::new(File::from(read)), File::from(write))
}

#[test]
fn a_wait_ends_once_a_read_of_the_file_finds_data() {
    let (file, mut writer) = pipe();
    let readiness = FileReadiness::new(file).unwrap();
    let waited = std::thread::scope(|scope| {
        let waiting = scope.spawn(|| readiness.wait());
        writer.write_all(&[1]).unwrap();
        waiting.join().unwrap()
    });
    assert_eq!(waited, WaitEnd::Met);
}

#[test]
fn a_disarmed_wait_returns_at_once_from_then_on() {
    let (file, writer) = pipe();
    let readiness = FileReadiness::new(file).unwrap();
    readiness.disarm();
    assert_eq!(readiness.wait(), WaitEnd::Disarmed);
    assert_eq!(readiness.wait(), WaitEnd::Disarmed);
    drop(writer);
}

#[test]
fn a_wait_on_a_file_that_hung_up_fails_with_eio() {
    let (file, peer) = UnixStream::pair().unwrap();
    drop(peer);
    let readiness = FileReadiness::new(Arc::new(File::from(OwnedFd::from(file)))).unwrap();
    assert_eq!(readiness.wait(), WaitEnd::Failed(Errno::EIO));
}
