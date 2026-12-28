// SPDX-License-Identifier: GPL-3.0-only

//! The escapes of the resource manager of nvidia-open, each called with the parameters that a
//! subcommand names, and its reply.

use std::fs::Metadata;
use std::os::fd::BorrowedFd;
use std::os::unix::fs::MetadataExt;

use ftlproxy_host_driver::call;
use ftlproxy_report::Outcome;
use ftlproxy_uapi::drm::{_IOC_READ, _IOC_WRITE};
use ftlproxy_uapi::{ioc, ioc_resized};
use ftlproxy_uapi_nvidia::escape::{CARD_INFO, CHECK_VERSION_STR, STATUS_CODE};
use ftlproxy_uapi_nvidia::rm::{
    NV_IOCTL_MAGIC, NV_VERSION_STRING, NvIoctlCardInfo, NvIoctlRmApiVersion, NvIoctlStatusCode,
};
use ftlproxy_wire::Errno;
use serde::Serialize;
use zerocopy::{FromZeros, IntoBytes};

use crate::failure::Failure;

/// What a call returns, or the error number it fails with.
#[derive(Serialize)]
#[serde(untagged)]
pub(crate) enum Report {
    Returned(Reply),
    Failed { errno: Errno },
}

impl Report {
    pub(crate) fn numbers(metadata: &Metadata) -> Report {
        let device = metadata.rdev();
        Report::Returned(Reply::Numbers {
            major: rustix::fs::major(device),
            minor: rustix::fs::minor(device),
        })
    }

    fn of(called: Result<(), Errno>, reply: impl FnOnce() -> Reply) -> Report {
        match called {
            Ok(()) => Report::Returned(reply()),
            Err(errno) => Report::Failed { errno },
        }
    }
}

impl Outcome for Report {
    fn passed(&self) -> bool {
        matches!(self, Report::Returned(_))
    }
}

#[derive(Serialize)]
#[serde(untagged)]
pub(crate) enum Reply {
    Numbers { major: u32, minor: u32 },
    Version { reply: u32, version: String },
    Cards { cards: Vec<Card> },
    Status { status: u32 },
    Zeroed { after: Vec<u8> },
}

/// A valid entry of `NV_ESC_CARD_INFO`.
#[derive(Serialize)]
pub(crate) struct Card {
    gpu_id: u32,
    minor_number: u32,
    domain: u32,
    bus: u8,
    slot: u8,
    function: u8,
    vendor_id: u16,
    device_id: u16,
    reg_size: u64,
    fb_size: u64,
}

impl From<&NvIoctlCardInfo> for Card {
    fn from(card: &NvIoctlCardInfo) -> Card {
        let pci = &card.pci_info;
        Card {
            gpu_id: card.gpu_id,
            minor_number: card.minor_number,
            domain: pci.domain,
            bus: pci.bus,
            slot: pci.slot,
            function: pci.function,
            vendor_id: pci.vendor_id,
            device_id: pci.device_id,
            reg_size: card.reg_size,
            fb_size: card.fb_size,
        }
    }
}

/// The escapes on an open device file.
pub(crate) struct Escapes<'a>(pub(crate) BorrowedFd<'a>);

impl Escapes<'_> {
    pub(crate) fn version(&self) -> Report {
        let mut version = NvIoctlRmApiVersion::new_zeroed();
        version.version_string.as_mut_bytes()[..NV_VERSION_STRING.len()]
            .copy_from_slice(NV_VERSION_STRING);
        // SAFETY: the parameters are those of the command, and hold no pointer.
        let called = unsafe { call(&self.0, CHECK_VERSION_STR, &mut version) };
        Report::of(called, || {
            let text = version.version_string.as_bytes();
            let end = text
                .iter()
                .position(|byte| *byte == 0)
                .unwrap_or(text.len());
            Reply::Version {
                reply: version.reply,
                version: String::from_utf8_lossy(&text[..end]).into_owned(),
            }
        })
    }

    pub(crate) fn cards(&self, room: usize) -> Result<Report, Failure> {
        let size = room
            .checked_mul(size_of::<NvIoctlCardInfo>())
            .ok_or(Failure::Oversized(usize::MAX))?;
        let cmd = ioc_resized(CARD_INFO, size).ok_or(Failure::Oversized(size))?;
        let mut cards = vec![NvIoctlCardInfo::default(); room];
        // SAFETY: the parameters are `room` entries, as many as the command encodes, which hold no
        // pointer.
        let called = unsafe { call(&self.0, cmd, cards.as_mut_slice()) };
        Ok(Report::of(called, || Reply::Cards {
            cards: (cards.iter())
                .filter(|card| card.valid != 0)
                .map(Card::from)
                .collect(),
        }))
    }

    pub(crate) fn status(&self, domain: u32, bus: u8, slot: u8) -> Report {
        let mut status = NvIoctlStatusCode {
            domain,
            bus,
            slot,
            ..Default::default()
        };
        // SAFETY: the parameters are those of the command, and hold no pointer.
        let called = unsafe { call(&self.0, STATUS_CODE, &mut status) };
        Report::of(called, || Reply::Status {
            status: status.status,
        })
    }

    pub(crate) fn zeroed(&self, nr: u8, size: usize) -> Result<Report, Failure> {
        let fits =
            u32::try_from(size).is_ok_and(|bytes| bytes <= ftlproxy_uapi::drm::_IOC_SIZEMASK);
        if !fits {
            return Err(Failure::Oversized(size));
        }
        let mut params = vec![0; size];
        let cmd = ioc(_IOC_READ | _IOC_WRITE, NV_IOCTL_MAGIC, nr, size);
        // SAFETY: `params` is a zero-initialized mutable buffer matching the size encoded in `cmd`.
        // This diagnostic CLI passes caller-selected `(nr, size)` to the guest kernel module,
        // which forwards only commands with registered walks that reject unmarshaled pointers.
        let called = unsafe { call(&self.0, cmd, params.as_mut_slice()) };
        Ok(Report::of(called, || Reply::Zeroed { after: params }))
    }
}
