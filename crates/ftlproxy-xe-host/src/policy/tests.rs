// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_uapi_xe::DRM_XE_EXEC_QUEUE_SET_PROPERTY_MULTI_GROUP;
use ftlproxy_wire::Errno;
use zerocopy::IntoBytes;

use super::*;

#[test]
fn the_config_mask_clears_the_flags_that_advertise_a_denied_use() {
    let (allowed, denied) = (Use::VmCreateFlag(1), Use::VmBindFlag(1));
    let advertises: &[(u32, &[Use])] = &[(1, &[allowed]), (2, &[allowed, denied]), (4, &[])];
    assert_eq!(mask_of(|used| used != denied, advertises), !2);
    assert_eq!(mask_of(|_| true, advertises), u64::MAX);
}

#[test]
fn a_use_is_checked_against_the_allowed_ones() {
    let (lr, fault) = (
        DRM_XE_VM_CREATE_FLAG_LR_MODE,
        DRM_XE_VM_CREATE_FLAG_FAULT_MODE,
    );
    assert!(XeHost.check_use(&Use::VmCreateFlag(lr)).is_ok());
    assert_eq!(
        XeHost.check_use(&Use::VmCreateFlag(fault)),
        Err(UseDenied::Use)
    );
    for used in [
        Use::GemCreateProperty(DRM_XE_GEM_CREATE_SET_PROPERTY_PXP_TYPE),
        Use::ExecQueueProperty(DRM_XE_EXEC_QUEUE_SET_PROPERTY_PXP_TYPE),
        Use::ExecQueueProperty(DRM_XE_EXEC_QUEUE_SET_PROPERTY_MULTI_GROUP),
    ] {
        assert_eq!(XeHost.check_use(&used), Err(UseDenied::Use), "{used:?}");
        assert_eq!(used.errno(), Errno::ENODEV, "{used:?}");
    }
}

#[test]
fn a_denied_use_is_shown_in_hexadecimal() {
    let fault = DRM_XE_VM_CREATE_FLAG_FAULT_MODE;
    let used = Use::VmCreateFlag(fault);
    let denied = XeHost.check_use(&used).unwrap_err();
    assert_eq!(
        denied.describe(&used).to_string(),
        format!("the use VmCreateFlag({fault:x}) is not allowed")
    );
}

#[derive(Debug)]
struct Foreign;

impl Feature for Foreign {}

#[test]
fn a_use_of_a_type_the_policy_does_not_know_is_refused() {
    assert!(matches!(
        XeHost.check_use(&Foreign),
        Err(UseDenied::ForeignUse(name)) if name.ends_with("Foreign")
    ));
}

#[test]
fn the_config_query_is_rewritten_and_the_pxp_status_is_unsupported() {
    assert!(matches!(
        XeHost.host_rewrite(device_query(DRM_XE_DEVICE_QUERY_CONFIG)),
        Some(HostRewrite::Data(_))
    ));
    assert!(matches!(
        XeHost.host_rewrite(device_query(DRM_XE_DEVICE_QUERY_PXP_STATUS)),
        Some(HostRewrite::Unsupported)
    ));
    assert!(
        XeHost
            .host_rewrite(device_query(DRM_XE_DEVICE_QUERY_CONFIG + 1))
            .is_none()
    );
}

#[test]
fn config_flags_keeps_only_the_bits_of_the_mask() {
    let params: [u64; 5] = [0xe20b, 0x3f, 4096, 48, 2];
    let mut data = [5u32, 0].as_bytes().to_vec();
    data.extend_from_slice(params.as_bytes());
    let mask = !u64::from(DRM_XE_QUERY_CONFIG_FLAG_HAS_CPU_ADDR_MIRROR);
    config_flags(&mut data, mask).unwrap();
    let flags = u64::read_from_bytes(&data[16..24]).unwrap();
    assert_eq!(flags, 0x3f & mask);
    assert_eq!(config_flags(&mut data[..16], mask), Err(Malformed));
}

#[test]
fn config_flags_fails_on_data_that_ends_before_the_flags() {
    let mut data = [1u32, 0].as_bytes().to_vec();
    data.extend_from_slice(0xe20b_u64.as_bytes());
    assert_eq!(config_flags(&mut data, 0), Err(Malformed));
    assert_eq!(u64::read_from_bytes(&data[8..]), Ok(0xe20b));
}
