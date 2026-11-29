// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The ioctls of the DRM core, which every DRM driver shares.
//!
//! `DRM_IOCTL_GEM_CLOSE` closes a buffer object by its handle. The forwarder runs it on the backend
//! for the objects that the guest creates by itself, so this module has its argument struct, its
//! walk and the builder of its arguments, which a vendor crate does not have to define.

use core::mem::offset_of;

use ftlproxy_uapi::drm::{DRM_IOCTL_GEM_CLOSE, DrmGemClose};
use ftlproxy_uapi::ioc_nr;
use ftlproxy_wire::session::ObjectId;
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

use crate::walk::{Name, Visitor, Walk};

/// The number of `DRM_IOCTL_GEM_CLOSE` of the DRM core.
pub const GEM_CLOSE: u32 = ioc_nr(DRM_IOCTL_GEM_CLOSE);

/// `drm_gem_close` of `drm.h`, the argument struct of `DRM_IOCTL_GEM_CLOSE`, with the derives
/// that the generated layouts of `drm.h` lack.
#[derive(Clone, Copy, Debug, Default, FromBytes, IntoBytes, Immutable, KnownLayout)]
#[repr(C)]
pub struct GemCloseArgs {
    /// The handle of the object.
    pub handle: u32,
    /// Padding.
    pub pad: u32,
}

const _: () = assert!(
    size_of::<GemCloseArgs>() == size_of::<DrmGemClose>()
        && offset_of!(GemCloseArgs, handle) == offset_of!(DrmGemClose, handle)
        && offset_of!(GemCloseArgs, pad) == offset_of!(DrmGemClose, pad)
);

/// The walk of `DrmGemClose`.
pub struct GemClose;

impl Walk for GemClose {
    type Struct = GemCloseArgs;

    fn walk<V: Visitor>(s: &mut GemCloseArgs, v: &mut V) -> Result<(), V::Error> {
        v.names(&mut s.handle, Name::ClosedObject)?;
        v.reserved(&s.pad)
    }
}

/// The arguments of the call that closes the object `object` on the backend, which runs it as
/// [`GEM_CLOSE`].
#[must_use]
pub fn close_object(object: ObjectId) -> GemCloseArgs {
    GemCloseArgs {
        handle: object.get(),
        pad: 0,
    }
}

#[cfg(test)]
mod tests {
    use crate::walk::Ioctl;
    use crate::walk::recorder::{Recorder, Seen};

    use super::*;

    #[test]
    fn closing_an_object_walks_its_handle_as_closed_and_its_padding_as_reserved() {
        let ioctl = Ioctl::<Recorder>::new::<GemClose, DRM_IOCTL_GEM_CLOSE>();
        assert_eq!(ioctl.nr(), GEM_CLOSE);
        let mut args = close_object(ObjectId::new(7).unwrap());
        let mut recorder = Recorder::default();
        ioctl.walk(args.as_mut_bytes(), &mut recorder).unwrap();
        assert_eq!(
            recorder.0,
            [Seen::Named(7, Name::ClosedObject), Seen::Reserved]
        );
    }
}
