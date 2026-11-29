// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

extern crate std;

use std::vec::Vec;

use ftlproxy_core::walk::Registry;
use ftlproxy_uapi_xe::*;
use zerocopy::IntoBytes;

use super::{Recorder, Seen};
use crate::nr::DEVICE_QUERY;
use crate::{Refusal, Xe, device_query};

fn walk_query(query: u32, size: u32) -> Vec<Seen> {
    let mut args = DrmXeDeviceQuery {
        query,
        size,
        data: 0x1000,
        ..Default::default()
    };
    let ioctl = Xe.ioctl::<Recorder>(DEVICE_QUERY).unwrap();
    let mut recorder = Recorder::default();
    let _walked = ioctl.walk(args.as_mut_bytes(), &mut recorder);
    recorder.seen
}

#[test]
fn device_query_walks_its_fields_in_order() {
    use Seen::*;
    assert_eq!(
        walk_query(DRM_XE_DEVICE_QUERY_ENGINE_CYCLES, 40),
        [MustBeZero, Scalar, Scalar, Blob(40), Reserved]
    );
    assert_eq!(
        walk_query(DRM_XE_DEVICE_QUERY_MEM_REGIONS, 184),
        [MustBeZero, Scalar, Reported(184), Reserved]
    );
}

#[test]
fn a_query_of_fixed_size_takes_that_size_or_0() {
    let fits = |size| {
        !walk_query(DRM_XE_DEVICE_QUERY_ENGINE_CYCLES, size)
            .contains(&Seen::Denied(Some(Refusal::QuerySize)))
    };
    assert!(fits(0) && fits(40));
    assert!(!fits(39) && !fits(41));
}

#[test]
fn an_unknown_query_id_is_denied() {
    assert_eq!(
        walk_query(11, 0),
        [Seen::MustBeZero, Seen::Denied(Some(Refusal::UnknownQuery))]
    );
}

#[test]
fn device_query_calls_select_their_query() {
    let args = DrmXeDeviceQuery {
        query: DRM_XE_DEVICE_QUERY_CONFIG,
        ..Default::default()
    };
    assert_eq!(
        Xe.operation(DEVICE_QUERY, args.as_bytes()),
        Some(device_query(DRM_XE_DEVICE_QUERY_CONFIG))
    );
}
