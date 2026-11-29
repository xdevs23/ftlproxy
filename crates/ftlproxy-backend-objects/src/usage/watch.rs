// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_vm::Mapping;
use ftlproxy_wire::session::ObjectId;

use super::{Usage, selected};

impl Usage {
    pub(crate) fn used_by_watch(&self, object: ObjectId) -> Vec<ObjectId> {
        self.around(object, |_| true)
    }

    pub(crate) fn changed_by_watch(
        &self,
        object: ObjectId,
        synced: Option<impl FnMut(ObjectId) -> bool>,
    ) -> Vec<ObjectId> {
        selected(|| self.around(object, |mapping| mapping.writable), synced)
    }

    fn around(&self, object: ObjectId, keep: fn(&Mapping<ObjectId>) -> bool) -> Vec<ObjectId> {
        let mut objects = vec![object];
        for (id, vm) in &self.vms {
            let mappings = vm.bindings.mappings();
            if mappings
                .iter()
                .any(|mapping| mapping.object == Some(object))
            {
                objects.extend(self.mapped(*id, keep));
            }
        }
        objects
    }
}

#[cfg(test)]
mod tests;
