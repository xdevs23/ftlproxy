// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_executor::io_error;
use ftlproxy_uapi_xe::{DRM_IOCTL_XE_DEVICE_QUERY, DrmXeDeviceQuery};
use ftlproxy_wire::session::Fence;
use ftlproxy_wire::{OutOfMemory, segment};
use zerocopy::{FromBytes, Immutable, IntoBytes};

use super::SelfTest;
use super::failure::{IoctlFailure, StepFailure};

pub(super) struct Called<T> {
    pub(super) args: T,
    pub(super) segments: Vec<Vec<u8>>,
    pub(super) fence: Option<Fence>,
}

pub(super) const NO_EXTENSIONS: &[u8] = &[];

impl SelfTest<'_> {
    pub(super) fn call<T: FromBytes + IntoBytes + Immutable>(
        &mut self,
        cmd: u32,
        args: &T,
        sent: &[&[u8]],
    ) -> Result<Called<T>, StepFailure> {
        self.run_ioctl(cmd, args, sent)
            .map_err(|source| StepFailure::Ioctl { cmd, source })
    }

    fn run_ioctl<T: FromBytes + IntoBytes + Immutable>(
        &mut self,
        cmd: u32,
        args: &T,
        sent: &[&[u8]],
    ) -> Result<Called<T>, IoctlFailure> {
        let mut segments = Vec::new();
        for bytes in sent {
            let len = u32::try_from(bytes.len()).map_err(IoctlFailure::SegmentLengthOutOfRange)?;
            segment::push(&mut segments, len)
                .map_err(|OutOfMemory| IoctlFailure::SegmentsUnallocated)?
                .copy_from_slice(bytes);
        }
        let nr = ftlproxy_uapi::ioc_nr(cmd);
        let executed =
            (self.session.call(nr, args.as_bytes(), &segments)).map_err(IoctlFailure::Refused)?;
        let mut returned =
            (executed.called.result).map_err(|errno| IoctlFailure::Failed(io_error(errno)))?;
        let segments = segment::Segments::new(&mut returned)
            .map(|segment| segment.map(|bytes| bytes.to_vec()))
            .collect::<Result<_, _>>()
            .map_err(IoctlFailure::SegmentsMalformed)?;
        let args = T::read_from_bytes(&executed.called.args).map_err(|_| {
            IoctlFailure::StructSizeWrong {
                expected: size_of::<T>(),
                got: executed.called.args.len(),
            }
        })?;
        Ok(Called {
            args,
            segments,
            fence: executed.fence,
        })
    }

    pub(super) fn query(&mut self, query: u32) -> Result<Vec<u8>, StepFailure> {
        let ask = DrmXeDeviceQuery {
            query,
            ..Default::default()
        };
        let size = self.call(DRM_IOCTL_XE_DEVICE_QUERY, &ask, &[])?.args.size;
        let data = DrmXeDeviceQuery { size, ..ask };
        let mut called = self.call(DRM_IOCTL_XE_DEVICE_QUERY, &data, &[])?;
        (called.segments.pop()).ok_or(StepFailure::QueryReplyEmpty { query })
    }
}
