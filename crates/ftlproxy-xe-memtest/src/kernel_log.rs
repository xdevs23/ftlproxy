// SPDX-License-Identifier: GPL-3.0-only

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::os::unix::fs::OpenOptionsExt;

use crate::error::MemtestError;

const KMSG: &str = "/dev/kmsg";

/// `PRINTK_MESSAGE_MAX` of kernel/printk/internal.h of Linux 7.3.5 bounds a record, and
/// `devkmsg_read` of kernel/printk/printk.c fails with `EINVAL` to read one into a smaller buffer,
/// checked on 2026-11-30.
const RECORD_MAX: usize = 2048;

pub(crate) struct KernelLog(File);

impl KernelLog {
    pub(crate) fn open() -> Result<KernelLog, MemtestError> {
        let mut kmsg = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(KMSG)
            .map_err(MemtestError::KernelLogUnread)?;
        let _end_of_the_records_so_far = kmsg
            .seek(SeekFrom::End(0))
            .map_err(MemtestError::KernelLogUnread)?;
        Ok(KernelLog(kmsg))
    }

    pub(crate) fn warnings(mut self) -> Result<Vec<String>, MemtestError> {
        let mut warnings = Vec::new();
        let mut record = vec![0; RECORD_MAX];
        loop {
            match self.0.read(&mut record) {
                Ok(len) => warnings.extend(warning(&record[..len])),
                Err(error) if error.kind() == ErrorKind::WouldBlock => return Ok(warnings),
                Err(error) if error.raw_os_error() == Some(libc::EPIPE) => {}
                Err(error) => return Err(MemtestError::KernelLogUnread(error)),
            }
        }
    }
}

/// A record is `<priority>,<sequence>,<time>,<flags>[,...];<message>\n`, followed by the lines of
/// its dictionary (Documentation/ABI/testing/dev-kmsg of Linux 7.3.5, checked on 2026-11-30).
fn warning(record: &[u8]) -> Option<String> {
    let record = String::from_utf8_lossy(record);
    let (fields, message) = record.split_once(';')?;
    let priority: libc::c_int = fields.split(',').next()?.parse().ok()?;
    let from_kernel = priority & libc::LOG_FACMASK == libc::LOG_KERN;
    let warns = priority & libc::LOG_PRIMASK <= libc::LOG_WARNING;
    let message = message.lines().next().unwrap_or_default();
    (from_kernel && warns).then(|| message.to_owned())
}

#[cfg(test)]
mod tests {
    use super::warning;

    #[test]
    fn a_record_of_the_kernel_at_the_level_of_a_warning_or_above_is_a_warning() {
        assert_eq!(
            warning(b"3,812,5021,-;ftlproxy: the host device cannot be presented\n"),
            Some("ftlproxy: the host device cannot be presented".to_owned())
        );
        assert_eq!(
            warning(b"4,813,5022,-,caller=T1;WARNING: at gem.rs:1\n SUBSYSTEM=drm\n"),
            Some("WARNING: at gem.rs:1".to_owned())
        );
        assert_eq!(warning(b"6,814,5023,-;xe: bound\n"), None, "information");
        assert_eq!(
            warning(b"11,815,5024,-;a program: an error\n"),
            None,
            "an error that a program wrote"
        );
        assert_eq!(warning(b"no record"), None);
    }
}
