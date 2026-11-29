// SPDX-License-Identifier: GPL-3.0-only

use super::{MemCopyFacts, Platform, Quirk};

pub(super) const QUIRK: Quirk = Quirk {
    graphics_major: 30..=30,
    platform: Platform {
        // PAT index 1 is uncompressed and 1-way coherent: `xe3_lpg_pat_table` in xe_pat.c of Linux 7.2.9,
        // checked on 2026-11-28: <https://git.kernel.org/pub/scm/linux/kernel/git/stable/linux.git/tree/drivers/gpu/drm/xe/xe_pat.c?h=v7.2.9>
        coherent_pat: 1,
        // The version has `MEM_COPY` (`has_mem_copy_instr` in xe_pci.c of Linux 7.2.9, checked on
        // 2026-11-28): <https://git.kernel.org/pub/scm/linux/kernel/git/stable/linux.git/tree/drivers/gpu/drm/xe/xe_pci.c?h=v7.2.9>
        mem_copy: Some(MemCopyFacts {
            // MOCS index 3 is uncached: `xe2_mocs_table` in xe_mocs.c of Linux 7.2.9, checked on
            // 2026-11-28: <https://git.kernel.org/pub/scm/linux/kernel/git/stable/linux.git/tree/drivers/gpu/drm/xe/xe_mocs.c?h=v7.2.9>
            uncached_mocs: 3,
        }),
    },
};
