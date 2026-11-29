// SPDX-License-Identifier: GPL-3.0-only

use std::fmt;
use std::time::{Duration, Instant};

use ftlproxy_core::drm::GemCloseArgs;
use ftlproxy_log::{Event, Log};
use ftlproxy_uapi::drm::DRM_IOCTL_GEM_CLOSE;
use ftlproxy_uapi::{narrow, narrow_u32, narrow_usize};
use ftlproxy_uapi_xe::{DRM_IOCTL_XE_GEM_CREATE, DRM_XE_GEM_CPU_CACHING_WC, DrmXeGemCreate};
use ftlproxy_wire::OutOfMemory;
use ftlproxy_wire::session::{ChangeList, ObjectId, Range};

use super::SelfTest;
use super::failure::{StepFailure, WireBuffer};
use super::ioctl::NO_EXTENSIONS;
use super::region::{Region, placement};

const SPEED_SIZE: u64 = 8 << 20;
const SPEED_LEN: u32 = const { narrow_u32(SPEED_SIZE) };
const SPEED_BYTES: usize = const { narrow_usize(SPEED_SIZE) };

pub(super) enum Found {
    NoRegion(Region),
    Speed {
        region: Region,
        path: TransferPath,
        write: Duration,
        read: Duration,
        changes: Duration,
    },
}

impl From<Found> for super::Found {
    fn from(found: Found) -> super::Found {
        super::Found::Speed(found)
    }
}

impl fmt::Display for Found {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Found::NoRegion(region) => write!(f, "the device has no {region}"),
            Found::Speed {
                region,
                path,
                write,
                read,
                changes,
            } => {
                let speed = |time: &Duration| u128::from(SPEED_SIZE) / time.as_micros().max(1);
                write!(f, "{SPEED_SIZE} bytes in {region} by {path}: ")?;
                write!(f, "write {write:?} ({} MB/s), ", speed(write))?;
                write!(f, "read {read:?} ({} MB/s), ", speed(read))?;
                write!(f, "read of changes {changes:?} ({} MB/s)", speed(changes))
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum TransferPath {
    CopyEngine,
    Cpu,
}

impl fmt::Display for TransferPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            TransferPath::CopyEngine => "copy engine",
            TransferPath::Cpu => "cpu",
        })
    }
}

impl SelfTest<'_> {
    pub(super) fn speed(&mut self, region: Region) -> Result<((), super::Found), StepFailure> {
        let Some(found) = self.region(region)? else {
            return Ok(((), Found::NoRegion(region).into()));
        };
        let create = DrmXeGemCreate {
            size: SPEED_SIZE,
            flags: region.flags(),
            placement: placement(&found)?,
            cpu_caching: const { narrow(DRM_XE_GEM_CPU_CACHING_WC) },
            ..Default::default()
        };
        let created = self.call(DRM_IOCTL_XE_GEM_CREATE, &create, &[NO_EXTENSIONS])?;
        let object = ObjectId::new(created.args.handle).ok_or(StepFailure::ObjectIdZero)?;
        let timed = self.transfers(object);
        let close = GemCloseArgs {
            handle: object.get(),
            pad: 0,
        };
        let _closed = self.call(DRM_IOCTL_GEM_CLOSE, &close, &[])?;
        let [write, read, changes] = timed?;
        let found = Found::Speed {
            region,
            path: self.transfer_path()?,
            write,
            read,
            changes,
        };
        Ok(((), found.into()))
    }

    fn transfers(&mut self, object: ObjectId) -> Result<[Duration; 3], StepFailure> {
        let whole = Range {
            object,
            offset: 0,
            len: SPEED_LEN,
        };
        let mut zeros = ChangeList::<Vec<u8>>::new();
        (zeros.push(object, 0, &vec![0; SPEED_BYTES]))
            .map_err(|OutOfMemory| StepFailure::OutOfMemory(WireBuffer::Change))?;
        (self.session.write(zeros.shared())).map_err(StepFailure::WriteRefused)?;
        let _untimed = (self.session.read(whole)).map_err(StepFailure::ReadRefused)?;
        let bytes: Vec<u8> = (1..=251).cycle().take(SPEED_BYTES).collect();
        let mut change = ChangeList::<Vec<u8>>::new();
        (change.push(object, 0, &bytes))
            .map_err(|OutOfMemory| StepFailure::OutOfMemory(WireBuffer::Change))?;
        let started = Instant::now();
        (self.session.write(change.shared())).map_err(StepFailure::WriteRefused)?;
        let write = started.elapsed();
        let started = Instant::now();
        let read_back = (self.session.read(whole)).map_err(StepFailure::ReadRefused)?;
        let read = started.elapsed();
        if read_back != bytes {
            return Err(StepFailure::ReadBackDiffers);
        }
        let started = Instant::now();
        let changes = self.read_changes(object, SPEED_LEN)?;
        let changes_time = started.elapsed();
        if let Some((offset, _)) = changes.first() {
            return Err(StepFailure::ChangeUnexpected { offset: *offset });
        }
        Ok([write, read, changes_time])
    }

    fn transfer_path(&self) -> Result<TransferPath, StepFailure> {
        let session = self.session.id().0;
        let records = Log::read(self.log.path()).map_err(StepFailure::LogUnread)?;
        let off = records.into_iter().find_map(|record| match record.event {
            Event::CopierOff {
                session: off,
                step,
                errno,
            } if off == session => Some((step, errno)),
            _ => None,
        });
        match off {
            None => Ok(TransferPath::CopyEngine),
            Some((None, _)) => Ok(TransferPath::Cpu),
            Some((Some(step), errno)) => Err(StepFailure::CopyEngineOff { step, errno }),
        }
    }
}
