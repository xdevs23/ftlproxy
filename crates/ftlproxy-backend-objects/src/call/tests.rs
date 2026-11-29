// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_core::drm::{GemClose, GemCloseArgs};
use ftlproxy_uapi::drm::DRM_IOCTL_GEM_CLOSE;
use zerocopy::IntoBytes;

use super::*;

#[test]
fn the_create_of_an_object_whose_walk_reports_no_new_object_fails() {
    let close = Ioctl::<NewObjectId>::new::<GemClose, DRM_IOCTL_GEM_CLOSE>();
    let mut args = GemCloseArgs { handle: 7, pad: 0 }.as_bytes().to_vec();
    let id = ObjectId::new(9).unwrap();
    assert_eq!(write_new_object_id(&close, &mut args, id), Err(Errno::EIO));
}
