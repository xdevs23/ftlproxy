// SPDX-License-Identifier: GPL-3.0-only

use std::fs::{self, File};
use std::io::Write;
use std::sync::Mutex;

use super::{Log, LogDestination, Sink};
use crate::event::Event;

#[test]
fn a_log_whose_file_cannot_be_written_is_incomplete_with_the_error_of_the_write() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("read-only.jsonl");
    fs::write(&path, "").unwrap();
    let refused = File::open(&path).unwrap().write_all(b"\n").unwrap_err();
    let log = Log::writing_to(Sink::File {
        path: path.clone(),
        file: Mutex::new(File::open(&path).unwrap()),
    });

    log.write(Event::SessionOpened { session: 3 });

    let incomplete = log
        .write_failure()
        .expect("the file is open only for reading");
    assert_eq!(incomplete.destination, LogDestination::File(path));
    assert_eq!(incomplete.source.raw_os_error(), refused.raw_os_error());
}
