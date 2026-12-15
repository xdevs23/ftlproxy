// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! Command submissions and fence waits: `CS`, `WAIT_CS` and `WAIT_FENCES`.

use ftlproxy_core::walk::{Dir, Name, RecordList, Signal, SubmittedWork, SyncUse, Visitor, Walk};
use ftlproxy_uapi::drm::{
    DRM_SYNCOBJ_WAIT_FLAGS_WAIT_ALL, DRM_SYNCOBJ_WAIT_FLAGS_WAIT_AVAILABLE,
    DRM_SYNCOBJ_WAIT_FLAGS_WAIT_DEADLINE, DRM_SYNCOBJ_WAIT_FLAGS_WAIT_FOR_SUBMIT,
};
use ftlproxy_uapi_amdgpu::{
    AMDGPU_CHUNK_ID_BO_HANDLES, AMDGPU_CHUNK_ID_CP_GFX_SHADOW, AMDGPU_CHUNK_ID_DEPENDENCIES,
    AMDGPU_CHUNK_ID_FENCE, AMDGPU_CHUNK_ID_IB, AMDGPU_CHUNK_ID_SCHEDULED_DEPENDENCIES,
    AMDGPU_CHUNK_ID_SYNCOBJ_IN, AMDGPU_CHUNK_ID_SYNCOBJ_OUT,
    AMDGPU_CHUNK_ID_SYNCOBJ_TIMELINE_SIGNAL, AMDGPU_CHUNK_ID_SYNCOBJ_TIMELINE_WAIT,
    AMDGPU_CS_CHUNK_CP_GFX_SHADOW_FLAGS_INIT_SHADOW, AMDGPU_IB_FLAG_CE,
    AMDGPU_IB_FLAG_EMIT_MEM_SYNC, AMDGPU_IB_FLAG_PREAMBLE, AMDGPU_IB_FLAG_PREEMPT,
    AMDGPU_IB_FLAG_RESET_GDS_MAX_WAVE_ID, AMDGPU_IB_FLAG_TC_WB_NOT_INVALIDATE,
    AMDGPU_IB_FLAGS_SECURE, DrmAmdgpuBoListIn, DrmAmdgpuCs, DrmAmdgpuCsChunk,
    DrmAmdgpuCsChunkCpGfxShadow, DrmAmdgpuCsChunkDep, DrmAmdgpuCsChunkFence, DrmAmdgpuCsChunkIb,
    DrmAmdgpuCsChunkSem, DrmAmdgpuCsChunkSyncobj, DrmAmdgpuCsIn, DrmAmdgpuCsOut, DrmAmdgpuFence,
    DrmAmdgpuWaitCs, DrmAmdgpuWaitCsIn, DrmAmdgpuWaitCsOut, DrmAmdgpuWaitFences,
    DrmAmdgpuWaitFencesIn, DrmAmdgpuWaitFencesOut,
};
use ftlproxy_wire::Errno;

use crate::bo_list::BoListInChunk;
use crate::ctx::CTX_QUEUE;
use crate::{Refusal, Use, engine_class, flags_u32, is_valid_ip_type};

const KNOWN_IB_FLAGS: u32 = AMDGPU_IB_FLAG_CE
    | AMDGPU_IB_FLAG_PREAMBLE
    | AMDGPU_IB_FLAG_PREEMPT
    | AMDGPU_IB_FLAG_TC_WB_NOT_INVALIDATE
    | AMDGPU_IB_FLAG_RESET_GDS_MAX_WAVE_ID
    | AMDGPU_IB_FLAGS_SECURE
    | AMDGPU_IB_FLAG_EMIT_MEM_SYNC;

const KNOWN_SYNCOBJ_WAIT_FLAGS: u32 = DRM_SYNCOBJ_WAIT_FLAGS_WAIT_ALL
    | DRM_SYNCOBJ_WAIT_FLAGS_WAIT_FOR_SUBMIT
    | DRM_SYNCOBJ_WAIT_FLAGS_WAIT_AVAILABLE
    | DRM_SYNCOBJ_WAIT_FLAGS_WAIT_DEADLINE;

const SYNCOBJ_ENTRY_DWORDS: u32 = 4;
const _: () = assert!(SYNCOBJ_ENTRY_DWORDS as usize * 4 == size_of::<DrmAmdgpuCsChunkSyncobj>());

fn exact_count<T>(byte_len: u32) -> Option<u32> {
    let entry_size = u32::try_from(size_of::<T>()).ok()?;
    if byte_len == 0 || !byte_len.is_multiple_of(entry_size) {
        return None;
    }
    Some(byte_len / entry_size)
}

fn exact_one<T>(byte_len: u32) -> bool {
    usize::try_from(byte_len).ok() == Some(size_of::<T>())
}

struct CsOut;

impl Walk for CsOut {
    type Struct = DrmAmdgpuCsOut;

    fn walk<V: Visitor>(s: &mut DrmAmdgpuCsOut, v: &mut V) -> Result<(), V::Error> {
        v.scalar(&mut s.handle)
    }
}

pub(crate) struct Cs;

impl Walk for Cs {
    type Struct = DrmAmdgpuCs;

    fn walk<V: Visitor>(s: &mut DrmAmdgpuCs, v: &mut V) -> Result<(), V::Error> {
        let out: &mut DrmAmdgpuCsOut = zerocopy::transmute_mut!(&mut s.bindgen_union_field[0]);
        v.returned::<CsOut>(out)?;
        let input: &mut DrmAmdgpuCsIn = zerocopy::transmute_mut!(s);
        v.must_be_zero(&input.flags)?;
        let ctx_id = input.ctx_id;
        let queue = v.queue(ctx_id, Errno::EINVAL)?;
        v.names(&mut input.ctx_id, CTX_QUEUE)?;
        v.scalar(&mut input.bo_list_handle)?;
        let submitted = SubmittedWork::Exec {
            queue: ctx_id,
            completion: queue.map(|queue| queue.completion),
            writes_user_fences: Some(false),
        };
        v.record_list::<CsChunks>(&mut input.chunks, &mut input.num_chunks, submitted)
    }
}

struct CsChunkIb;

impl Walk for CsChunkIb {
    type Struct = DrmAmdgpuCsChunkIb;

    fn walk<V: Visitor>(s: &mut DrmAmdgpuCsChunkIb, v: &mut V) -> Result<(), V::Error> {
        v.reserved(&s.pad)?;
        flags_u32(v, &mut s.flags, KNOWN_IB_FLAGS, Use::IbFlag)?;
        v.scalar(&mut s.va_start)?;
        v.scalar(&mut s.ib_bytes)?;
        if !is_valid_ip_type(s.ip_type) {
            return v.deny(&Refusal::UnknownIpType);
        }
        v.placement(engine_class(s.ip_type))?;
        v.scalar(&mut s.ip_type)?;
        v.scalar(&mut s.ip_instance)?;
        v.scalar(&mut s.ring)
    }
}

struct CsChunkDep;

impl Walk for CsChunkDep {
    type Struct = DrmAmdgpuCsChunkDep;

    fn walk<V: Visitor>(s: &mut DrmAmdgpuCsChunkDep, v: &mut V) -> Result<(), V::Error> {
        if !is_valid_ip_type(s.ip_type) {
            return v.deny(&Refusal::UnknownIpType);
        }
        v.scalar(&mut s.ip_type)?;
        v.scalar(&mut s.ip_instance)?;
        v.scalar(&mut s.ring)?;
        v.names(&mut s.ctx_id, CTX_QUEUE)?;
        v.scalar(&mut s.handle)
    }
}

struct CsChunkFence;

impl Walk for CsChunkFence {
    type Struct = DrmAmdgpuCsChunkFence;

    fn walk<V: Visitor>(s: &mut DrmAmdgpuCsChunkFence, v: &mut V) -> Result<(), V::Error> {
        v.names(&mut s.handle, Name::Object)?;
        v.scalar(&mut s.offset)
    }
}

struct CsChunkCpGfxShadow;

impl Walk for CsChunkCpGfxShadow {
    type Struct = DrmAmdgpuCsChunkCpGfxShadow;

    fn walk<V: Visitor>(s: &mut DrmAmdgpuCsChunkCpGfxShadow, v: &mut V) -> Result<(), V::Error> {
        if s.flags & !u64::from(AMDGPU_CS_CHUNK_CP_GFX_SHADOW_FLAGS_INIT_SHADOW) != 0 {
            return v.deny(&Refusal::UnknownFlag);
        }
        v.scalar(&mut s.shadow_va)?;
        v.scalar(&mut s.csa_va)?;
        v.scalar(&mut s.gds_va)?;
        v.scalar(&mut s.flags)
    }
}

struct CsChunkSemWait;

impl Walk for CsChunkSemWait {
    type Struct = DrmAmdgpuCsChunkSem;

    fn walk<V: Visitor>(s: &mut DrmAmdgpuCsChunkSem, v: &mut V) -> Result<(), V::Error> {
        v.syncobj(&mut s.handle, None, SyncUse::Wait)
    }
}

struct CsChunkSemSignal;

impl Walk for CsChunkSemSignal {
    type Struct = DrmAmdgpuCsChunkSem;

    fn walk<V: Visitor>(s: &mut DrmAmdgpuCsChunkSem, v: &mut V) -> Result<(), V::Error> {
        v.syncobj(&mut s.handle, None, SyncUse::Signal)
    }
}

struct CsChunkSyncobjWait;

impl Walk for CsChunkSyncobjWait {
    type Struct = DrmAmdgpuCsChunkSyncobj;

    fn walk<V: Visitor>(s: &mut DrmAmdgpuCsChunkSyncobj, v: &mut V) -> Result<(), V::Error> {
        if s.flags & !KNOWN_SYNCOBJ_WAIT_FLAGS != 0 {
            return v.deny(&Refusal::UnknownFlag);
        }
        v.scalar(&mut s.flags)?;
        if s.point == 0 {
            v.syncobj(&mut s.handle, None, SyncUse::Wait)?;
            v.scalar(&mut s.point)
        } else {
            v.syncobj(&mut s.handle, Some(&mut s.point), SyncUse::Wait)
        }
    }
}

struct CsChunkSyncobjSignal;

impl Walk for CsChunkSyncobjSignal {
    type Struct = DrmAmdgpuCsChunkSyncobj;

    fn walk<V: Visitor>(s: &mut DrmAmdgpuCsChunkSyncobj, v: &mut V) -> Result<(), V::Error> {
        v.scalar(&mut s.flags)?;
        if s.point == 0 {
            v.syncobj(&mut s.handle, None, SyncUse::Signal)?;
            v.scalar(&mut s.point)
        } else {
            v.syncobj(&mut s.handle, Some(&mut s.point), SyncUse::Signal)
        }
    }
}

/// The chunk record list of `DRM_IOCTL_AMDGPU_CS`.
pub struct CsChunks;

impl RecordList for CsChunks {
    type Record = DrmAmdgpuCsChunk;
    type WaitEntry = DrmAmdgpuCsChunkSyncobj;
    type SignalEntry = DrmAmdgpuCsChunkSyncobj;

    fn is_sync(record: &DrmAmdgpuCsChunk) -> bool {
        matches!(
            record.chunk_id,
            AMDGPU_CHUNK_ID_SYNCOBJ_IN
                | AMDGPU_CHUNK_ID_SYNCOBJ_OUT
                | AMDGPU_CHUNK_ID_SYNCOBJ_TIMELINE_WAIT
                | AMDGPU_CHUNK_ID_SYNCOBJ_TIMELINE_SIGNAL
        )
    }

    fn walk_record<V: Visitor>(
        record: &mut DrmAmdgpuCsChunk,
        v: &mut V,
        _: SubmittedWork,
    ) -> Result<(), V::Error> {
        if !matches!(
            record.chunk_id,
            AMDGPU_CHUNK_ID_IB
                | AMDGPU_CHUNK_ID_FENCE
                | AMDGPU_CHUNK_ID_DEPENDENCIES
                | AMDGPU_CHUNK_ID_SYNCOBJ_IN
                | AMDGPU_CHUNK_ID_SYNCOBJ_OUT
                | AMDGPU_CHUNK_ID_BO_HANDLES
                | AMDGPU_CHUNK_ID_SCHEDULED_DEPENDENCIES
                | AMDGPU_CHUNK_ID_SYNCOBJ_TIMELINE_WAIT
                | AMDGPU_CHUNK_ID_SYNCOBJ_TIMELINE_SIGNAL
                | AMDGPU_CHUNK_ID_CP_GFX_SHADOW
        ) {
            return v.deny(&Refusal::UnknownChunk);
        }
        v.uses(Use::CsChunk(record.chunk_id))?;
        v.scalar(&mut record.chunk_id)?;
        let Some(byte_len) = record.length_dw.checked_mul(4).filter(|&len| len != 0) else {
            return v.deny(&Refusal::ChunkLength);
        };
        v.scalar(&mut record.length_dw)?;
        match record.chunk_id {
            AMDGPU_CHUNK_ID_IB if exact_one::<DrmAmdgpuCsChunkIb>(byte_len) => {
                v.array::<CsChunkIb>(&mut record.chunk_data, 1, Dir::In)
            }
            AMDGPU_CHUNK_ID_BO_HANDLES if exact_one::<DrmAmdgpuBoListIn>(byte_len) => {
                v.array::<BoListInChunk>(&mut record.chunk_data, 1, Dir::In)
            }
            AMDGPU_CHUNK_ID_DEPENDENCIES | AMDGPU_CHUNK_ID_SCHEDULED_DEPENDENCIES => {
                let Some(count) = exact_count::<DrmAmdgpuCsChunkDep>(byte_len) else {
                    return v.deny(&Refusal::ChunkLength);
                };
                v.array::<CsChunkDep>(&mut record.chunk_data, count, Dir::In)
            }
            AMDGPU_CHUNK_ID_FENCE if exact_one::<DrmAmdgpuCsChunkFence>(byte_len) => {
                v.array::<CsChunkFence>(&mut record.chunk_data, 1, Dir::In)
            }
            AMDGPU_CHUNK_ID_CP_GFX_SHADOW if exact_one::<DrmAmdgpuCsChunkCpGfxShadow>(byte_len) => {
                v.array::<CsChunkCpGfxShadow>(&mut record.chunk_data, 1, Dir::In)
            }
            AMDGPU_CHUNK_ID_SYNCOBJ_IN => {
                let Some(count) = exact_count::<DrmAmdgpuCsChunkSem>(byte_len) else {
                    return v.deny(&Refusal::ChunkLength);
                };
                v.array::<CsChunkSemWait>(&mut record.chunk_data, count, Dir::In)
            }
            AMDGPU_CHUNK_ID_SYNCOBJ_OUT => {
                let Some(count) = exact_count::<DrmAmdgpuCsChunkSem>(byte_len) else {
                    return v.deny(&Refusal::ChunkLength);
                };
                v.array::<CsChunkSemSignal>(&mut record.chunk_data, count, Dir::In)
            }
            AMDGPU_CHUNK_ID_SYNCOBJ_TIMELINE_WAIT => {
                let Some(count) = exact_count::<DrmAmdgpuCsChunkSyncobj>(byte_len) else {
                    return v.deny(&Refusal::ChunkLength);
                };
                v.array::<CsChunkSyncobjWait>(&mut record.chunk_data, count, Dir::In)
            }
            AMDGPU_CHUNK_ID_SYNCOBJ_TIMELINE_SIGNAL => {
                let Some(count) = exact_count::<DrmAmdgpuCsChunkSyncobj>(byte_len) else {
                    return v.deny(&Refusal::ChunkLength);
                };
                v.array::<CsChunkSyncobjSignal>(&mut record.chunk_data, count, Dir::In)
            }
            _ => v.deny(&Refusal::ChunkLength),
        }
    }

    fn payload_ptr(record: &mut DrmAmdgpuCsChunk) -> &mut u64 {
        &mut record.chunk_data
    }

    fn wait_record(count: u32) -> DrmAmdgpuCsChunk {
        DrmAmdgpuCsChunk {
            chunk_id: AMDGPU_CHUNK_ID_SYNCOBJ_TIMELINE_WAIT,
            length_dw: count.saturating_mul(SYNCOBJ_ENTRY_DWORDS),
            chunk_data: 0,
        }
    }

    fn wait_entry(queue: u32, point: u64) -> DrmAmdgpuCsChunkSyncobj {
        DrmAmdgpuCsChunkSyncobj {
            handle: queue,
            flags: 0,
            point,
        }
    }

    fn signal_record(signal: Signal) -> (DrmAmdgpuCsChunk, DrmAmdgpuCsChunkSyncobj) {
        let (handle, point) = match signal {
            Signal::Timeline { handle, point } => (handle, point),
            Signal::UserFence { value, .. } => (0, value),
        };
        (
            DrmAmdgpuCsChunk {
                chunk_id: AMDGPU_CHUNK_ID_SYNCOBJ_TIMELINE_SIGNAL,
                length_dw: SYNCOBJ_ENTRY_DWORDS,
                chunk_data: 0,
            },
            DrmAmdgpuCsChunkSyncobj {
                handle,
                flags: 0,
                point,
            },
        )
    }
}

struct WaitCsOut;

impl Walk for WaitCsOut {
    type Struct = DrmAmdgpuWaitCsOut;

    fn walk<V: Visitor>(s: &mut DrmAmdgpuWaitCsOut, v: &mut V) -> Result<(), V::Error> {
        v.scalar(&mut s.status)
    }
}

pub(crate) struct WaitCs;

impl Walk for WaitCs {
    type Struct = DrmAmdgpuWaitCs;

    fn walk<V: Visitor>(s: &mut DrmAmdgpuWaitCs, v: &mut V) -> Result<(), V::Error> {
        let out: &mut DrmAmdgpuWaitCsOut = zerocopy::transmute_mut!(&mut s.bindgen_union_field[0]);
        v.returned::<WaitCsOut>(out)?;
        let input: &mut DrmAmdgpuWaitCsIn = zerocopy::transmute_mut!(s);
        if !is_valid_ip_type(input.ip_type) {
            return v.deny(&Refusal::UnknownIpType);
        }
        v.scalar(&mut input.handle)?;
        v.deadline(&mut input.timeout)?;
        v.scalar(&mut input.ip_type)?;
        v.scalar(&mut input.ip_instance)?;
        v.scalar(&mut input.ring)?;
        v.names(&mut input.ctx_id, CTX_QUEUE)
    }
}

struct AmdgpuFence;

impl Walk for AmdgpuFence {
    type Struct = DrmAmdgpuFence;

    fn walk<V: Visitor>(s: &mut DrmAmdgpuFence, v: &mut V) -> Result<(), V::Error> {
        if !is_valid_ip_type(s.ip_type) {
            return v.deny(&Refusal::UnknownIpType);
        }
        v.names(&mut s.ctx_id, CTX_QUEUE)?;
        v.scalar(&mut s.ip_type)?;
        v.scalar(&mut s.ip_instance)?;
        v.scalar(&mut s.ring)?;
        v.scalar(&mut s.seq_no)
    }
}

struct WaitFencesOut;

impl Walk for WaitFencesOut {
    type Struct = DrmAmdgpuWaitFencesOut;

    fn walk<V: Visitor>(s: &mut DrmAmdgpuWaitFencesOut, v: &mut V) -> Result<(), V::Error> {
        v.scalar(&mut s.status)?;
        v.scalar(&mut s.first_signaled)
    }
}

pub(crate) struct WaitFences;

impl Walk for WaitFences {
    type Struct = DrmAmdgpuWaitFences;

    fn walk<V: Visitor>(s: &mut DrmAmdgpuWaitFences, v: &mut V) -> Result<(), V::Error> {
        let out: &mut DrmAmdgpuWaitFencesOut =
            zerocopy::transmute_mut!(&mut s.bindgen_union_field[0]);
        v.returned::<WaitFencesOut>(out)?;
        let input: &mut DrmAmdgpuWaitFencesIn = zerocopy::transmute_mut!(s);
        if input.wait_all > 1 {
            return v.deny(&Refusal::UnknownValue);
        }
        v.array::<AmdgpuFence>(&mut input.fences, input.fence_count, Dir::In)?;
        v.scalar(&mut input.fence_count)?;
        v.scalar(&mut input.wait_all)?;
        v.deadline(&mut input.timeout_ns)
    }
}
