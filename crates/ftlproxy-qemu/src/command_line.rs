// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};

use crate::options::{OptionGroup, QemuOption};
use crate::qemu_id::QemuId;

#[cfg(test)]
mod tests;

const MEMORY_BACKEND_ID: &str = "mem";

pub struct Virtfs<'a> {
    pub path: &'a Path,
    pub tag: QemuId<'a>,
    pub readonly: bool,
}

impl Virtfs<'_> {
    #[must_use]
    pub fn arguments(&self) -> [OsString; 2] {
        OptionGroup {
            name: "virtfs",
            id: None,
            options: vec![
                QemuOption::new("fsdriver", "local"),
                QemuOption::new("path", self.path),
                QemuOption::new("mount_tag", self.tag.as_str()),
                QemuOption::new("security_model", "none"),
                QemuOption::new("readonly", on_off_value(self.readonly)),
            ],
        }
        .command_line_arguments()
    }
}

pub struct Drive<'a> {
    file: &'a Path,
    readonly: bool,
}

impl<'a> Drive<'a> {
    /// # Errors
    ///
    /// Fails for a file that is not an absolute path.
    pub fn new(file: &'a Path, readonly: bool) -> Result<Drive<'a>, DriveFileUnfit> {
        (file.is_absolute())
            .then_some(Drive { file, readonly })
            .ok_or_else(|| DriveFileUnfit {
                file: file.to_owned(),
            })
    }

    #[must_use]
    pub fn arguments(&self) -> [OsString; 2] {
        OptionGroup {
            name: "drive",
            id: None,
            options: vec![
                QemuOption::new("file", self.file),
                QemuOption::new("if", "virtio"),
                QemuOption::new("format", "raw"),
                QemuOption::new("readonly", on_off_value(self.readonly)),
            ],
        }
        .command_line_arguments()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct DriveFileUnfit {
    pub file: PathBuf,
}

impl fmt::Display for DriveFileUnfit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the drive file {} is not an absolute path, from which QEMU could read a protocol \
             such as nbd: in place of the file",
            self.file.display()
        )
    }
}

impl Error for DriveFileUnfit {}

pub struct DirectKernel<'a> {
    pub image: &'a Path,
    pub initramfs: &'a Path,
    pub append: &'a str,
}

impl DirectKernel<'_> {
    #[must_use]
    pub fn arguments(&self) -> [OsString; 6] {
        [
            "-kernel".into(),
            self.image.into(),
            "-initrd".into(),
            self.initramfs.into(),
            "-append".into(),
            self.append.into(),
        ]
    }
}

pub struct Ram {
    pub mib: u64,
    pub shared: bool,
}

impl Ram {
    #[must_use]
    pub fn arguments(&self) -> Vec<OsString> {
        let size = format!("{}M", self.mib);
        let mut arguments = vec![OsString::from("-m"), OsString::from(&size)];
        if self.shared {
            let backend = OptionGroup {
                name: "object",
                id: Some(MEMORY_BACKEND_ID),
                options: vec![
                    QemuOption::new("qom-type", "memory-backend-memfd"),
                    QemuOption::new("size", size),
                    QemuOption::new("share", on_off_value(true)),
                ],
            };
            let machine = OptionGroup {
                name: "machine",
                id: None,
                options: vec![QemuOption::new("memory-backend", MEMORY_BACKEND_ID)],
            };
            arguments.extend(
                [backend, machine]
                    .iter()
                    .flat_map(OptionGroup::command_line_arguments),
            );
        }
        arguments
    }
}

pub struct Monitor<'a> {
    pub id: QemuId<'a>,
    pub socket: &'a Path,
}

impl Monitor<'_> {
    #[must_use]
    pub fn arguments(&self) -> [OsString; 4] {
        let listening = [
            QemuOption::new("server", on_off_value(true)),
            QemuOption::new("wait", on_off_value(false)),
        ];
        monitor_arguments(self.id, self.socket, listening)
    }
}

pub struct ConnectingMonitor<'a> {
    pub id: QemuId<'a>,
    pub socket: &'a Path,
}

impl ConnectingMonitor<'_> {
    #[must_use]
    pub fn arguments(&self) -> [OsString; 4] {
        monitor_arguments(self.id, self.socket, [])
    }
}

// QEMU 11.1.2 keeps ids of character devices apart from those of objects; checked on 2026-11-25.
fn monitor_arguments<const N: usize>(
    id: QemuId<'_>,
    socket: &Path,
    listening: [QemuOption; N],
) -> [OsString; 4] {
    let chardev = OptionGroup {
        name: "chardev",
        id: Some(id.as_str()),
        options: [
            QemuOption::new("backend", "socket"),
            QemuOption::new("path", socket),
        ]
        .into_iter()
        .chain(listening)
        .collect(),
    };
    let monitor = OptionGroup {
        name: "object",
        id: Some(id.as_str()),
        options: vec![
            QemuOption::new("qom-type", "monitor-qmp"),
            QemuOption::new("chardev", id.as_str()),
        ],
    };
    let [chardev_option, chardev] = chardev.command_line_arguments();
    let [monitor_option, monitor] = monitor.command_line_arguments();
    [chardev_option, chardev, monitor_option, monitor]
}

fn on_off_value(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}
