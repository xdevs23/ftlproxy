// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! Device parameters: `GETPARAM` and `GET_ZCULL_INFO`, after `drivers/gpu/drm/nouveau/nouveau_abi16.c`.

use ftlproxy_core::walk::{Visitor, Walk};
use ftlproxy_uapi_nouveau::{
    DrmNouveauGetZcullInfo, DrmNouveauGetparam, NOUVEAU_GETPARAM_AGP_SIZE,
    NOUVEAU_GETPARAM_BUS_TYPE, NOUVEAU_GETPARAM_CHIPSET_ID, NOUVEAU_GETPARAM_EXEC_PUSH_MAX,
    NOUVEAU_GETPARAM_FB_SIZE, NOUVEAU_GETPARAM_GRAPH_UNITS, NOUVEAU_GETPARAM_HAS_BO_USAGE,
    NOUVEAU_GETPARAM_HAS_PAGEFLIP, NOUVEAU_GETPARAM_HAS_VMA_TILEMODE, NOUVEAU_GETPARAM_PCI_DEVICE,
    NOUVEAU_GETPARAM_PCI_VENDOR, NOUVEAU_GETPARAM_PTIMER_TIME, NOUVEAU_GETPARAM_VM_VRAM_BASE,
    NOUVEAU_GETPARAM_VRAM_BAR_SIZE, NOUVEAU_GETPARAM_VRAM_USED,
};

use crate::{Refusal, Use};

/// A parameter that `GETPARAM` serves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Param {
    /// The number of the parameter.
    pub id: u32,
    /// The name of its constant in `include/uapi/drm/nouveau_drm.h`.
    pub name: &'static str,
}

macro_rules! params {
    ($($id:ident),* $(,)?) => {
        [$(Param { id: $id, name: stringify!($id) }),*]
    };
}

/// The parameters that `nouveau_abi16_ioctl_getparam` serves.
pub const PARAMS: [Param; 15] = params![
    NOUVEAU_GETPARAM_PCI_VENDOR,
    NOUVEAU_GETPARAM_PCI_DEVICE,
    NOUVEAU_GETPARAM_BUS_TYPE,
    NOUVEAU_GETPARAM_FB_SIZE,
    NOUVEAU_GETPARAM_AGP_SIZE,
    NOUVEAU_GETPARAM_CHIPSET_ID,
    NOUVEAU_GETPARAM_VM_VRAM_BASE,
    NOUVEAU_GETPARAM_GRAPH_UNITS,
    NOUVEAU_GETPARAM_PTIMER_TIME,
    NOUVEAU_GETPARAM_HAS_BO_USAGE,
    NOUVEAU_GETPARAM_HAS_PAGEFLIP,
    NOUVEAU_GETPARAM_EXEC_PUSH_MAX,
    NOUVEAU_GETPARAM_VRAM_BAR_SIZE,
    NOUVEAU_GETPARAM_VRAM_USED,
    NOUVEAU_GETPARAM_HAS_VMA_TILEMODE,
];

/// The parameter `id`, if `GETPARAM` serves it.
#[must_use]
pub fn param(id: u64) -> Option<Param> {
    PARAMS.into_iter().find(|param| u64::from(param.id) == id)
}

pub(crate) struct GetParam;

impl Walk for GetParam {
    type Struct = DrmNouveauGetparam;

    fn walk<V: Visitor>(s: &mut DrmNouveauGetparam, v: &mut V) -> Result<(), V::Error> {
        if param(s.param).is_none() {
            return v.deny(&Refusal::UnknownParam);
        }
        v.uses(Use::Param(s.param))?;
        v.scalar(&mut s.param)?;
        v.scalar(&mut s.value)
    }

    fn selector(s: &DrmNouveauGetparam) -> Option<u32> {
        param(s.param).map(|param| param.id)
    }
}

pub(crate) struct GetZcullInfo;

impl Walk for GetZcullInfo {
    type Struct = DrmNouveauGetZcullInfo;

    fn walk<V: Visitor>(s: &mut DrmNouveauGetZcullInfo, v: &mut V) -> Result<(), V::Error> {
        v.scalar(&mut s.width_align_pixels)?;
        v.scalar(&mut s.height_align_pixels)?;
        v.scalar(&mut s.pixel_squares_by_aliquots)?;
        v.scalar(&mut s.aliquot_total)?;
        v.scalar(&mut s.zcull_region_byte_multiplier)?;
        v.scalar(&mut s.zcull_region_header_size)?;
        v.scalar(&mut s.zcull_subregion_header_size)?;
        v.scalar(&mut s.subregion_count)?;
        v.scalar(&mut s.subregion_width_align_pixels)?;
        v.scalar(&mut s.subregion_height_align_pixels)?;
        v.scalar(&mut s.ctxsw_size)?;
        v.scalar(&mut s.ctxsw_align)
    }
}
