// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use core::num::NonZeroU32;

use ftlproxy_core::walk::{Name, Residence};
use ftlproxy_uapi::narrow;
use ftlproxy_uapi_xe::*;
use ftlproxy_wire::Errno;

use super::{Seen, refuses, walked};
use crate::Refusal;
use crate::gem::{GemCreate, residence};

pub(super) fn gem_create(placement: u32, cpu_caching: u16, flags: u32) -> DrmXeGemCreate {
    DrmXeGemCreate {
        size: 0x10_000,
        placement,
        flags,
        cpu_caching,
        ..Default::default()
    }
}

#[test]
fn write_back_objects_in_system_memory_alone_live_in_guest_ram() {
    let wb = const { narrow(DRM_XE_GEM_CPU_CACHING_WB) };
    let wc = const { narrow(DRM_XE_GEM_CPU_CACHING_WC) };
    let scanout = DRM_XE_GEM_CREATE_FLAG_SCANOUT;
    assert_eq!(residence(&gem_create(1, wb, 0)), Residence::GuestRam);
    assert_eq!(residence(&gem_create(1, wc, 0)), Residence::Host);
    assert_eq!(residence(&gem_create(1, wb, scanout)), Residence::Host);
    assert_eq!(residence(&gem_create(2, wb, 0)), Residence::Host);
    assert_eq!(residence(&gem_create(3, wb, 0)), Residence::Host);
    let new = |vm| Name::NewObject {
        size: 0x10_000,
        residence: Residence::GuestRam,
        vm: NonZeroU32::new(vm),
        unknown: Errno::ENOENT,
        export_refused: None,
    };
    assert!(walked::<GemCreate>(gem_create(1, wb, 0)).contains(&Seen::Names(new(0))));
    let in_vm = DrmXeGemCreate {
        vm_id: 4,
        ..gem_create(1, wb, 0)
    };
    let refused = Name::NewObject {
        size: 0x10_000,
        residence: Residence::GuestRam,
        vm: NonZeroU32::new(4),
        unknown: Errno::ENOENT,
        export_refused: Some(Errno::EPERM),
    };
    assert!(walked::<GemCreate>(in_vm).contains(&Seen::Names(refused)));
}

#[test]
fn only_an_object_outside_every_vm_exports_as_a_dma_buf() {
    let wb = const { narrow(DRM_XE_GEM_CPU_CACHING_WB) };
    let refusal = |vm_id| {
        let created = DrmXeGemCreate {
            vm_id,
            ..gem_create(1, wb, 0)
        };
        walked::<GemCreate>(created)
            .iter()
            .find_map(|seen| match seen {
                Seen::Names(Name::NewObject { export_refused, .. }) => Some(*export_refused),
                _ => None,
            })
    };
    assert_eq!(refusal(0), Some(None));
    assert_eq!(refusal(7), Some(Some(Errno::EPERM)));
}

#[test]
fn an_object_needs_bytes_a_placement_and_a_known_caching() {
    let wb = const { narrow(DRM_XE_GEM_CPU_CACHING_WB) };
    let sized = |size| DrmXeGemCreate {
        size,
        ..gem_create(1, wb, 0)
    };
    assert!(refuses::<GemCreate>(sized(0), Refusal::ObjectSize));
    let unplaced = gem_create(0, wb, 0);
    assert!(refuses::<GemCreate>(unplaced, Refusal::NoPlacement));
    assert!(refuses::<GemCreate>(
        gem_create(1, 0, 0),
        Refusal::UnknownValue
    ));
    assert!(refuses::<GemCreate>(
        gem_create(1, 3, 0),
        Refusal::UnknownValue
    ));
}
