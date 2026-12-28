// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

extern crate std;

use std::vec::Vec;

use ftlproxy_core::walk::{Name, Registry, WalkError};
use ftlproxy_uapi_nouveau::nvif::{
    NVIF_IOCTL_V0_DEL, NVIF_IOCTL_V0_MTHD, NVIF_IOCTL_V0_NEW, NVIF_IOCTL_V0_ROUTE_HIDDEN,
    NVIF_IOCTL_V0_SCLASS, NvifIoctlNewV0, NvifIoctlV0,
};
use ftlproxy_wire::Errno;

use super::{Recorder, Seen, bytes_of, walk_ioctl};
use crate::{Nouveau, Refusal, nr};

fn call(type_: u8, route: u8, token: u64) -> Vec<u8> {
    let header = NvifIoctlV0 {
        type_,
        route,
        token,
        object: 0x1234_5678_9abc,
        ..Default::default()
    };
    let mut args = bytes_of(&header);
    args.extend(bytes_of(&NvifIoctlNewV0::default()));
    args
}

fn header_fields(token: impl IntoIterator<Item = Seen>, changes: bool) -> Vec<Seen> {
    let mut seen = Vec::from([
        Seen::Scalar,
        Seen::Scalar,
        Seen::Reserved,
        Seen::Scalar,
        Seen::Scalar,
    ]);
    seen.extend(token);
    seen.extend(changes.then_some(Seen::MutatesSession));
    seen.extend([Seen::Scalar, Seen::Payload(size_of::<NvifIoctlNewV0>())]);
    seen
}

#[test]
fn a_call_on_an_object_of_the_client_passes_its_header_and_its_data_through() {
    let mut args = call(NVIF_IOCTL_V0_NEW, 0, u64::MAX);
    let (seen, walked) = walk_ioctl(nr::NVIF, &mut args);
    assert_eq!(walked, Ok(()));
    assert_eq!(seen, header_fields([Seen::Scalar], true));
}

#[test]
fn a_call_routed_to_a_channel_names_the_channel_in_the_low_half_of_its_token() {
    let mut args = call(
        NVIF_IOCTL_V0_NEW,
        NVIF_IOCTL_V0_ROUTE_HIDDEN,
        0xdead_0000_0005,
    );
    let (seen, walked) = walk_ioctl(nr::NVIF, &mut args);
    assert_eq!(walked, Ok(()));
    let channel = Seen::Names(
        5,
        Name::Queue {
            unknown: Errno::EINVAL,
        },
    );
    assert_eq!(seen, header_fields([channel, Seen::Scalar], true));
}

#[test]
fn a_call_of_a_type_that_nouveau_does_not_serve_is_refused_before_its_fields() {
    let mut args = call(5, 0, 0);
    let (seen, walked) = walk_ioctl(nr::NVIF, &mut args);
    assert_eq!(walked, Err(WalkError::Visitor(())));
    assert_eq!(seen, [Seen::Denied(Refusal::UnknownNvifType)]);
}

#[test]
fn a_call_shorter_than_the_header_is_refused_and_the_type_selects_the_operation() {
    let ioctl = Nouveau
        .ioctl::<Recorder>(nr::NVIF)
        .expect("NVIF is registered");
    let mut short = call(NVIF_IOCTL_V0_MTHD, 0, 0);
    short.truncate(size_of::<NvifIoctlV0>() - 1);
    assert!(matches!(
        ioctl.walk(&mut short, &mut Recorder::default()),
        Err(WalkError::Length(_))
    ));
    let mthd = call(NVIF_IOCTL_V0_MTHD, 0, 0);
    let selector = ioctl.operation(&mthd).selector;
    assert_eq!(selector, Some(u32::from(NVIF_IOCTL_V0_MTHD)));
}

#[test]
fn a_call_that_creates_or_deletes_an_object_changes_the_file_and_one_that_reads_does_not() {
    for (type_, changes) in [
        (NVIF_IOCTL_V0_NEW, true),
        (NVIF_IOCTL_V0_DEL, true),
        (NVIF_IOCTL_V0_SCLASS, false),
        (NVIF_IOCTL_V0_MTHD, false),
    ] {
        let mut args = call(type_, 0, 0);
        let (seen, walked) = walk_ioctl(nr::NVIF, &mut args);
        assert_eq!(walked, Ok(()));
        assert_eq!(seen, header_fields([Seen::Scalar], changes), "type {type_}");
    }
}
