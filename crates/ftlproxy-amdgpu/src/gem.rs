// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! Buffer objects: `GEM_CREATE`, `GEM_METADATA`, `GEM_WAIT_IDLE` and `GEM_OP`.

use ftlproxy_core::walk::{Dir, Name, Residence, Visitor, VmRef, Walk};
use ftlproxy_uapi_amdgpu::{
    AMDGPU_GEM_CREATE_COHERENT, AMDGPU_GEM_CREATE_CP_MQD_GFX9,
    AMDGPU_GEM_CREATE_CPU_ACCESS_REQUIRED, AMDGPU_GEM_CREATE_CPU_GTT_USWC,
    AMDGPU_GEM_CREATE_DISCARDABLE, AMDGPU_GEM_CREATE_ENCRYPTED, AMDGPU_GEM_CREATE_EXPLICIT_SYNC,
    AMDGPU_GEM_CREATE_EXT_COHERENT, AMDGPU_GEM_CREATE_GFX12_DCC, AMDGPU_GEM_CREATE_NO_CPU_ACCESS,
    AMDGPU_GEM_CREATE_PREEMPTIBLE, AMDGPU_GEM_CREATE_UNCACHED, AMDGPU_GEM_CREATE_VM_ALWAYS_VALID,
    AMDGPU_GEM_CREATE_VRAM_CLEARED, AMDGPU_GEM_CREATE_VRAM_CONTIGUOUS,
    AMDGPU_GEM_CREATE_VRAM_WIPE_ON_RELEASE, AMDGPU_GEM_DOMAIN_MASK,
    AMDGPU_GEM_METADATA_OP_GET_METADATA, AMDGPU_GEM_METADATA_OP_SET_METADATA,
    AMDGPU_GEM_OP_GET_GEM_CREATE_INFO, AMDGPU_GEM_OP_SET_PLACEMENT, DrmAmdgpuGemCreate,
    DrmAmdgpuGemCreateIn, DrmAmdgpuGemCreateOut, DrmAmdgpuGemMetadata, DrmAmdgpuGemOp,
    DrmAmdgpuGemWaitIdle, DrmAmdgpuGemWaitIdleIn, DrmAmdgpuGemWaitIdleOut,
};
use ftlproxy_wire::Errno;

use crate::{Refusal, Use, report_bits_u64};

const KNOWN_DOMAINS: u64 = AMDGPU_GEM_DOMAIN_MASK as u64;

const KNOWN_CREATE_FLAGS: u64 = (AMDGPU_GEM_CREATE_CPU_ACCESS_REQUIRED
    | AMDGPU_GEM_CREATE_NO_CPU_ACCESS
    | AMDGPU_GEM_CREATE_CPU_GTT_USWC
    | AMDGPU_GEM_CREATE_VRAM_CLEARED
    | AMDGPU_GEM_CREATE_VRAM_CONTIGUOUS
    | AMDGPU_GEM_CREATE_VM_ALWAYS_VALID
    | AMDGPU_GEM_CREATE_EXPLICIT_SYNC
    | AMDGPU_GEM_CREATE_CP_MQD_GFX9
    | AMDGPU_GEM_CREATE_VRAM_WIPE_ON_RELEASE
    | AMDGPU_GEM_CREATE_ENCRYPTED
    | AMDGPU_GEM_CREATE_PREEMPTIBLE
    | AMDGPU_GEM_CREATE_DISCARDABLE
    | AMDGPU_GEM_CREATE_COHERENT
    | AMDGPU_GEM_CREATE_UNCACHED
    | AMDGPU_GEM_CREATE_EXT_COHERENT
    | AMDGPU_GEM_CREATE_GFX12_DCC) as u64;

const MAX_METADATA_BYTES: u32 = 256;
const _: () = assert!(MAX_METADATA_BYTES as usize == 64 * size_of::<u32>());

const GPU_PAGE_SIZE: u64 = 4096;

const GEM_CREATE_IN_SIZE: u32 = 32;
const _: () = assert!(GEM_CREATE_IN_SIZE as usize == size_of::<DrmAmdgpuGemCreateIn>());

/// Where the forwarder stores the object that `create` creates: on the host, so `amdgpu` works
/// cleanly under both `Mirrored` and `Direct` residency until direct guest-RAM userptr residency
/// is wired.
#[must_use]
pub const fn residence(_create: &DrmAmdgpuGemCreateIn) -> Residence {
    Residence::Host
}

struct GemCreateOut;

impl Walk for GemCreateOut {
    type Struct = DrmAmdgpuGemCreateOut;

    fn walk<V: Visitor>(s: &mut DrmAmdgpuGemCreateOut, v: &mut V) -> Result<(), V::Error> {
        v.scalar(&mut s.handle)?;
        v.scalar(&mut s.pad)
    }
}

pub(crate) struct GemCreate;

impl Walk for GemCreate {
    type Struct = DrmAmdgpuGemCreate;

    fn walk<V: Visitor>(s: &mut DrmAmdgpuGemCreate, v: &mut V) -> Result<(), V::Error> {
        let input: DrmAmdgpuGemCreateIn = *zerocopy::transmute_ref!(s);
        if input.bo_size == 0 {
            return v.deny(&Refusal::ObjectSize);
        }
        let Some(aligned_size) = input.bo_size.checked_next_multiple_of(GPU_PAGE_SIZE) else {
            return v.deny(&Refusal::ObjectSize);
        };
        if input.domains == 0 {
            return v.deny(&Refusal::NoDomain);
        }
        if input.domains & !KNOWN_DOMAINS != 0 || input.domain_flags & !KNOWN_CREATE_FLAGS != 0 {
            return v.deny(&Refusal::UnknownFlag);
        }
        let vm_always_valid =
            input.domain_flags & u64::from(AMDGPU_GEM_CREATE_VM_ALWAYS_VALID) != 0;
        let vm = vm_always_valid.then_some(VmRef::OfFile);
        let new = Name::NewObject {
            size: aligned_size,
            residence: residence(&input),
            vm,
            unknown: Errno::ENOENT,
            export_refused: vm.map(|_| Errno::EPERM),
        };
        let out: &mut DrmAmdgpuGemCreateOut =
            zerocopy::transmute_mut!(&mut s.bindgen_union_field[0]);
        v.names(&mut out.handle, new)?;
        v.returned::<GemCreateOut>(out)?;
        report_bits_u64(v, input.domains, Use::GemDomain)?;
        report_bits_u64(v, input.domain_flags, Use::GemCreateFlag)?;
        let input_mut: &mut DrmAmdgpuGemCreateIn = zerocopy::transmute_mut!(s);
        v.scalar(&mut input_mut.bo_size)?;
        v.scalar(&mut input_mut.alignment)?;
        v.scalar(&mut input_mut.domains)?;
        v.scalar(&mut input_mut.domain_flags)
    }
}

pub(crate) struct GemMetadata;

impl Walk for GemMetadata {
    type Struct = DrmAmdgpuGemMetadata;

    fn walk<V: Visitor>(s: &mut DrmAmdgpuGemMetadata, v: &mut V) -> Result<(), V::Error> {
        v.names(&mut s.handle, Name::Object)?;
        match s.op {
            AMDGPU_GEM_METADATA_OP_SET_METADATA => {
                v.mutates_session();
                v.scalar(&mut s.op)?;
                v.must_be_zero(&s.data.flags)?;
            }
            AMDGPU_GEM_METADATA_OP_GET_METADATA => {
                v.scalar(&mut s.op)?;
                v.scalar(&mut s.data.flags)?;
            }
            _ => return v.deny(&Refusal::UnknownValue),
        }
        v.scalar(&mut s.data.tiling_info)?;
        if s.data.data_size_bytes > MAX_METADATA_BYTES {
            return v.deny(&Refusal::MetadataSize);
        }
        v.scalar(&mut s.data.data_size_bytes)?;
        v.scalar(&mut s.data.data)?;
        v.reserved(&s.data.bindgen_padding_0)
    }
}

struct GemWaitIdleOut;

impl Walk for GemWaitIdleOut {
    type Struct = DrmAmdgpuGemWaitIdleOut;

    fn walk<V: Visitor>(s: &mut DrmAmdgpuGemWaitIdleOut, v: &mut V) -> Result<(), V::Error> {
        v.scalar(&mut s.status)?;
        v.scalar(&mut s.domain)
    }
}

pub(crate) struct GemWaitIdle;

impl Walk for GemWaitIdle {
    type Struct = DrmAmdgpuGemWaitIdle;

    fn walk<V: Visitor>(s: &mut DrmAmdgpuGemWaitIdle, v: &mut V) -> Result<(), V::Error> {
        let out: &mut DrmAmdgpuGemWaitIdleOut =
            zerocopy::transmute_mut!(&mut s.bindgen_union_field[0]);
        v.returned::<GemWaitIdleOut>(out)?;
        let input: &mut DrmAmdgpuGemWaitIdleIn = zerocopy::transmute_mut!(s);
        v.names(&mut input.handle, Name::Object)?;
        v.must_be_zero(&input.flags)?;
        v.deadline(&mut input.timeout)
    }
}

pub(crate) struct GemOp;

impl Walk for GemOp {
    type Struct = DrmAmdgpuGemOp;

    fn walk<V: Visitor>(s: &mut DrmAmdgpuGemOp, v: &mut V) -> Result<(), V::Error> {
        v.names(&mut s.handle, Name::Object)?;
        if !matches!(
            s.op,
            AMDGPU_GEM_OP_GET_GEM_CREATE_INFO | AMDGPU_GEM_OP_SET_PLACEMENT
        ) {
            return v.deny(&Refusal::UnknownValue);
        }
        v.uses(Use::GemOp(s.op))?;
        v.scalar(&mut s.op)?;
        v.reserved(&s.padding)?;
        match s.op {
            AMDGPU_GEM_OP_GET_GEM_CREATE_INFO => {
                v.must_be_zero(&s.num_entries)?;
                v.blob(&mut s.value, GEM_CREATE_IN_SIZE, Dir::Out)
            }
            AMDGPU_GEM_OP_SET_PLACEMENT => {
                v.mutates_session();
                v.must_be_zero(&s.num_entries)?;
                if s.value == 0 {
                    return v.deny(&Refusal::NoDomain);
                }
                if s.value & !KNOWN_DOMAINS != 0 {
                    return v.deny(&Refusal::UnknownFlag);
                }
                report_bits_u64(v, s.value, Use::GemDomain)?;
                v.scalar(&mut s.value)
            }
            _ => v.deny(&Refusal::UnknownValue),
        }
    }
}
