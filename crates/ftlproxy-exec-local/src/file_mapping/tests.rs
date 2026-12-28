// SPDX-License-Identifier: GPL-3.0-only

use std::fs::{File, OpenOptions};

use ftlproxy_wire::Errno;

use super::writable;

fn file(len: u64, write: bool) -> File {
    let path = tempfile::NamedTempFile::new().unwrap().into_temp_path();
    File::create(&path).unwrap().set_len(len).unwrap();
    OpenOptions::new()
        .read(true)
        .write(write)
        .open(&path)
        .unwrap()
}

#[test]
fn a_file_open_for_writes_maps_writable() {
    assert_eq!(writable(&file(4096, true), 4096), Ok(true));
}

#[test]
fn a_file_that_the_kernel_maps_without_writes_maps_read_only() {
    assert_eq!(writable(&file(4096, false), 4096), Ok(false));
}

#[test]
fn a_mapping_that_the_kernel_refuses_fails_with_its_error() {
    assert_eq!(writable(&file(4096, true), 0), Err(Errno::EINVAL));
}
