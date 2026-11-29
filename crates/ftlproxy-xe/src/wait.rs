// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The operations of `WAIT_USER_FENCE` and the [`Compare`] that each makes: the guest reads the
//! comparison from the call of a client, and the host writes the operation of its own waits. The
//! [`condition`] of a wait is what xe waits for after it checked the arguments, and
//! [`WAIT_USER_FENCE_FOREVER`] is the timeout of a wait that only its condition or its queue ends.

use ftlproxy_core::driver::Condition;
use ftlproxy_uapi::narrow;
use ftlproxy_uapi_xe::{
    DRM_XE_UFENCE_WAIT_FLAG_ABSTIME, DRM_XE_UFENCE_WAIT_OP_EQ, DRM_XE_UFENCE_WAIT_OP_GT,
    DRM_XE_UFENCE_WAIT_OP_GTE, DRM_XE_UFENCE_WAIT_OP_LT, DRM_XE_UFENCE_WAIT_OP_LTE,
    DRM_XE_UFENCE_WAIT_OP_NEQ, DrmXeWaitUserFence,
};
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::Compare;

use crate::sync::USER_FENCE_ALIGNMENT;

/// A negative `timeout` never ends, by `struct drm_xe_wait_user_fence` in
/// `include/uapi/drm/xe_drm.h` of Linux 7.2.11, checked 2026-11-24.
pub const WAIT_USER_FENCE_FOREVER: i64 = -1;

/// The operation of `WAIT_USER_FENCE` that makes the comparison `compare`.
#[must_use]
pub const fn encode_compare(compare: Compare) -> u16 {
    match compare {
        Compare::Equal => const { narrow(DRM_XE_UFENCE_WAIT_OP_EQ) },
        Compare::NotEqual => const { narrow(DRM_XE_UFENCE_WAIT_OP_NEQ) },
        Compare::Greater => const { narrow(DRM_XE_UFENCE_WAIT_OP_GT) },
        Compare::GreaterOrEqual => const { narrow(DRM_XE_UFENCE_WAIT_OP_GTE) },
        Compare::Less => const { narrow(DRM_XE_UFENCE_WAIT_OP_LT) },
        Compare::LessOrEqual => const { narrow(DRM_XE_UFENCE_WAIT_OP_LTE) },
    }
}

#[must_use]
pub(crate) fn decode_operation(op: u16) -> Option<Compare> {
    Compare::ALL
        .into_iter()
        .find(|&compare| encode_compare(compare) == op)
}

/// # Errors
///
/// Fails with `EINVAL` for arguments that xe refuses.
pub fn condition(args: &DrmXeWaitUserFence) -> Result<Condition, Errno> {
    let zero = args.extensions == 0 && args.pad == 0 && args.pad2 == 0 && args.reserved == [0; 2];
    let flags = u32::from(args.flags) & !DRM_XE_UFENCE_WAIT_FLAG_ABSTIME == 0;
    if !zero || !flags || !args.addr.is_multiple_of(USER_FENCE_ALIGNMENT) {
        return Err(Errno::EINVAL);
    }
    let compare = decode_operation(args.op).ok_or(Errno::EINVAL)?;
    Ok(Condition {
        value: args.value,
        mask: args.mask,
        compare,
    })
}
