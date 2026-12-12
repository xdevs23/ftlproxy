// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The implementation of [`Driver`] for [`Amdgpu`]: the ioctls that the guest forwards, the guest
//! rewrites of `AMDGPU_INFO` memory data, `GEM_MMAP`, which the guest handles itself, and the
//! objects for memory of the caller.

use ftlproxy_core::driver::{Create, Driver, DriverState, GuestServices, Rewrite};
use ftlproxy_core::walk::Operation;
use ftlproxy_uapi_amdgpu::{
    AMDGPU_GEM_DOMAIN_GTT, AMDGPU_INFO_MEMORY, AMDGPU_INFO_VRAM_GTT, AMDGPU_IOCTLS,
    DrmAmdgpuGemCreate, DrmAmdgpuGemCreateIn, DrmAmdgpuGemCreateOut, DrmAmdgpuGemMmap,
    DrmAmdgpuGemMmapIn, DrmAmdgpuGemMmapOut,
};
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::ObjectId;
use zerocopy::{FromBytes, Immutable, IntoBytes};

use crate::nr::{
    BO_LIST, CS, CTX, GEM_CREATE, GEM_METADATA, GEM_MMAP, GEM_OP, GEM_VA, GEM_WAIT_IDLE, INFO, VM,
    WAIT_CS, WAIT_FENCES,
};
use crate::rewrite::{self, Changes};
use crate::{Amdgpu, info_query};

/// A guest rewrite of amdgpu.
pub struct GuestRewrite {
    /// The operation whose data it rewrites.
    pub operation: Operation,
    /// The rewrite.
    pub rewrite: Rewrite,
    /// The fields it changes.
    pub changes: Changes,
}

pub(crate) const FORWARDED: &[u32] = &[
    GEM_CREATE,
    CTX,
    BO_LIST,
    CS,
    INFO,
    GEM_METADATA,
    GEM_WAIT_IDLE,
    GEM_VA,
    WAIT_CS,
    GEM_OP,
    WAIT_FENCES,
    VM,
];

/// Every guest rewrite of amdgpu.
pub const REWRITES: &[GuestRewrite] = &[
    GuestRewrite {
        operation: info_query(AMDGPU_INFO_MEMORY),
        rewrite: Rewrite::SystemMemory(rewrite::memory_info),
        changes: rewrite::MEMORY_CHANGES,
    },
    GuestRewrite {
        operation: info_query(AMDGPU_INFO_VRAM_GTT),
        rewrite: Rewrite::SystemMemory(rewrite::vram_gtt),
        changes: rewrite::VRAM_GTT_CHANGES,
    },
];

fn mmap_offset(args: &mut DrmAmdgpuGemMmap, guest: &mut dyn GuestServices) -> Result<(), Errno> {
    let input: DrmAmdgpuGemMmapIn = *zerocopy::transmute_ref!(args);
    if input.pad != 0 {
        return Err(Errno::EINVAL);
    }
    let addr_ptr = guest.mmap_offset(input.handle)?;
    let out: &mut DrmAmdgpuGemMmapOut = zerocopy::transmute_mut!(args);
    out.addr_ptr = addr_ptr;
    Ok(())
}

impl Driver for Amdgpu {
    fn commands(&self) -> &'static [Option<ftlproxy_uapi::Ioctl>] {
        &AMDGPU_IOCTLS
    }

    fn forwards(&self, nr: u32) -> bool {
        FORWARDED.contains(&nr)
    }

    fn local(
        &self,
        nr: u32,
        args: &mut [u8],
        guest: &mut dyn GuestServices,
    ) -> Option<Result<(), Errno>> {
        match nr {
            GEM_MMAP => Some(run_on_copy(args, |args| mmap_offset(args, guest))),
            _ => None,
        }
    }

    fn rewrite(&self, operation: Operation) -> Option<&'static Rewrite> {
        REWRITES
            .iter()
            .find(|rewrite| rewrite.operation == operation)
            .map(|rewrite| &rewrite.rewrite)
    }

    fn create_memory_object(
        &self,
        size: u64,
        _state: &mut DriverState,
        create: &mut Create<'_>,
    ) -> Result<ObjectId, Errno> {
        let mut args = DrmAmdgpuGemCreate::default();
        let input: &mut DrmAmdgpuGemCreateIn = zerocopy::transmute_mut!(&mut args);
        *input = DrmAmdgpuGemCreateIn {
            bo_size: size,
            alignment: 0,
            domains: u64::from(AMDGPU_GEM_DOMAIN_GTT),
            domain_flags: 0,
        };
        create(GEM_CREATE, args.as_mut_bytes())?;
        let out: &DrmAmdgpuGemCreateOut = zerocopy::transmute_ref!(&args.bindgen_union_field[0]);
        ObjectId::new(out.handle).ok_or(Errno::EIO)
    }
}

fn run_on_copy<T: FromBytes + IntoBytes + Immutable>(
    args: &mut [u8],
    run: impl FnOnce(&mut T) -> Result<(), Errno>,
) -> Result<(), Errno> {
    let mut copy = T::read_from_bytes(args).map_err(|_| Errno::EINVAL)?;
    let result = run(&mut copy);
    copy.write_to(args).map_err(|_| Errno::EINVAL)?;
    result
}
