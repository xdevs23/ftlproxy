// SPDX-License-Identifier: GPL-3.0-only

use std::fs::{File, OpenOptions};
use std::io::{self, Write};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

pub(crate) const KMSG: &str = "/dev/kmsg";

/// # Errors
///
/// Fails when the kernel log device does not open for writing.
pub fn open_kernel_log() -> io::Result<File> {
    OpenOptions::new().write(true).open(KMSG)
}

pub const KERNEL_LOG_UNWRITABLE_NEXT_STEP: &str =
    "check that the unit runs as root, so that it may write the kernel log";

pub trait KernelLogRecord: Serialize + DeserializeOwned {
    const PREFIX: &'static str;

    #[must_use]
    fn kmsg_line(&self) -> String {
        let json = serde_json::to_string(self).expect("a kernel log record is JSON");
        format!("<5>{}{json}\n", Self::PREFIX)
    }

    /// # Errors
    ///
    /// Fails when `kernel_log` does not take the record.
    fn write_to(&self, kernel_log: &mut impl Write) -> io::Result<()> {
        kernel_log.write_all(self.kmsg_line().as_bytes())
    }

    #[must_use]
    fn from_console(line: &str) -> Option<Self> {
        let (_, json) = line.split_once(Self::PREFIX)?;
        serde_json::from_str(json.trim_end()).ok()
    }
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub step: String,
    pub ok: bool,
}

impl KernelLogRecord for Record {
    const PREFIX: &'static str = "ftlproxy-plan: ";
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_survives_the_console() {
        let record = Record {
            step: "probe line".into(),
            ok: true,
        };
        let line = record.kmsg_line();
        let console = format!(
            "[    1.234567] {}\r",
            line.trim_start_matches("<5>").trim_end()
        );
        assert_eq!(Record::from_console(&console), Some(record));
        assert_eq!(
            Record::from_console("[    1.0] ftlproxy 0001:00:00.0: up"),
            None
        );
    }
}
