// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;

use ftlproxy_core::walk::Binding;
use ftlproxy_executor::MemoryChange;
use ftlproxy_residency::Resident;
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::{ObjectId, SessionVm};
use vm_memory::GuestMemoryMmap;

use crate::Usage;

pub enum Rewritten {
    Ioctl {
        args: Vec<u8>,
        segments: Vec<u8>,
        changes: Vec<MemoryChange>,
    },
    MemoryOnly {
        args: Vec<u8>,
        changes: Vec<MemoryChange>,
    },
}

pub struct BindContext<'a> {
    pub recorded: &'a [(Option<ObjectId>, Binding)],
    pub memory: &'a GuestMemoryMmap,
    pub usage: &'a Usage,
    pub residents: &'a mut HashMap<ObjectId, Box<dyn Resident>>,
}

pub trait Bind: Send + Sync {
    /// # Errors
    ///
    /// Fails with the error number that the bind fails with in the guest.
    fn rewrite(
        &self,
        args: &[u8],
        segments: &[u8],
        vm: SessionVm,
        context: BindContext<'_>,
    ) -> Result<Rewritten, Errno>;
}
