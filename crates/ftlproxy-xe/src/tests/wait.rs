// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use ftlproxy_core::driver::Condition;
use ftlproxy_uapi::narrow;
use ftlproxy_uapi_xe::{
    DRM_XE_UFENCE_WAIT_FLAG_ABSTIME, DRM_XE_UFENCE_WAIT_OP_EQ, DRM_XE_UFENCE_WAIT_OP_LTE,
    DrmXeWaitUserFence,
};
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::Compare;

use crate::wait::{condition, decode_operation, encode_compare};

#[test]
fn an_operation_of_the_uapi_decodes_to_its_comparison_and_back() {
    let equal = narrow(DRM_XE_UFENCE_WAIT_OP_EQ);
    let less_or_equal = narrow(DRM_XE_UFENCE_WAIT_OP_LTE);

    assert_eq!(decode_operation(equal), Some(Compare::Equal));
    assert_eq!(decode_operation(less_or_equal), Some(Compare::LessOrEqual));
    assert_eq!(encode_compare(Compare::Equal), equal);
    assert_eq!(encode_compare(Compare::LessOrEqual), less_or_equal);
}

#[test]
fn an_operation_that_the_uapi_does_not_define_decodes_to_nothing() {
    assert_eq!(decode_operation(6), None);
}

#[test]
fn a_wait_takes_what_xe_takes() {
    let wait = DrmXeWaitUserFence {
        addr: 0x1000,
        op: DRM_XE_UFENCE_WAIT_OP_LTE.try_into().unwrap(),
        flags: DRM_XE_UFENCE_WAIT_FLAG_ABSTIME.try_into().unwrap(),
        value: 7,
        mask: 0xff,
        ..Default::default()
    };
    let expected = Condition {
        value: 7,
        mask: 0xff,
        compare: Compare::LessOrEqual,
    };
    assert_eq!(condition(&wait), Ok(expected));
    for refused in [
        DrmXeWaitUserFence { addr: 4, ..wait },
        DrmXeWaitUserFence { op: 6, ..wait },
        DrmXeWaitUserFence { flags: 2, ..wait },
        DrmXeWaitUserFence { pad2: 1, ..wait },
        DrmXeWaitUserFence {
            reserved: [0, 1],
            ..wait
        },
    ] {
        assert_eq!(condition(&refused), Err(Errno::EINVAL));
    }
}
