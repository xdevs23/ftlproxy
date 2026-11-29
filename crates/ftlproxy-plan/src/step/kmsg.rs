// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::unix::fs::OpenOptionsExt;

use super::check::check_fields;
use super::failure::{CheckFailure, ShownIn};
use crate::record::KMSG;
use crate::{Identity, Pattern};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Reading {
    Waits,
    Ends,
}

const KMSG_RECORD_SIZE_LIMIT: usize = 8 * 1024;

fn records_were_dropped(error: &io::Error) -> bool {
    error.raw_os_error() == Some(libc::EPIPE)
}

pub(super) struct Kmsg(File);

#[derive(Debug)]
pub enum KmsgError {
    Open(io::Error),
    Seek(io::Error),
    Read(io::Error),
}

impl Kmsg {
    pub(super) fn from_end(reading: Reading) -> Result<Kmsg, KmsgError> {
        let flags = match reading {
            Reading::Waits => 0,
            Reading::Ends => libc::O_NONBLOCK,
        };
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(flags)
            .open(KMSG)
            .map_err(KmsgError::Open)?;
        let _end = file.seek(SeekFrom::End(0)).map_err(KmsgError::Seek)?;
        Ok(Kmsg(file))
    }

    pub(super) fn next(&mut self) -> Result<Option<String>, KmsgError> {
        let mut record = vec![0; KMSG_RECORD_SIZE_LIMIT];
        loop {
            let len = match self.0.read(&mut record) {
                Ok(len) => len,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                Err(error) if records_were_dropped(&error) => continue,
                Err(error) => return Err(KmsgError::Read(error)),
            };
            let text = String::from_utf8_lossy(&record[..len]);
            if let Some((_, message)) = text.split_once(';') {
                return Ok(Some(message.lines().next().unwrap_or_default().to_owned()));
            }
        }
    }

    pub(super) fn wait_for<'r>(
        &mut self,
        patterns: &'r [Pattern],
        identity: Option<&'r Identity>,
    ) -> Vec<CheckFailure<'r>> {
        let mut failures = Vec::new();
        let mut waiting: Vec<&Pattern> = patterns.iter().collect();
        while !waiting.is_empty() {
            let message = match self.next() {
                Ok(Some(message)) => message,
                Ok(None) => break,
                Err(error) => {
                    failures.push(CheckFailure::KernelLog(error));
                    break;
                }
            };
            waiting.retain(|pattern| match pattern.find(&message) {
                Some(fields) => {
                    failures.extend(check_fields(ShownIn::KernelLog, fields, identity));
                    false
                }
                None => true,
            });
        }
        failures
    }
}

impl fmt::Display for KmsgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            KmsgError::Open(_) => write!(f, "{KMSG} does not open"),
            KmsgError::Seek(_) => write!(f, "{KMSG} cannot be read from its end"),
            KmsgError::Read(_) => write!(f, "{KMSG} cannot be read"),
        }
    }
}

impl Error for KmsgError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            KmsgError::Open(error) | KmsgError::Seek(error) | KmsgError::Read(error) => Some(error),
        }
    }
}
