// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The implementation of [`Driver`] for [`Xe`]: the ioctls that the guest forwards, the guest
//! rewrites of xe query data, `GEM_MMAP_OFFSET`, `WAIT_USER_FENCE` and `EXEC_QUEUE_GET_PROPERTY`,
//! which the guest handles itself, and the objects for the memory of userptr binds.

use ftlproxy_core::driver::{Create, Driver, DriverState, FOREVER, GuestServices, Rewrite};
use ftlproxy_core::rewrite::ClockId;
use ftlproxy_core::walk::Operation;
use ftlproxy_uapi::narrow;
use ftlproxy_uapi_xe::{
    DRM_XE_DEVICE_QUERY_ENGINE_CYCLES, DRM_XE_DEVICE_QUERY_MEM_REGIONS,
    DRM_XE_EXEC_QUEUE_GET_PROPERTY_BAN, DRM_XE_GEM_CPU_CACHING_WB,
    DRM_XE_GEM_CREATE_FLAG_NO_COMPRESSION, DRM_XE_UFENCE_WAIT_FLAG_ABSTIME,
    DrmXeExecQueueGetProperty, DrmXeGemCreate, DrmXeGemMmapOffset, DrmXeWaitUserFence, XE_IOCTLS,
};
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::{ObjectId, QueueId};
use zerocopy::{FromBytes, Immutable, IntoBytes};

use crate::gem::SYSTEM_MEMORY;
use crate::nr::{
    DEVICE_QUERY, EXEC, EXEC_QUEUE_CREATE, EXEC_QUEUE_DESTROY, EXEC_QUEUE_GET_PROPERTY, GEM_CREATE,
    GEM_MMAP_OFFSET, VM_BIND, VM_CREATE, VM_DESTROY, WAIT_USER_FENCE,
};
use crate::rewrite::{self, Changes};
use crate::wait::condition;
use crate::{Xe, device_query};

/// A guest rewrite of xe.
pub struct GuestRewrite {
    /// The operation whose data it rewrites.
    pub operation: Operation,
    /// The rewrite.
    pub rewrite: Rewrite,
    /// The fields it changes.
    pub changes: Changes,
}

pub(crate) const FORWARDED: &[u32] = &[
    DEVICE_QUERY,
    GEM_CREATE,
    VM_CREATE,
    VM_DESTROY,
    VM_BIND,
    EXEC_QUEUE_CREATE,
    EXEC_QUEUE_DESTROY,
    EXEC,
];

fn memory_object_create_args(size: u64, flags: u32) -> DrmXeGemCreate {
    DrmXeGemCreate {
        size,
        placement: SYSTEM_MEMORY,
        flags,
        cpu_caching: narrow(DRM_XE_GEM_CPU_CACHING_WB),
        ..Default::default()
    }
}

fn mmap_offset(args: &mut DrmXeGemMmapOffset, guest: &mut dyn GuestServices) -> Result<(), Errno> {
    if args.extensions != 0 || args.reserved != [0; 2] || args.flags != 0 {
        return Err(Errno::EINVAL);
    }
    args.offset = guest.mmap_offset(args.handle)?;
    Ok(())
}

fn exec_queue_get_property(
    args: &mut DrmXeExecQueueGetProperty,
    guest: &mut dyn GuestServices,
) -> Result<(), Errno> {
    if args.extensions != 0 || args.reserved != [0; 2] {
        return Err(Errno::EINVAL);
    }
    let queue = QueueId::new(args.exec_queue_id).ok_or(Errno::ENOENT)?;
    let banned = guest.queue_banned(queue)?;
    if args.property != DRM_XE_EXEC_QUEUE_GET_PROPERTY_BAN {
        return Err(Errno::EINVAL);
    }
    args.value = u64::from(banned);
    Ok(())
}

fn wait_user_fence(
    args: &mut DrmXeWaitUserFence,
    guest: &mut dyn GuestServices,
) -> Result<(), Errno> {
    let condition = condition(args)?;
    let queue = QueueId::new(args.exec_queue_id);
    if let Some(queue) = queue {
        guest.check_queue(queue)?;
    }
    let absolute = u32::from(args.flags) & DRM_XE_UFENCE_WAIT_FLAG_ABSTIME != 0;
    let ticks = timeout_ticks(args.timeout, |timeout| guest.ticks(timeout, absolute));
    if args.timeout < 0 {
        args.timeout = i64::MAX;
    }
    let start = guest.clock(ClockId::Monotonic)?;
    let waited = guest.wait(args.addr, condition, queue, ticks);
    if !absolute {
        let end = guest.clock(ClockId::Monotonic)?;
        args.timeout = remaining(args.timeout, end.saturating_sub(start));
    }
    waited
}

fn timeout_ticks(timeout: i64, convert: impl FnOnce(i64) -> u64) -> u64 {
    match timeout {
        ..0 => FOREVER,
        0 => 0,
        _ => match convert(timeout) {
            0 => 1,
            ticks if ticks > FOREVER => FOREVER - 1,
            ticks => ticks,
        },
    }
}

fn remaining(timeout: i64, elapsed: u64) -> i64 {
    let elapsed = i64::try_from(elapsed).unwrap_or(i64::MAX);
    timeout.saturating_sub(elapsed).max(0)
}

/// Every guest rewrite of xe.
pub const REWRITES: &[GuestRewrite] = &[
    GuestRewrite {
        operation: device_query(DRM_XE_DEVICE_QUERY_MEM_REGIONS),
        rewrite: Rewrite::SystemMemory(rewrite::mem_regions),
        changes: rewrite::MEM_REGIONS_CHANGES,
    },
    GuestRewrite {
        operation: device_query(DRM_XE_DEVICE_QUERY_ENGINE_CYCLES),
        rewrite: Rewrite::Timed {
            pick: rewrite::engine_cycles_clock,
            apply: rewrite::engine_cycles,
        },
        changes: rewrite::ENGINE_CYCLES_CHANGES,
    },
];

/// What the device of a file did so far with the hint that an object never compresses, as the
/// [`DriverState`] of the file stores it.
///
/// The first create of a file that sends the hint finds out whether the device takes it, and
/// [`Xe::create_memory_object`] stores [`Compression::Taken`] or [`Compression::Refused`]. Every
/// later create of the file goes by that value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Compression {
    /// No create sent the hint yet. This is the state of a new file, the default [`DriverState`].
    #[default]
    Untried,
    /// The device takes the hint.
    Taken,
    /// The device fails a create with the hint.
    Refused,
}

const UNTRIED: u32 = 0;
const TAKEN: u32 = 1;
const REFUSED: u32 = 2;

impl From<Compression> for DriverState {
    fn from(compression: Compression) -> Self {
        match compression {
            Compression::Untried => DriverState::default(),
            Compression::Taken => DriverState(TAKEN),
            Compression::Refused => DriverState(REFUSED),
        }
    }
}

/// A [`DriverState`] whose word no [`Compression`] sets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnknownCompression(pub DriverState);

impl TryFrom<DriverState> for Compression {
    type Error = UnknownCompression;

    fn try_from(state: DriverState) -> Result<Self, UnknownCompression> {
        match state {
            DriverState(UNTRIED) => Ok(Compression::Untried),
            DriverState(TAKEN) => Ok(Compression::Taken),
            DriverState(REFUSED) => Ok(Compression::Refused),
            unknown => Err(UnknownCompression(unknown)),
        }
    }
}

impl Driver for Xe {
    fn commands(&self) -> &'static [Option<ftlproxy_uapi::Ioctl>] {
        &XE_IOCTLS
    }

    fn forwards(&self, nr: u32) -> bool {
        FORWARDED.contains(&nr)
    }

    fn local(
        &self,
        nr: u32,
        args: &mut [u8],
        guest: &mut dyn GuestServices,
    ) -> Option<Result<(), Errno>> {
        match nr {
            GEM_MMAP_OFFSET => Some(run_on_copy(args, |args| mmap_offset(args, guest))),
            WAIT_USER_FENCE => Some(run_on_copy(args, |args| wait_user_fence(args, guest))),
            EXEC_QUEUE_GET_PROPERTY => Some(run_on_copy(args, |args| {
                exec_queue_get_property(args, guest)
            })),
            _ => None,
        }
    }

    fn rewrite(&self, operation: Operation) -> Option<&'static Rewrite> {
        REWRITES
            .iter()
            .find(|rewrite| rewrite.operation == operation)
            .map(|rewrite| &rewrite.rewrite)
    }

    fn create_memory_object(
        &self,
        size: u64,
        state: &mut DriverState,
        create: &mut Create<'_>,
    ) -> Result<ObjectId, Errno> {
        let mut run = |flags| {
            let mut args = memory_object_create_args(size, flags);
            create(GEM_CREATE, args.as_mut_bytes())?;
            ObjectId::new(args.handle).ok_or(Errno::EIO)
        };
        let uncompressed = DRM_XE_GEM_CREATE_FLAG_NO_COMPRESSION;
        let compression =
            Compression::try_from(*state).map_err(|UnknownCompression(_)| Errno::EIO)?;
        match compression {
            Compression::Taken => run(uncompressed),
            Compression::Refused => run(0),
            Compression::Untried => {
                let (created, learned) = match run(uncompressed) {
                    Err(Errno::EOPNOTSUPP | Errno::EINVAL) => (run(0), Compression::Refused),
                    created => (created, Compression::Taken),
                };
                if created.is_ok() {
                    *state = learned.into();
                }
                created
            }
        }
    }
}

fn run_on_copy<T: FromBytes + IntoBytes + Immutable>(
    args: &mut [u8],
    run: impl FnOnce(&mut T) -> Result<(), Errno>,
) -> Result<(), Errno> {
    let mut copy = T::read_from_bytes(args).map_err(|_| Errno::EINVAL)?;
    let result = run(&mut copy);
    copy.write_to(args).map_err(|_| Errno::EINVAL)?;
    result
}

#[cfg(test)]
mod wait_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_state_of_a_new_file_is_a_hint_that_was_not_tried() {
        assert_eq!(
            Compression::try_from(DriverState::default()),
            Ok(Compression::Untried)
        );
        assert_eq!(
            DriverState::from(Compression::Untried),
            DriverState::default()
        );
    }

    #[test]
    fn the_state_of_a_file_keeps_what_the_device_did_with_the_hint() {
        for compression in [
            Compression::Untried,
            Compression::Taken,
            Compression::Refused,
        ] {
            let state = DriverState::from(compression);
            assert_eq!(Compression::try_from(state), Ok(compression));
        }
    }

    #[test]
    fn a_word_that_the_driver_never_sets_is_refused() {
        assert_eq!(
            Compression::try_from(DriverState(3)),
            Err(UnknownCompression(DriverState(3)))
        );
    }

    #[test]
    fn a_memory_object_of_a_file_whose_state_xe_never_wrote_is_not_created() {
        let mut never = |_: u32, _: &mut [u8]| unreachable!("the state fails before any create");
        assert_eq!(
            Xe.create_memory_object(4096, &mut DriverState(3), &mut never),
            Err(Errno::EIO)
        );
    }

    #[test]
    fn a_timeout_converts_as_xe_converts_it() {
        let never = |_| unreachable!("only a positive timeout converts");
        assert_eq!(timeout_ticks(-1, never), FOREVER);
        assert_eq!(timeout_ticks(0, never), 0);
        assert_eq!(timeout_ticks(1, |_| 0), 1, "a past deadline waits one tick");
        assert_eq!(timeout_ticks(1, |_| u64::MAX), FOREVER - 1);
        assert_eq!(timeout_ticks(1, |_| 40), 40);
    }

    #[test]
    fn a_relative_timeout_returns_what_was_left_of_it() {
        assert_eq!(remaining(100, 30), 70);
        assert_eq!(remaining(100, 300), 0);
        assert_eq!(remaining(i64::MAX, u64::MAX), 0);
    }
}
