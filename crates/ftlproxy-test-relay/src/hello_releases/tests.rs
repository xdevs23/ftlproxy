// SPDX-License-Identifier: GPL-3.0-only

use std::os::unix::net::UnixDatagram;

use super::HelloReleases;

#[test]
fn the_thread_of_the_releases_ends_once_the_relay_returns() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("hello.sock");
    let releases = HelloReleases::bind(&path).unwrap();
    let relayed = releases.pass_during(|| {
        UnixDatagram::unbound()
            .unwrap()
            .send_to(&[1], &path)
            .unwrap()
    });
    assert!(matches!(relayed, Ok(1)));
}
