// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;

use ftlproxy_core::walk::Completion;
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::{QueueId, SessionVm, VmId};

pub struct Vms(HashMap<SessionVm, Vm>);

struct Vm {
    completion: Completion,
    bind_queue: Option<QueueId>,
}

impl Vm {
    fn new(completion: Completion) -> Vm {
        Vm {
            completion,
            bind_queue: None,
        }
    }
}

impl Vms {
    #[must_use]
    pub fn new(file_vm: Option<Completion>) -> Vms {
        let file_vm = file_vm.map(|completion| (SessionVm::OfFile, Vm::new(completion)));
        Vms(file_vm.into_iter().collect())
    }

    #[must_use]
    pub fn contains(&self, vm: SessionVm) -> bool {
        self.0.contains_key(&vm)
    }

    #[must_use]
    pub fn completion(&self, vm: SessionVm) -> Option<Completion> {
        self.0.get(&vm).map(|vm| vm.completion)
    }

    /// # Errors
    ///
    /// Fails with `EIO` when the session already has a VM with the id, which it keeps.
    pub fn add(&mut self, vm: VmId, completion: Completion) -> Result<(), Errno> {
        let vm = SessionVm::Created(vm);
        if self.0.contains_key(&vm) {
            return Err(Errno::EIO);
        }
        let replaced = self.0.insert(vm, Vm::new(completion));
        debug_assert!(replaced.is_none());
        Ok(())
    }

    /// # Errors
    ///
    /// Fails with `EIO` when the session does not have the VM.
    pub fn remove(&mut self, vm: VmId) -> Result<(), Errno> {
        match self.0.remove(&SessionVm::Created(vm)) {
            Some(_) => Ok(()),
            None => Err(Errno::EIO),
        }
    }

    /// # Errors
    ///
    /// Fails with `ENOENT` when the session does not have the VM, with `EINVAL` when work submitted
    /// in the VM does not signal syncobjs, and with the error that `create` returns.
    pub fn default_bind_queue(
        &mut self,
        vm: SessionVm,
        create: impl FnOnce(Completion) -> Result<QueueId, Errno>,
    ) -> Result<QueueId, Errno> {
        let vm = self.0.get_mut(&vm).ok_or(Errno::ENOENT)?;
        if vm.completion != Completion::Syncobj {
            return Err(Errno::EINVAL);
        }
        if let Some(queue) = vm.bind_queue {
            return Ok(queue);
        }
        let queue = create(vm.completion)?;
        vm.bind_queue = Some(queue);
        Ok(queue)
    }

    /// The default bind queue of the VM `vm`, once a request created it.
    #[must_use]
    pub fn bind_queue(&self, vm: SessionVm) -> Option<QueueId> {
        self.0.get(&vm).and_then(|vm| vm.bind_queue)
    }
}

#[cfg(test)]
mod tests;
