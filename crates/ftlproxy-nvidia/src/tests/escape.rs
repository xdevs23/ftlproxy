// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

extern crate std;

use std::vec;

use ftlproxy_core::walk::{Name, Rule, WalkError};
use ftlproxy_uapi::ioc_nr;
use ftlproxy_uapi_nvidia::escape::{ATTACH_GPUS_TO_FD, CARD_INFO, STATUS_CODE};
use ftlproxy_uapi_nvidia::rm::{NvIoctlCardInfo, NvIoctlRmApiVersion, NvIoctlStatusCode};
use ftlproxy_wire::Errno;
use zerocopy::{FromZeros, IntoBytes};

use super::{NAMED, Seen, walk_ioctl, walked};
use crate::escape::CheckVersion;
use crate::{Refusal, ResourceManager};

#[test]
fn the_cards_are_a_whole_number_of_entries_that_the_kernel_fills() {
    let card = size_of::<NvIoctlCardInfo>();
    let mut three = NvIoctlCardInfo::default().as_bytes().repeat(3);
    let (seen, walked) = walk_ioctl(&ResourceManager, ioc_nr(CARD_INFO), &mut three);
    assert_eq!(walked, Ok(()));
    assert_eq!(seen, [Seen::Scalar, Seen::Payload(2 * card)]);
    let mut partial = vec![0; card + 1];
    let (seen, walked) = walk_ioctl(&ResourceManager, ioc_nr(CARD_INFO), &mut partial);
    assert_eq!(walked, Err(WalkError::Visitor(())));
    assert_eq!(seen, [Seen::Denied(Refusal::PartialElement)]);
    assert_eq!(Refusal::PartialElement.errno(), Errno::EINVAL);
}

#[test]
fn the_gpus_of_a_file_are_a_whole_number_of_ids_that_each_name_a_gpu() {
    let mut two = [7_u32, 8].as_bytes().to_vec();
    let (seen, walked) = walk_ioctl(&ResourceManager, ioc_nr(ATTACH_GPUS_TO_FD), &mut two);
    let gpu = Seen::Named(Name::Gpu { absent: 0 });
    assert_eq!(
        (seen, walked),
        ([gpu, gpu, Seen::Payload(4)].into(), Ok(()))
    );
    assert_eq!(two, [NAMED, NAMED].as_bytes());
    let mut partial = vec![0; 6];
    let (seen, walked) = walk_ioctl(&ResourceManager, ioc_nr(ATTACH_GPUS_TO_FD), &mut partial);
    assert_eq!(walked, Err(WalkError::Visitor(())));
    assert_eq!(seen, [Seen::Denied(Refusal::PartialElement)]);
}

#[test]
fn the_version_check_carries_its_string_as_data() {
    assert_eq!(
        walked::<CheckVersion>(NvIoctlRmApiVersion::new_zeroed()),
        [Seen::Scalar, Seen::Scalar, Seen::Scalar]
    );
}

#[test]
fn the_status_of_a_gpu_carries_its_location_and_keeps_its_padding_out() {
    let mut args = NvIoctlStatusCode::default().as_bytes().to_vec();
    let (seen, walked) = walk_ioctl(&ResourceManager, ioc_nr(STATUS_CODE), &mut args);
    assert_eq!(walked, Ok(()));
    assert_eq!(
        seen,
        [
            Seen::Scalar,
            Seen::Scalar,
            Seen::Scalar,
            Seen::Reserved,
            Seen::Scalar
        ]
    );
}
