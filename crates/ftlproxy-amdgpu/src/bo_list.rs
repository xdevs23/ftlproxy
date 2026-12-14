// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! BO residency lists: `DRM_IOCTL_AMDGPU_BO_LIST` and the `BO_HANDLES` chunk of `CS`.

use ftlproxy_core::walk::{Dir, Name, Visitor, Walk};
use ftlproxy_uapi_amdgpu::{
    AMDGPU_BO_LIST_OP_CREATE, AMDGPU_BO_LIST_OP_DESTROY, AMDGPU_BO_LIST_OP_UPDATE, DrmAmdgpuBoList,
    DrmAmdgpuBoListEntry, DrmAmdgpuBoListIn, DrmAmdgpuBoListOut,
};

use crate::Refusal;

const ENTRY_SIZE: u32 = 8;
const _: () = assert!(ENTRY_SIZE as usize == size_of::<DrmAmdgpuBoListEntry>());

pub(crate) struct BoListEntry;

impl Walk for BoListEntry {
    type Struct = DrmAmdgpuBoListEntry;

    fn walk<V: Visitor>(s: &mut DrmAmdgpuBoListEntry, v: &mut V) -> Result<(), V::Error> {
        v.names(&mut s.bo_handle, Name::Object)?;
        v.scalar(&mut s.bo_priority)
    }
}

pub(crate) struct BoListInChunk;

impl Walk for BoListInChunk {
    type Struct = DrmAmdgpuBoListIn;

    fn walk<V: Visitor>(s: &mut DrmAmdgpuBoListIn, v: &mut V) -> Result<(), V::Error> {
        v.scalar(&mut s.operation)?;
        v.scalar(&mut s.list_handle)?;
        walk_entries(s, v)
    }
}

fn walk_entries<V: Visitor>(s: &mut DrmAmdgpuBoListIn, v: &mut V) -> Result<(), V::Error> {
    if s.bo_info_size != ENTRY_SIZE {
        return v.deny(&Refusal::ElementSize);
    }
    v.scalar(&mut s.bo_number)?;
    v.scalar(&mut s.bo_info_size)?;
    v.array::<BoListEntry>(&mut s.bo_info_ptr, s.bo_number, Dir::In)
}

struct BoListOut;

impl Walk for BoListOut {
    type Struct = DrmAmdgpuBoListOut;

    fn walk<V: Visitor>(s: &mut DrmAmdgpuBoListOut, v: &mut V) -> Result<(), V::Error> {
        v.scalar(&mut s.list_handle)?;
        v.scalar(&mut s.pad)
    }
}

pub(crate) struct BoList;

impl Walk for BoList {
    type Struct = DrmAmdgpuBoList;

    fn walk<V: Visitor>(s: &mut DrmAmdgpuBoList, v: &mut V) -> Result<(), V::Error> {
        let input_ref: &DrmAmdgpuBoListIn = zerocopy::transmute_ref!(s);
        let operation = input_ref.operation;
        match operation {
            AMDGPU_BO_LIST_OP_CREATE => {
                v.mutates_session();
                let out: &mut DrmAmdgpuBoListOut =
                    zerocopy::transmute_mut!(&mut s.bindgen_union_field[0]);
                v.returned::<BoListOut>(out)?;
                let input: &mut DrmAmdgpuBoListIn = zerocopy::transmute_mut!(s);
                v.scalar(&mut input.operation)?;
                v.must_be_zero(&input.list_handle)?;
                walk_entries(input, v)
            }
            AMDGPU_BO_LIST_OP_UPDATE => {
                v.mutates_session();
                let out: &mut DrmAmdgpuBoListOut =
                    zerocopy::transmute_mut!(&mut s.bindgen_union_field[0]);
                v.returned::<BoListOut>(out)?;
                let input: &mut DrmAmdgpuBoListIn = zerocopy::transmute_mut!(s);
                if input.list_handle == 0 {
                    return v.deny(&Refusal::UnknownValue);
                }
                v.scalar(&mut input.operation)?;
                v.scalar(&mut input.list_handle)?;
                walk_entries(input, v)
            }
            AMDGPU_BO_LIST_OP_DESTROY => {
                v.mutates_session();
                let input: &mut DrmAmdgpuBoListIn = zerocopy::transmute_mut!(s);
                if input.list_handle == 0 {
                    return v.deny(&Refusal::UnknownValue);
                }
                v.scalar(&mut input.operation)?;
                v.scalar(&mut input.list_handle)?;
                v.must_be_zero(&input.bo_number)?;
                v.must_be_zero(&input.bo_info_size)?;
                v.must_be_zero(&input.bo_info_ptr)
            }
            _ => v.deny(&Refusal::UnknownValue),
        }
    }
}
