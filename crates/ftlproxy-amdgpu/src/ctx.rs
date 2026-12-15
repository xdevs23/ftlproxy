// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! Contexts (queues): `DRM_IOCTL_AMDGPU_CTX`.

use ftlproxy_core::walk::{DriverQueueState, Name, Visitor, VmRef, Walk};
use ftlproxy_uapi_amdgpu::{
    AMDGPU_CTX_OP_ALLOC_CTX, AMDGPU_CTX_OP_FREE_CTX, AMDGPU_CTX_OP_GET_STABLE_PSTATE,
    AMDGPU_CTX_OP_QUERY_STATE, AMDGPU_CTX_OP_QUERY_STATE2, AMDGPU_CTX_OP_SET_STABLE_PSTATE,
    AMDGPU_CTX_PRIORITY_HIGH, AMDGPU_CTX_PRIORITY_LOW, AMDGPU_CTX_PRIORITY_NORMAL,
    AMDGPU_CTX_PRIORITY_UNSET, AMDGPU_CTX_PRIORITY_VERY_HIGH, AMDGPU_CTX_PRIORITY_VERY_LOW,
    AMDGPU_CTX_STABLE_PSTATE_MIN_MCLK, AMDGPU_CTX_STABLE_PSTATE_MIN_SCLK,
    AMDGPU_CTX_STABLE_PSTATE_NONE, AMDGPU_CTX_STABLE_PSTATE_PEAK,
    AMDGPU_CTX_STABLE_PSTATE_STANDARD, DrmAmdgpuCtx, DrmAmdgpuCtxIn, DrmAmdgpuCtxOutBindgenTy1,
    DrmAmdgpuCtxOutBindgenTy2, DrmAmdgpuCtxOutBindgenTy3,
};
use ftlproxy_wire::Errno;

use crate::{Refusal, Use};

const PRIORITY_NORMAL: i32 = AMDGPU_CTX_PRIORITY_NORMAL.cast_signed();
const PRIORITY_HIGH: i32 = AMDGPU_CTX_PRIORITY_HIGH.cast_signed();
const PRIORITY_VERY_HIGH: i32 = AMDGPU_CTX_PRIORITY_VERY_HIGH.cast_signed();

// `amdgpu_ctx_free`, `amdgpu_ctx_query`, `amdgpu_ctx_query2`,
// `amdgpu_ctx_get_stable_pstate`/`amdgpu_ctx_set_stable_pstate` in
// drivers/gpu/drm/amd/amdgpu/amdgpu_ctx.c and `amdgpu_cs_parser_init`, `amdgpu_cs_dependencies`,
// `amdgpu_cs_wait_ioctl`, and `amdgpu_cs_get_fence` in drivers/gpu/drm/amd/amdgpu/amdgpu_cs.c of
// Linux 7.4-rc7 fail an unknown ctx_id with EINVAL, checked 2026-12-15.
pub(crate) const CTX_QUEUE: Name = Name::Queue {
    unknown: Errno::EINVAL,
};
pub(crate) const CLOSED_CTX_QUEUE: Name = Name::ClosedQueue {
    unknown: Errno::EINVAL,
};

struct CtxAllocOut;

impl Walk for CtxAllocOut {
    type Struct = DrmAmdgpuCtxOutBindgenTy1;

    fn walk<V: Visitor>(s: &mut DrmAmdgpuCtxOutBindgenTy1, v: &mut V) -> Result<(), V::Error> {
        v.scalar(&mut s.ctx_id)?;
        v.scalar(&mut s.pad)
    }
}

struct CtxStateOut;

impl Walk for CtxStateOut {
    type Struct = DrmAmdgpuCtxOutBindgenTy2;

    fn walk<V: Visitor>(s: &mut DrmAmdgpuCtxOutBindgenTy2, v: &mut V) -> Result<(), V::Error> {
        v.scalar(&mut s.flags)?;
        v.scalar(&mut s.hangs)?;
        v.scalar(&mut s.reset_status)
    }
}

struct CtxPstateOut;

impl Walk for CtxPstateOut {
    type Struct = DrmAmdgpuCtxOutBindgenTy3;

    fn walk<V: Visitor>(s: &mut DrmAmdgpuCtxOutBindgenTy3, v: &mut V) -> Result<(), V::Error> {
        v.scalar(&mut s.flags)?;
        v.scalar(&mut s.pad)
    }
}

pub(crate) struct Ctx;

impl Walk for Ctx {
    type Struct = DrmAmdgpuCtx;

    fn walk<V: Visitor>(s: &mut DrmAmdgpuCtx, v: &mut V) -> Result<(), V::Error> {
        let input: DrmAmdgpuCtxIn = *zerocopy::transmute_ref!(s);
        if !matches!(
            input.op,
            AMDGPU_CTX_OP_ALLOC_CTX
                | AMDGPU_CTX_OP_FREE_CTX
                | AMDGPU_CTX_OP_QUERY_STATE
                | AMDGPU_CTX_OP_QUERY_STATE2
                | AMDGPU_CTX_OP_GET_STABLE_PSTATE
                | AMDGPU_CTX_OP_SET_STABLE_PSTATE
        ) {
            return v.deny(&Refusal::UnknownValue);
        }
        v.uses(Use::CtxOp(input.op))?;
        match input.op {
            AMDGPU_CTX_OP_ALLOC_CTX => {
                if !matches!(
                    input.priority,
                    AMDGPU_CTX_PRIORITY_UNSET
                        | AMDGPU_CTX_PRIORITY_VERY_LOW
                        | AMDGPU_CTX_PRIORITY_LOW
                        | PRIORITY_NORMAL
                        | PRIORITY_HIGH
                        | PRIORITY_VERY_HIGH
                ) {
                    return v.deny(&Refusal::UnknownValue);
                }
                v.uses(Use::CtxPriority(input.priority))?;
                let out: &mut DrmAmdgpuCtxOutBindgenTy1 =
                    zerocopy::transmute_mut!(&mut s.bindgen_union_field[0]);
                let new = Name::NewQueue {
                    vm: VmRef::OfFile,
                    unknown: Errno::ENOENT,
                    state: DriverQueueState::new(0),
                };
                v.names(&mut out.ctx_id, new)?;
                v.returned::<CtxAllocOut>(out)?;
                let input_mut: &mut DrmAmdgpuCtxIn = zerocopy::transmute_mut!(s);
                v.scalar(&mut input_mut.op)?;
                v.must_be_zero(&input_mut.flags)?;
                v.must_be_zero(&input_mut.ctx_id)?;
                v.scalar(&mut input_mut.priority)
            }
            AMDGPU_CTX_OP_FREE_CTX => {
                let input_mut: &mut DrmAmdgpuCtxIn = zerocopy::transmute_mut!(s);
                v.scalar(&mut input_mut.op)?;
                v.must_be_zero(&input_mut.flags)?;
                v.names(&mut input_mut.ctx_id, CLOSED_CTX_QUEUE)?;
                v.must_be_zero(&input_mut.priority)
            }
            AMDGPU_CTX_OP_QUERY_STATE | AMDGPU_CTX_OP_QUERY_STATE2 => {
                let out: &mut DrmAmdgpuCtxOutBindgenTy2 = zerocopy::transmute_mut!(s);
                v.returned::<CtxStateOut>(out)?;
                let input_mut: &mut DrmAmdgpuCtxIn = zerocopy::transmute_mut!(s);
                v.scalar(&mut input_mut.op)?;
                v.must_be_zero(&input_mut.flags)?;
                v.names(&mut input_mut.ctx_id, CTX_QUEUE)?;
                v.must_be_zero(&input_mut.priority)
            }
            AMDGPU_CTX_OP_GET_STABLE_PSTATE => {
                let out: &mut DrmAmdgpuCtxOutBindgenTy3 =
                    zerocopy::transmute_mut!(&mut s.bindgen_union_field[0]);
                v.returned::<CtxPstateOut>(out)?;
                let input_mut: &mut DrmAmdgpuCtxIn = zerocopy::transmute_mut!(s);
                v.scalar(&mut input_mut.op)?;
                v.must_be_zero(&input_mut.flags)?;
                v.names(&mut input_mut.ctx_id, CTX_QUEUE)?;
                v.must_be_zero(&input_mut.priority)
            }
            AMDGPU_CTX_OP_SET_STABLE_PSTATE => {
                if !matches!(
                    input.flags,
                    AMDGPU_CTX_STABLE_PSTATE_NONE
                        | AMDGPU_CTX_STABLE_PSTATE_STANDARD
                        | AMDGPU_CTX_STABLE_PSTATE_MIN_SCLK
                        | AMDGPU_CTX_STABLE_PSTATE_MIN_MCLK
                        | AMDGPU_CTX_STABLE_PSTATE_PEAK
                ) {
                    return v.deny(&Refusal::UnknownValue);
                }
                v.mutates_session();
                let input_mut: &mut DrmAmdgpuCtxIn = zerocopy::transmute_mut!(s);
                v.scalar(&mut input_mut.op)?;
                v.scalar(&mut input_mut.flags)?;
                v.names(&mut input_mut.ctx_id, CTX_QUEUE)?;
                v.must_be_zero(&input_mut.priority)
            }
            _ => v.deny(&Refusal::UnknownValue),
        }
    }
}
