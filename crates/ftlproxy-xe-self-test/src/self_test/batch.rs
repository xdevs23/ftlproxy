// SPDX-License-Identifier: GPL-3.0-only

use std::fmt;

use ftlproxy_core::walk::Signal;
use ftlproxy_executor::io_error;
use ftlproxy_uapi::narrow_u32;
use ftlproxy_uapi_xe::{DRM_IOCTL_XE_EXEC, DrmXeExec};
use ftlproxy_wire::OutOfMemory;
use ftlproxy_wire::session::{
    ChangeList, Changes, Compare, Fence, ObjectId, QueueId, Range, RangeList, SessionEvent, Watch,
    WatchId,
};
use ftlproxy_xe::sync::Sync;
use ftlproxy_xe_host::commands::{MI_BATCH_BUFFER_END, MI_NOOP, store_data_imm};
use zerocopy::{FromBytes, IntoBytes};

use super::failure::{ReadBackPlace, StepFailure, WireBuffer};
use super::found::hex_list;
use super::{DONE, FENCE, SIZE, STORED, STORED_AT, SelfTest, VALUE, WATCH};

const SIZE_LEN: u32 = const { narrow_u32(SIZE) };
const BATCH_END_PADDED_TO_QWORDS: [u32; 2] = [MI_BATCH_BUFFER_END, MI_NOOP];

pub(super) enum Found {
    Batch {
        at: u64,
        len: usize,
        targets: Vec<u64>,
    },
    Watching,
    Submitted(Fence),
    Completed(Fence),
    NotBanned(QueueId),
    Stored(u32),
    Changed(Vec<(u64, usize)>),
}

impl From<Found> for super::Found {
    fn from(found: Found) -> super::Found {
        super::Found::Batch(found)
    }
}

impl fmt::Display for Found {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Found::Batch { at, len, targets } => {
                write!(
                    f,
                    "{len} bytes at offset {at} store {VALUE:#x} to {}",
                    hex_list(targets)
                )
            }
            Found::Watching => write!(f, "watch {WATCH} on offset {FENCE} for {DONE:#x}"),
            Found::Submitted(fence) => write!(f, "point {} of queue {}", fence.point, fence.queue),
            Found::Completed(fence) => {
                write!(f, "point {} signalled and watch {WATCH} fired", fence.point)
            }
            Found::NotBanned(queue) => write!(f, "queue {queue} is not banned"),
            Found::Stored(stored) => write!(f, "offset {STORED} holds {stored:#x}"),
            Found::Changed(changes) => {
                f.write_str("changed:")?;
                for (index, (at, len)) in changes.iter().enumerate() {
                    let separator = if index == 0 { " " } else { ", " };
                    write!(f, "{separator}{at}+{len}")?;
                }
                Ok(())
            }
        }
    }
}

impl SelfTest<'_> {
    pub(super) fn watch(
        &mut self,
        object: ObjectId,
        queue: QueueId,
    ) -> Result<((), super::Found), StepFailure> {
        let watch = Watch {
            watch: WATCH,
            object,
            offset: FENCE,
            value: DONE,
            mask: u64::MAX,
            compare: Compare::Equal,
            queue: Some(queue),
        };
        self.session
            .watch(watch)
            .map_err(StepFailure::WatchRefused)?;
        Ok(((), Found::Watching.into()))
    }

    pub(super) fn ban(&mut self, queue: QueueId) -> Result<((), super::Found), StepFailure> {
        let banned = ftlproxy_xe_host::queue::banned(queue.0.get(), |cmd, ban| {
            *ban = self.call(cmd, ban, &[])?.args;
            Ok(())
        })?;
        if banned {
            return Err(StepFailure::QueueBanned(queue));
        }
        Ok(((), Found::NotBanned(queue).into()))
    }

    pub(super) fn batch(
        &mut self,
        object: ObjectId,
        at: u64,
        targets: &[u64],
    ) -> Result<((), super::Found), StepFailure> {
        let mut dwords: Vec<u32> = (targets.iter())
            .flat_map(|target| store_data_imm(*target, VALUE))
            .collect();
        dwords.extend(BATCH_END_PADDED_TO_QWORDS);
        let len = dwords.as_bytes().len();
        let mut batch = ChangeList::<Vec<u8>>::new();
        (batch.push(object, at, dwords.as_bytes()))
            .map_err(|OutOfMemory| StepFailure::OutOfMemory(WireBuffer::Batch))?;
        (self.session.write(batch.shared())).map_err(StepFailure::WriteRefused)?;
        let targets = targets.to_vec();
        Ok(((), Found::Batch { at, len, targets }.into()))
    }

    pub(super) fn exec(
        &mut self,
        queue: QueueId,
        address: u64,
        user_fence: Option<u64>,
    ) -> Result<(Fence, super::Found), StepFailure> {
        let exec = DrmXeExec {
            exec_queue_id: queue.0.get(),
            num_syncs: u32::from(user_fence.is_some()),
            address,
            num_batch_buffer: 1,
            ..Default::default()
        };
        let fence =
            user_fence.map(|addr| Sync::signal_entry(Signal::UserFence { addr, value: DONE }));
        let syncs: Vec<&[u8]> = fence.iter().map(IntoBytes::as_bytes).collect();
        let called = self.call(DRM_IOCTL_XE_EXEC, &exec, &syncs)?;
        let fence = called.fence.ok_or(StepFailure::ExecWithoutPoint)?;
        Ok((fence, Found::Submitted(fence).into()))
    }

    pub(super) fn completion(&mut self, fence: Fence) -> Result<((), super::Found), StepFailure> {
        self.wait(fence, Some(WATCH))?;
        Ok(((), Found::Completed(fence).into()))
    }

    pub(super) fn wait(&mut self, fence: Fence, watch: Option<WatchId>) -> Result<(), StepFailure> {
        let (mut signalled, mut fired) = (false, watch.is_none());
        while !(signalled && fired) {
            match self.events.recv().map_err(StepFailure::EventsEnded)? {
                SessionEvent::FenceSignalled(point) => {
                    signalled |= point.queue == fence.queue && point.point >= fence.point;
                }
                SessionEvent::WatchFired { watch: id, result } if Some(id) == watch => {
                    result.map_err(|errno| StepFailure::WatchFailed(io_error(errno)))?;
                    fired = true;
                }
                SessionEvent::WatchFired { watch, .. } => {
                    return Err(StepFailure::WatchUnexpected(watch));
                }
                SessionEvent::Lost(errno) => {
                    return Err(StepFailure::SessionLost(io_error(errno)));
                }
                SessionEvent::TimelineSignalled { .. } | SessionEvent::QueueBanned(_) => {}
            }
        }
        Ok(())
    }

    pub(super) fn stored(&mut self, object: ObjectId) -> Result<((), super::Found), StepFailure> {
        let read = Range {
            object,
            offset: STORED,
            len: u32::BITS / u8::BITS,
        };
        let bytes = (self.session.read(read)).map_err(StepFailure::ReadRefused)?;
        let stored = u32::read_from_bytes(&bytes)
            .map_err(|_| StepFailure::StoredReadLengthWrong { got: bytes.len() })?;
        if stored != VALUE {
            return Err(StepFailure::ValueMismatch {
                place: ReadBackPlace::Object,
                offset: STORED_AT,
                found: stored.into(),
                expected: VALUE.into(),
            });
        }
        Ok(((), Found::Stored(stored).into()))
    }

    pub(super) fn read_changes(
        &mut self,
        object: ObjectId,
        len: u32,
    ) -> Result<Vec<(u64, Vec<u8>)>, StepFailure> {
        let mut ranges = RangeList::<Vec<u8>>::new();
        let range = Range {
            object,
            offset: 0,
            len,
        };
        ranges
            .push(range)
            .map_err(|OutOfMemory| StepFailure::OutOfMemory(WireBuffer::Range))?;
        let list = (self.session.read_changed(ranges.shared()))
            .map_err(StepFailure::ReadChangedRefused)?;
        Changes::new(&list)
            .map(|change| change.map(|change| (change.offset, change.bytes.to_vec())))
            .collect::<Result<_, _>>()
            .map_err(StepFailure::ChangesMalformed)
    }

    pub(super) fn changes(&mut self, object: ObjectId) -> Result<((), super::Found), StepFailure> {
        let changes = self.read_changes(object, SIZE_LEN)?;
        let ranges: Vec<(u64, usize)> = (changes.iter())
            .map(|(at, bytes)| (*at, bytes.len()))
            .collect();
        let value_at = |offset: u64, len: usize| {
            changes.iter().find_map(|(at, bytes)| {
                let start = usize::try_from(offset.checked_sub(*at)?).ok()?;
                bytes.get(start..start + len).map(<[u8]>::to_vec)
            })
        };
        if value_at(STORED, size_of::<u32>()) != Some(VALUE.to_ne_bytes().to_vec()) {
            return Err(StepFailure::ChangeMissing {
                offset: STORED,
                expected: VALUE.into(),
                changes: ranges,
            });
        }
        if value_at(FENCE, size_of::<u64>()) != Some(DONE.to_ne_bytes().to_vec()) {
            return Err(StepFailure::ChangeMissing {
                offset: FENCE,
                expected: DONE,
                changes: ranges,
            });
        }
        Ok(((), Found::Changed(ranges).into()))
    }
}
