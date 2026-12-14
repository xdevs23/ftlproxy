// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! VMID reservation: `DRM_IOCTL_AMDGPU_VM`.

use ftlproxy_core::walk::{Visitor, Walk};
use ftlproxy_uapi_amdgpu::{
    AMDGPU_VM_OP_RESERVE_VMID, AMDGPU_VM_OP_UNRESERVE_VMID, DrmAmdgpuVm, DrmAmdgpuVmIn,
    DrmAmdgpuVmOut,
};

use crate::{Refusal, Use};

struct VmOut;

impl Walk for VmOut {
    type Struct = DrmAmdgpuVmOut;

    fn walk<V: Visitor>(s: &mut DrmAmdgpuVmOut, v: &mut V) -> Result<(), V::Error> {
        v.scalar(&mut s.flags)
    }
}

pub(crate) struct Vm;

impl Walk for Vm {
    type Struct = DrmAmdgpuVm;

    fn walk<V: Visitor>(s: &mut DrmAmdgpuVm, v: &mut V) -> Result<(), V::Error> {
        let input_ref: &DrmAmdgpuVmIn = zerocopy::transmute_ref!(s);
        let op = input_ref.op;
        if !matches!(op, AMDGPU_VM_OP_RESERVE_VMID | AMDGPU_VM_OP_UNRESERVE_VMID) {
            return v.deny(&Refusal::UnknownValue);
        }
        v.mutates_session();
        v.uses(Use::VmOp(op))?;
        let out: &mut DrmAmdgpuVmOut = zerocopy::transmute_mut!(s);
        v.returned::<VmOut>(out)?;
        let input: &mut DrmAmdgpuVmIn = zerocopy::transmute_mut!(s);
        v.scalar(&mut input.op)?;
        v.must_be_zero(&input.flags)
    }
}
