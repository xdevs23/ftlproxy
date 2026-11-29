// SPDX-License-Identifier: GPL-3.0-only

use std::collections::{BTreeMap, HashMap, btree_map, hash_map};

use ftlproxy_core::walk::{Binding, Completion, DriverQueueState, Queue as WalkQueue};
use ftlproxy_log::RecordedId;
use ftlproxy_vm::{Bindings, Mapping, ObjectOffset};
use ftlproxy_wire::OutOfMemory;
use ftlproxy_wire::session::{ObjectId, QueueId, VmId};

mod exec;
mod watch;

use exec::ExecRecords;
pub(crate) use exec::RepeatedExec;

#[derive(Default)]
pub struct Usage {
    vms: BTreeMap<VmId, Vm>,
    queues: HashMap<QueueId, Queue>,
    execs: ExecRecords,
}

struct Vm {
    bindings: Bindings<Vec<Mapping<ObjectId>>>,
    completion: Completion,
}

struct Queue {
    vm: VmId,
    state: DriverQueueState,
}

impl Usage {
    pub(crate) fn add_vm(&mut self, vm: VmId, completion: Completion) -> Result<(), RecordedId> {
        let btree_map::Entry::Vacant(slot) = self.vms.entry(vm) else {
            return Err(RecordedId::Vm(vm.get()));
        };
        let bindings = Bindings::new(Vec::new());
        let _record_reached_later_by_its_id = slot.insert(Vm {
            bindings,
            completion,
        });
        Ok(())
    }

    pub(crate) fn remove_vm(&mut self, vm: VmId) {
        let _destroyed = self.vms.remove(&vm);
    }

    pub(crate) fn add_queue(
        &mut self,
        queue: QueueId,
        vm: VmId,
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

    pub(crate) fn reserve(&mut self, vm: VmId, operations: usize) -> Result<(), OutOfMemory> {
        match self.vms.get_mut(&vm) {
            Some(vm) => vm.bindings.reserve(operations),
            None => Ok(()),
        }
    }

    pub(crate) fn bound(&mut self, vm: VmId, binds: Vec<(Option<ObjectId>, Binding)>) {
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
    pub fn bindings(&self, vm: VmId) -> Bindings<Vec<Mapping<ObjectId>>> {
        self.vms
            .get(&vm)
            .map_or_else(|| Bindings::new(Vec::new()), |vm| vm.bindings.clone())
    }

    #[must_use]
    pub fn object_mappings(&self, vm: VmId, object: ObjectId) -> Vec<std::ops::Range<u64>> {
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
    pub fn every_mapping_of(&self, object: ObjectId) -> Vec<(VmId, std::ops::Range<u64>)> {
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

    fn mapped(&self, vm: VmId, keep: impl Fn(&Mapping<ObjectId>) -> bool) -> Vec<ObjectId> {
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
