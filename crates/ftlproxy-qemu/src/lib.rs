// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

use std::fmt::Display;

use ftlproxy_wire::{QUEUE_SIZE, Queue, VIRTIO_DEVICE_ID};

mod command_line;
mod options;
mod qemu_id;
mod socket;
#[cfg(test)]
mod tests;

use options::{OptionGroup, QemuOption};

pub use command_line::{
    ConnectingMonitor, DirectKernel, Drive, DriveFileUnfit, Monitor, Ram, Virtfs,
};
pub use options::UnfitConfigValue;
pub use qemu_id::{QemuId, QemuIdUnfit};
pub use socket::{SocketPath, SocketPathError};

const CHARDEV_ID: &str = "ftlproxy";

const DEVICE_ID: &str = "ftlproxy";

pub struct TransportDevice {
    pub socket: SocketPath,
}

impl TransportDevice {
    /// # Panics
    ///
    /// Never.
    #[must_use]
    pub fn config_file(&self) -> String {
        options::config_file(&self.option_groups())
            .expect("a config line holds the socket path and each constant option whole")
    }

    fn option_groups(&self) -> [OptionGroup<'static>; 2] {
        [
            OptionGroup {
                name: "chardev",
                id: Some(CHARDEV_ID),
                options: vec![constant("backend", "socket"), self.socket.option()],
            },
            OptionGroup {
                name: "device",
                id: Some(DEVICE_ID),
                options: vec![
                    constant("driver", "vhost-user-test-device-pci"),
                    constant("chardev", CHARDEV_ID),
                    constant("virtio-id", VIRTIO_DEVICE_ID),
                    constant("num_vqs", Queue::ALL.len()),
                    constant("vq_size", QUEUE_SIZE),
                ],
            },
        ]
    }
}

fn constant(key: &'static str, value: impl Display) -> QemuOption {
    QemuOption::new(key, value.to_string())
}
