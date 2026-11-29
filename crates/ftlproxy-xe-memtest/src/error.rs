// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::io;

use ftlproxy_host_driver::UnservedDriver;
use ftlproxy_host_driver::unknown_device::UnknownDevice;
use ftlproxy_wire::Errno;

#[derive(Debug)]
pub(crate) enum MemtestError {
    NodeUnopened(io::Error),
    VersionUnread(Errno),
    OtherDriver(UnservedDriver),
    Ioctl { cmd: u32, errno: Errno },
    EnginesMalformed,
    NoRenderOrComputeEngine,
    MemRegionsMalformed,
    NoVram,
    VramInstanceBeyondPlacements { instance: u16 },
    PatIndexUnknown(UnknownDevice),
    OffsetBeyondMmap { offset: u64 },
    Mmap(io::Error),
    Munmap(io::Error),
    PatternMissing,
    FirstPatternLost,
    PatternLostAfterBind { object: usize },
    StoredDwordsMissing { system: u32, vram: u32 },
    PrivateMappingAccepted,
    QueueBanned { queue: u32 },
    PciFunctionUnread(io::Error),
    NoVirtioDevice,
    SeveralVirtioDevices { devices: Vec<String> },
    VirtioDriverUnwritten(io::Error),
}

impl MemtestError {
    pub(crate) fn errno(&self) -> Option<i32> {
        match self {
            MemtestError::NodeUnopened(source)
            | MemtestError::Mmap(source)
            | MemtestError::Munmap(source)
            | MemtestError::PciFunctionUnread(source)
            | MemtestError::VirtioDriverUnwritten(source) => source.raw_os_error(),
            MemtestError::VersionUnread(errno) | MemtestError::Ioctl { errno, .. } => {
                Some(errno.raw_os_error())
            }
            MemtestError::OtherDriver(_)
            | MemtestError::EnginesMalformed
            | MemtestError::NoRenderOrComputeEngine
            | MemtestError::MemRegionsMalformed
            | MemtestError::NoVram
            | MemtestError::VramInstanceBeyondPlacements { .. }
            | MemtestError::PatIndexUnknown(_)
            | MemtestError::OffsetBeyondMmap { .. }
            | MemtestError::PatternMissing
            | MemtestError::FirstPatternLost
            | MemtestError::PatternLostAfterBind { .. }
            | MemtestError::StoredDwordsMissing { .. }
            | MemtestError::PrivateMappingAccepted
            | MemtestError::QueueBanned { .. }
            | MemtestError::NoVirtioDevice
            | MemtestError::SeveralVirtioDevices { .. } => None,
        }
    }
}

impl fmt::Display for MemtestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MemtestError::NodeUnopened(_) => f.write_str("the render node does not open"),
            MemtestError::VersionUnread(errno) => {
                write!(f, "DRM_IOCTL_VERSION of the node failed with {errno:?}")
            }
            MemtestError::OtherDriver(_) => f.write_str("the node is not one of xe"),
            MemtestError::Ioctl { cmd, .. } => write!(f, "the ioctl {cmd:#x} failed"),
            MemtestError::EnginesMalformed => f.write_str("the ENGINES query does not parse"),
            MemtestError::NoRenderOrComputeEngine => {
                f.write_str("the device has neither a render engine nor a compute engine")
            }
            MemtestError::MemRegionsMalformed => {
                f.write_str("the MEM_REGIONS query does not parse")
            }
            MemtestError::NoVram => f.write_str("the device lists no VRAM region"),
            MemtestError::VramInstanceBeyondPlacements { instance } => write!(
                f,
                "the first VRAM region has the instance {instance}, beyond the bits of a placement"
            ),
            MemtestError::PatIndexUnknown(_) => f.write_str("the device has no coherent PAT index"),
            MemtestError::OffsetBeyondMmap { offset } => {
                write!(
                    f,
                    "the fake offset {offset:#x} is beyond the offsets of mmap"
                )
            }
            MemtestError::Mmap(_) => f.write_str("mmap failed"),
            MemtestError::Munmap(_) => f.write_str("munmap failed"),
            MemtestError::PatternMissing => {
                f.write_str("the mapping does not show the pattern on the second page alone")
            }
            MemtestError::FirstPatternLost => {
                f.write_str("the first object does not show its pattern after the others")
            }
            MemtestError::PatternLostAfterBind { object } => {
                write!(
                    f,
                    "object {object} does not show its pattern after the bind"
                )
            }
            MemtestError::StoredDwordsMissing { system, vram } => write!(
                f,
                "the objects show {system:#x} and {vram:#x}, not the stored dwords"
            ),
            MemtestError::PrivateMappingAccepted => {
                f.write_str("the private writable mapping did not fail")
            }
            MemtestError::QueueBanned { queue } => write!(
                f,
                "xe banned the exec queue {queue}, so it ended the job of the exec"
            ),
            MemtestError::PciFunctionUnread(_) => {
                f.write_str("the directory of the PCI function does not read")
            }
            MemtestError::NoVirtioDevice => f.write_str("the PCI function has no virtio device"),
            MemtestError::SeveralVirtioDevices { devices } => write!(
                f,
                "the PCI function has the virtio devices {}, and not one",
                devices.join(", ")
            ),
            MemtestError::VirtioDriverUnwritten(_) => {
                f.write_str("the virtio driver of the module does not take the device")
            }
        }
    }
}

impl Error for MemtestError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            MemtestError::NodeUnopened(source)
            | MemtestError::Mmap(source)
            | MemtestError::Munmap(source)
            | MemtestError::PciFunctionUnread(source)
            | MemtestError::VirtioDriverUnwritten(source) => Some(source),
            MemtestError::PatIndexUnknown(source) => Some(source),
            MemtestError::OtherDriver(source) => Some(source),
            MemtestError::VersionUnread(_)
            | MemtestError::Ioctl { .. }
            | MemtestError::EnginesMalformed
            | MemtestError::NoRenderOrComputeEngine
            | MemtestError::MemRegionsMalformed
            | MemtestError::NoVram
            | MemtestError::VramInstanceBeyondPlacements { .. }
            | MemtestError::OffsetBeyondMmap { .. }
            | MemtestError::PatternMissing
            | MemtestError::FirstPatternLost
            | MemtestError::PatternLostAfterBind { .. }
            | MemtestError::StoredDwordsMissing { .. }
            | MemtestError::PrivateMappingAccepted
            | MemtestError::QueueBanned { .. }
            | MemtestError::NoVirtioDevice
            | MemtestError::SeveralVirtioDevices { .. } => None,
        }
    }
}
