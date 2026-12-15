// SPDX-License-Identifier: GPL-3.0-only

use std::collections::{BTreeMap, HashMap, btree_map, hash_map};

use ftlproxy_core::walk::{Binding, Completion, DriverQueueState, Queue as WalkQueue};
use ftlproxy_log::RecordedId;
use ftlproxy_vm::{Bindings, Mapping, ObjectOffset};
use ftlproxy_wire::OutOfMemory;
use ftlproxy_wire::session::{ObjectId, QueueId, SessionVm, VmId};

mod exec;
mod watch;

use exec::ExecRecords;
pub(crate) use exec::RepeatedExec;

pub struct Usage {
    vms: BTreeMap<SessionVm, Vm>,
    queues: HashMap<QueueId, Queue>,
    execs: ExecRecords,
}

struct Vm {
    bindings: Bindings<Vec<Mapping<ObjectId>>>,
    completion: Completion,
}

struct Queue {
    vm: SessionVm,
    state: DriverQueueState,
}

impl Vm {
    fn new(completion: Completion) -> Vm {
        Vm {
            bindings: Bindings::new(Vec::new()),
            completion,
        }
    }
}

impl Usage {
    /// The usage of a session that opens: no VM but the implicit one of the file, which the
    /// driver has when `file_vm` states how its work completes.
    #[must_use]
    pub fn new(file_vm: Option<Completion>) -> Usage {
        let file_vm = file_vm.map(|completion| (SessionVm::OfFile, Vm::new(completion)));
        Usage {
            vms: file_vm.into_iter().collect(),
            queues: HashMap::new(),
            execs: ExecRecords::default(),
        }
    }

    pub(crate) fn add_vm(&mut self, vm: VmId, completion: Completion) -> Result<(), RecordedId> {
        let btree_map::Entry::Vacant(slot) = self.vms.entry(SessionVm::Created(vm)) else {
            return Err(RecordedId::Vm(vm.get()));
        };
        let _record_reached_later_by_its_id = slot.insert(Vm::new(completion));
        Ok(())
    }

    pub(crate) fn has_vm(&self, vm: SessionVm) -> bool {
        self.vms.contains_key(&vm)
    }

    pub(crate) fn vm_completion(&self, vm: SessionVm) -> Option<Completion> {
        self.vms.get(&vm).map(|vm| vm.completion)
    }

    pub(crate) fn remove_vm(&mut self, vm: VmId) {
        let _destroyed = self.vms.remove(&SessionVm::Created(vm));
    }

    pub(crate) fn add_queue(
        &mut self,
        queue: QueueId,
        vm: SessionVm,
        state: DriverQueueState,
    ) -> Result<(), RecordedId> {
        let hash_map::Entry::Vacant(slot) = self.queues.entry(queue) else {
            return Err(RecordedId::Queue(queue.get()));
        };
        let _record_reached_later_by_its_id = slot.insert(Queue { vm, state });
        Ok(())
    }

    pub(crate) fn queue(&self, queue: QueueId) -> Option<WalkQueue> {
        let queue = self.queues.get(&queue)?;
        let vm = self.vms.get(&queue.vm)?;
        Some(WalkQueue {
            state: queue.state,
            completion: vm.completion,
        })
    }

    pub(crate) fn remove_queue(&mut self, queue: QueueId) -> Vec<ObjectId> {
        let _destroyed = self.queues.remove(&queue);
        self.execs.ended(queue)
    }

    pub(crate) fn reserve(&mut self, vm: SessionVm, operations: usize) -> Result<(), OutOfMemory> {
        match self.vms.get_mut(&vm) {
            Some(vm) => vm.bindings.reserve(operations),
            None => Ok(()),
        }
    }

    pub(crate) fn bound(&mut self, vm: SessionVm, binds: Vec<(Option<ObjectId>, Binding)>) {
        let Some(vm) = self.vms.get_mut(&vm) else {
            return;
        };
        for (object, binding) in binds {
            vm.bindings
                .apply(object, binding)
                .expect("Usage::reserve made room for every operation of a bind before the call");
        }
    }

    pub(crate) fn object_at(
        &self,
        queue: QueueId,
        addr: u64,
        len: usize,
    ) -> Option<ObjectOffset<ObjectId>> {
        let queue = self.queues.get(&queue)?;
        self.vms.get(&queue.vm)?.bindings.object_at(addr, len)
    }

    #[must_use]
    pub fn bindings(&self, vm: SessionVm) -> Bindings<Vec<Mapping<ObjectId>>> {
        self.vms
            .get(&vm)
            .map_or_else(|| Bindings::new(Vec::new()), |vm| vm.bindings.clone())
    }

    #[must_use]
    pub fn object_mappings(&self, vm: SessionVm, object: ObjectId) -> Vec<std::ops::Range<u64>> {
        let Some(vm) = self.vms.get(&vm) else {
            return Vec::new();
        };
        vm.bindings
            .mappings()
            .iter()
            .filter(|mapping| mapping.object == Some(object))
            .map(|mapping| mapping.start..mapping.end)
            .collect()
    }

    #[must_use]
    pub fn every_mapping_of(&self, object: ObjectId) -> Vec<(SessionVm, std::ops::Range<u64>)> {
        self.vms
            .keys()
            .flat_map(|&vm| {
                self.object_mappings(vm, object)
                    .into_iter()
                    .map(move |range| (vm, range))
            })
            .collect()
    }

    pub(crate) fn remove_object(&mut self, object: ObjectId) {
        for vm in self.vms.values_mut() {
            vm.bindings
                .apply(Some(object), Binding::UnmapAll)
                .expect("removing an object allocates nothing");
        }
    }

    fn mapped(&self, vm: SessionVm, keep: impl Fn(&Mapping<ObjectId>) -> bool) -> Vec<ObjectId> {
        let mappings = self.vms.get(&vm).map(|vm| vm.bindings.mappings());
        let mappings = mappings.unwrap_or_default().iter();
        mappings
            .filter(|mapping| keep(mapping))
            .filter_map(|mapping| mapping.object)
            .collect()
    }
}

fn selected(
    objects: impl FnOnce() -> Vec<ObjectId>,
    synced: Option<impl FnMut(ObjectId) -> bool>,
) -> Vec<ObjectId> {
    let Some(mut synced) = synced else {
        return Vec::new();
    };
    let mut objects = objects();
    objects.retain(|&object| synced(object));
    objects
}

#[cfg(test)]
mod tests;
