// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The uAPI layouts and ioctl commands of `/dev/ftlproxy-display`.

#![no_std]
#![forbid(unsafe_code)]

use ftlproxy_uapi::{ioc_nr, ioc_size, iow, iowr};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

/// Name of the misc character device node (`/dev/ftlproxy-display`).
pub const DISPLAY_DEVICE_NAME: &str = "ftlproxy-display";

/// Ioctl type (magic) byte for `/dev/ftlproxy-display`.
///
/// Checked against Linux `Documentation/userspace-api/ioctl/ioctl-number.rst` and Linux 7.3 uAPI
/// headers (`linux-headers-7.3/include`) on 2026-12-13: `0xFA` is unallocated, and
/// `/dev/ftlproxy-display` is its own misc char device separate from DRM (`'d'`).
pub const DISPLAY_IOCTL_MAGIC: u8 = 0xFA;

/// Opaque 128-bit token identifying an exported host display buffer or syncobj timeline.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    FromBytes,
    IntoBytes,
    Immutable,
    KnownLayout,
)]
#[repr(transparent)]
pub struct DisplayToken(pub [u8; 16]);

impl DisplayToken {
    /// Length of a display token in bytes.
    pub const LEN: usize = 16;

    /// The all-zero token, which never names a live export.
    pub const ZERO: DisplayToken = DisplayToken([0; Self::LEN]);

    /// Whether every byte of the token is zero.
    #[must_use]
    pub const fn is_zero(self) -> bool {
        u128::from_ne_bytes(self.0) == 0
    }
}

/// Argument of [`IOCTL_EXPORT_BUFFER`].
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(C)]
pub struct ExportBuffer {
    /// File descriptor of the guest `dma-buf` to export.
    pub dmabuf_fd: i32,
    /// Reserved flags; must be zero.
    pub flags: u32,
    /// Returned display token naming the exported host buffer.
    pub token: DisplayToken,
    /// Returned size of the exported buffer in bytes.
    pub size: u64,
}

/// Argument of [`IOCTL_SYNC_BUFFER`].
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(C)]
pub struct SyncBuffer {
    /// Display token of the exported buffer to synchronize.
    pub token: DisplayToken,
}

/// Argument of [`IOCTL_EXPORT_TIMELINE`].
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(C)]
pub struct ExportTimeline {
    /// File descriptor of the guest DRM render node owning `syncobj_handle`.
    pub drm_fd: i32,
    /// Guest DRM syncobj handle to export as a display timeline.
    pub syncobj_handle: u32,
    /// Returned display token naming the exported host timeline.
    pub token: DisplayToken,
}

/// Argument of [`IOCTL_SIGNAL_ACQUIRE`].
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(C)]
pub struct SignalAcquire {
    /// Display token of the exported timeline.
    pub token: DisplayToken,
    /// Timeline point to signal once guest rendering completes.
    pub point: u64,
}

/// Argument of [`IOCTL_WAIT_RELEASE`].
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(C)]
pub struct WaitRelease {
    /// Display token of the exported timeline.
    pub token: DisplayToken,
    /// Timeline point to watch for host compositor release.
    pub point: u64,
}

/// Argument of [`IOCTL_RELEASE`].
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, FromBytes, IntoBytes, Immutable, KnownLayout,
)]
#[repr(C)]
pub struct Release {
    /// Display token of the exported buffer or timeline to release.
    pub token: DisplayToken,
}

/// Exports a guest `dma-buf` to the host display compositor and returns its token and size.
pub const IOCTL_EXPORT_BUFFER: u32 = iowr::<ExportBuffer>(DISPLAY_IOCTL_MAGIC, 0x01);

/// Synchronizes guest CPU writes to an exported buffer before host presentation.
pub const IOCTL_SYNC_BUFFER: u32 = iow::<SyncBuffer>(DISPLAY_IOCTL_MAGIC, 0x02);

/// Exports a guest DRM syncobj timeline to the host display compositor and returns its token.
pub const IOCTL_EXPORT_TIMELINE: u32 = iowr::<ExportTimeline>(DISPLAY_IOCTL_MAGIC, 0x03);

/// Signals an acquire point on an exported display timeline after guest GPU work finishes.
pub const IOCTL_SIGNAL_ACQUIRE: u32 = iow::<SignalAcquire>(DISPLAY_IOCTL_MAGIC, 0x04);

/// Arms a release watch on an exported display timeline point.
pub const IOCTL_WAIT_RELEASE: u32 = iow::<WaitRelease>(DISPLAY_IOCTL_MAGIC, 0x05);

/// Releases an exported display buffer or timeline token.
pub const IOCTL_RELEASE: u32 = iow::<Release>(DISPLAY_IOCTL_MAGIC, 0x06);

const _: () = {
    assert!(size_of::<DisplayToken>() == DisplayToken::LEN);
    assert!(align_of::<DisplayToken>() == 1);

    assert!(size_of::<ExportBuffer>() == 32);
    assert!(align_of::<ExportBuffer>() == 8);
    assert!(ioc_size(IOCTL_EXPORT_BUFFER) == size_of::<ExportBuffer>());
    assert!(ioc_nr(IOCTL_EXPORT_BUFFER) == 0x01);

    assert!(size_of::<SyncBuffer>() == 16);
    assert!(align_of::<SyncBuffer>() == 1);
    assert!(ioc_size(IOCTL_SYNC_BUFFER) == size_of::<SyncBuffer>());
    assert!(ioc_nr(IOCTL_SYNC_BUFFER) == 0x02);

    assert!(size_of::<ExportTimeline>() == 24);
    assert!(align_of::<ExportTimeline>() == 4);
    assert!(ioc_size(IOCTL_EXPORT_TIMELINE) == size_of::<ExportTimeline>());
    assert!(ioc_nr(IOCTL_EXPORT_TIMELINE) == 0x03);

    assert!(size_of::<SignalAcquire>() == 24);
    assert!(align_of::<SignalAcquire>() == 8);
    assert!(ioc_size(IOCTL_SIGNAL_ACQUIRE) == size_of::<SignalAcquire>());
    assert!(ioc_nr(IOCTL_SIGNAL_ACQUIRE) == 0x04);

    assert!(size_of::<WaitRelease>() == 24);
    assert!(align_of::<WaitRelease>() == 8);
    assert!(ioc_size(IOCTL_WAIT_RELEASE) == size_of::<WaitRelease>());
    assert!(ioc_nr(IOCTL_WAIT_RELEASE) == 0x05);

    assert!(size_of::<Release>() == 16);
    assert!(align_of::<Release>() == 1);
    assert!(ioc_size(IOCTL_RELEASE) == size_of::<Release>());
    assert!(ioc_nr(IOCTL_RELEASE) == 0x06);
};

#[cfg(test)]
mod tests {
    use ftlproxy_uapi::drm::{_IOC_DIRSHIFT, _IOC_READ, _IOC_TYPESHIFT, _IOC_WRITE};
    use ftlproxy_uapi::{ioc_nr, ioc_size};
    use zerocopy::{FromBytes, IntoBytes};

    use super::{
        DISPLAY_IOCTL_MAGIC, DisplayToken, ExportBuffer, ExportTimeline, IOCTL_EXPORT_BUFFER,
        IOCTL_EXPORT_TIMELINE, IOCTL_RELEASE, IOCTL_SIGNAL_ACQUIRE, IOCTL_SYNC_BUFFER,
        IOCTL_WAIT_RELEASE, Release, SignalAcquire, SyncBuffer, WaitRelease,
    };

    #[test]
    fn token_zero_detection_and_bytes_round_trip() {
        assert!(DisplayToken::ZERO.is_zero());
        assert_eq!(DisplayToken::default(), DisplayToken::ZERO);
        let token = DisplayToken([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
        assert!(!token.is_zero());
        let decoded = DisplayToken::read_from_bytes(token.as_bytes()).unwrap();
        assert_eq!(decoded, token);
    }

    #[test]
    fn ioctl_commands_encode_magic_direction_number_and_size() {
        let cases = [
            (
                IOCTL_EXPORT_BUFFER,
                _IOC_READ | _IOC_WRITE,
                0x01,
                size_of::<ExportBuffer>(),
            ),
            (IOCTL_SYNC_BUFFER, _IOC_WRITE, 0x02, size_of::<SyncBuffer>()),
            (
                IOCTL_EXPORT_TIMELINE,
                _IOC_READ | _IOC_WRITE,
                0x03,
                size_of::<ExportTimeline>(),
            ),
            (
                IOCTL_SIGNAL_ACQUIRE,
                _IOC_WRITE,
                0x04,
                size_of::<SignalAcquire>(),
            ),
            (
                IOCTL_WAIT_RELEASE,
                _IOC_WRITE,
                0x05,
                size_of::<WaitRelease>(),
            ),
            (IOCTL_RELEASE, _IOC_WRITE, 0x06, size_of::<Release>()),
        ];

        for (cmd, expected_dir, expected_nr, expected_size) in cases {
            assert_eq!(cmd >> _IOC_DIRSHIFT, expected_dir);
            assert_eq!(
                (cmd >> _IOC_TYPESHIFT) & 0xff,
                u32::from(DISPLAY_IOCTL_MAGIC)
            );
            assert_eq!(ioc_nr(cmd), expected_nr);
            assert_eq!(ioc_size(cmd), expected_size);
        }
    }
}
