// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The `NVIF` ioctl, after `nouveau_abi16_ioctl` in `drivers/gpu/drm/nouveau/nouveau_abi16.c`. A
//! call sends an [`NvifIoctlV0`] header and the data of its type, and sets their size in its
//! command. The kernel serves four types: it lists the classes of a channel, creates a device
//! object or an engine object on a channel, deletes such an object, and returns the information
//! of a device object. None of their data holds an address or the handle of a GEM object: the
//! handle in the data of a call that creates an engine object names it among the objects of the
//! channel.

use ftlproxy_core::walk::{Name, PayloadWalk, Rule, Visitor, Walk};
use ftlproxy_uapi_nouveau::nvif::{
    NVIF_IOCTL_V0_DEL, NVIF_IOCTL_V0_MTHD, NVIF_IOCTL_V0_NEW, NVIF_IOCTL_V0_ROUTE_HIDDEN,
    NVIF_IOCTL_V0_SCLASS, NvifIoctlV0,
};
use ftlproxy_wire::Errno;

use crate::Refusal;

pub(crate) struct Nvif;

impl Walk for Nvif {
    type Struct = NvifIoctlV0;

    fn walk<V: Visitor>(s: &mut NvifIoctlV0, v: &mut V) -> Result<(), V::Error> {
        v.scalar(&mut s.version)?;
        v.scalar(&mut s.type_)?;
        v.reserved(&s.pad02)?;
        v.scalar(&mut s.owner)?;
        v.scalar(&mut s.route)?;
        if s.route == NVIF_IOCTL_V0_ROUTE_HIDDEN {
            let [first, second]: &mut [u32; 2] = zerocopy::transmute_mut!(&mut s.token);
            let (channel, rest) = if cfg!(target_endian = "little") {
                (first, second)
            } else {
                (second, first)
            };
            v.names(
                channel,
                Name::Queue {
                    unknown: Errno::EINVAL,
                },
            )?;
            v.scalar(rest)?;
        } else {
            v.scalar(&mut s.token)?;
        }
        if matches!(s.type_, NVIF_IOCTL_V0_NEW | NVIF_IOCTL_V0_DEL) {
            v.mutates_session();
        }
        v.scalar(&mut s.object)
    }

    fn selector(s: &NvifIoctlV0) -> Option<u32> {
        Some(u32::from(s.type_))
    }
}

impl PayloadWalk for Nvif {
    fn check_payload(s: &NvifIoctlV0, _: &[u8]) -> Result<(), &'static dyn Rule> {
        match s.type_ {
            NVIF_IOCTL_V0_SCLASS | NVIF_IOCTL_V0_NEW | NVIF_IOCTL_V0_DEL | NVIF_IOCTL_V0_MTHD => {
                Ok(())
            }
            _ => Err(&Refusal::UnknownNvifType),
        }
    }
}
