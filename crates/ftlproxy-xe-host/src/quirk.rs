// SPDX-License-Identifier: GPL-3.0-only

use core::ops::RangeInclusive;

use ftlproxy_uapi_xe::DrmXeGt;

mod xe2;
mod xe3;

const QUIRKS: &[&Quirk] = &[&xe2::QUIRK, &xe3::QUIRK];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GraphicsVersion {
    pub(crate) major: u16,
}

impl GraphicsVersion {
    #[must_use]
    pub(crate) fn of_gt(gt: &DrmXeGt) -> GraphicsVersion {
        GraphicsVersion {
            major: gt.ip_ver_major,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Platform {
    pub(crate) coherent_pat: u16,
    pub(crate) mem_copy: Option<MemCopyFacts>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MemCopyFacts {
    pub(crate) uncached_mocs: u32,
}

#[derive(Debug)]
struct Quirk {
    graphics_major: RangeInclusive<u16>,
    platform: Platform,
}

#[must_use]
pub(crate) fn platform(version: GraphicsVersion) -> Option<&'static Platform> {
    platform_in(QUIRKS, version)
}

fn platform_in<'a>(quirks: &[&'a Quirk], version: GraphicsVersion) -> Option<&'a Platform> {
    quirks
        .iter()
        .find(|quirk| quirk.graphics_major.contains(&version.major))
        .map(|quirk| &quirk.platform)
}

#[cfg(test)]
mod tests;
