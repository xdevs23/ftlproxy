// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use ftlproxy_core::walk::Walk;
use ftlproxy_uapi_nouveau::{
    DrmNouveauGetZcullInfo, DrmNouveauGetparam, NOUVEAU_GETPARAM_CHIPSET_ID,
    NOUVEAU_GETPARAM_HAS_VMA_TILEMODE, NOUVEAU_GETPARAM_PCI_VENDOR,
};
use ftlproxy_wire::Errno;

use super::{Seen, refusal, walked};
use crate::param::{GetParam, GetZcullInfo};
use crate::{Refusal, Use};

fn getparam(param: u64) -> DrmNouveauGetparam {
    DrmNouveauGetparam { param, value: 0 }
}

#[test]
fn a_known_parameter_is_reported_for_the_policy_and_selects_its_ioctl() {
    let param = u64::from(NOUVEAU_GETPARAM_CHIPSET_ID);
    assert_eq!(
        walked::<GetParam>(getparam(param)),
        [Seen::Uses(Use::Param(param)), Seen::Scalar, Seen::Scalar]
    );
    assert_eq!(
        GetParam::selector(&getparam(param)),
        Some(NOUVEAU_GETPARAM_CHIPSET_ID)
    );
}

#[test]
fn a_parameter_that_nouveau_does_not_serve_is_refused_as_nouveau_refuses_it() {
    for param in [
        0,
        1,
        2,
        6,
        7,
        10,
        u64::from(NOUVEAU_GETPARAM_HAS_VMA_TILEMODE) + 1,
        u64::from(NOUVEAU_GETPARAM_PCI_VENDOR) | 1 << 32,
    ] {
        assert_eq!(
            refusal::<GetParam>(getparam(param)),
            (Refusal::UnknownParam, Errno::EINVAL),
            "{param}"
        );
        assert_eq!(GetParam::selector(&getparam(param)), None, "{param}");
    }
}

#[test]
fn the_zcull_layout_is_plain_data_that_the_kernel_writes() {
    assert_eq!(
        walked::<GetZcullInfo>(DrmNouveauGetZcullInfo::default()),
        [const { Seen::Scalar }; 12]
    );
}
