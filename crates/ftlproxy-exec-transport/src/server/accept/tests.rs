// SPDX-License-Identifier: GPL-3.0-only

use std::io;

use rustix::io::Errno;

use super::{AcceptFailure, failure};

fn failure_of(errno: Errno) -> AcceptFailure {
    failure(&io::Error::from_raw_os_error(errno.raw_os_error()))
}

#[test]
fn only_a_full_table_of_file_descriptors_counts_as_exhausted_descriptors() {
    for errno in [Errno::MFILE, Errno::NFILE] {
        assert!(
            matches!(failure_of(errno), AcceptFailure::DescriptorsExhausted),
            "{errno}"
        );
    }
    for errno in [Errno::NOMEM, Errno::NOBUFS, Errno::CONNABORTED] {
        assert!(
            matches!(failure_of(errno), AcceptFailure::Connection),
            "{errno}"
        );
    }
    assert!(matches!(failure_of(Errno::NOTSOCK), AcceptFailure::Broken));
}
