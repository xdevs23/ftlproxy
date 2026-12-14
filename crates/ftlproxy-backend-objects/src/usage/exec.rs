// SPDX-License-Identifier: GPL-3.0-only

use std::collections::btree_map;
use std::collections::{BTreeMap, HashMap};

use ftlproxy_wire::session::{Fence, ObjectId, QueueId};

use super::{Usage, selected};

#[derive(Debug)]
pub(crate) struct RepeatedExec;

#[derive(Default)]
pub(super) struct ExecRecords {
    by_queue: HashMap<QueueId, BTreeMap<u64, Vec<ObjectId>>>,
    last_number: u64,
}

impl ExecRecords {
    pub(super) fn is_empty(&self) -> bool {
        self.by_queue.is_empty()
    }

    pub(super) fn ended(&mut self, queue: QueueId) -> Vec<ObjectId> {
        let execs = self.by_queue.remove(&queue).unwrap_or_default();
        execs.into_values().flatten().collect()
    }

    fn next_number(&mut self) -> u64 {
        self.last_number += 1;
        self.last_number
    }

    fn record(
        &mut self,
        queue: QueueId,
        exec: u64,
        changed: Vec<ObjectId>,
    ) -> Result<(), RepeatedExec> {
        if changed.is_empty() {
            return Ok(());
        }
        let execs = self.by_queue.entry(queue).or_default();
        let btree_map::Entry::Vacant(slot) = execs.entry(exec) else {
            return Err(RepeatedExec);
        };
        let _record_reached_later_by_its_point = slot.insert(changed);
        Ok(())
    }

    fn has_unreported(&self, queue: QueueId) -> bool {
        self.by_queue
            .get(&queue)
            .is_some_and(|execs| !execs.is_empty())
    }

    fn completed(&mut self, queue: QueueId, exec: u64) -> Vec<ObjectId> {
        let Some(execs) = self.by_queue.get_mut(&queue) else {
            return Vec::new();
        };
        let later = match exec.checked_add(1) {
            Some(next) => execs.split_off(&next),
            None => BTreeMap::new(),
        };
        let completed = std::mem::replace(execs, later);
        if execs.is_empty() {
            drop(self.by_queue.remove(&queue));
        }
        completed.into_values().flatten().collect()
    }
}

impl Usage {
    pub(crate) fn has_exec_records(&self) -> bool {
        !self.execs.is_empty()
    }

    pub(crate) fn ended(&mut self, queue: QueueId) -> Vec<ObjectId> {
        self.execs.ended(queue)
    }

    pub(crate) fn used_by_exec(&self, queue: QueueId) -> Vec<ObjectId> {
        let queue = self.queues.get(&queue);
        queue.map_or_else(Vec::new, |queue| self.mapped(queue.vm, |_| true))
    }

    pub(crate) fn submitted(
        &mut self,
        fence: Fence,
        synced: Option<impl FnMut(ObjectId) -> bool>,
    ) -> Result<(), RepeatedExec> {
        let changed = self.changed_by_exec(fence.queue, synced);
        self.execs.record(fence.queue, fence.point.get(), changed)
    }

    pub(crate) fn submitted_without_point(
        &mut self,
        queue: QueueId,
        synced: Option<impl FnMut(ObjectId) -> bool>,
    ) -> Option<u64> {
        if !self.queues.contains_key(&queue) {
            return None;
        }
        let number = self.execs.next_number();
        let changed = self.changed_by_exec(queue, synced);
        self.execs
            .record(queue, number, changed)
            .expect("the number of an exec without a point grows with each exec");
        self.execs.has_unreported(queue).then_some(number)
    }

    pub(crate) fn completed(&mut self, queue: QueueId, exec: u64) -> Vec<ObjectId> {
        self.execs.completed(queue, exec)
    }

    fn changed_by_exec(
        &self,
        queue: QueueId,
        synced: Option<impl FnMut(ObjectId) -> bool>,
    ) -> Vec<ObjectId> {
        let Some(queue) = self.queues.get(&queue) else {
            return Vec::new();
        };
        selected(|| self.mapped(queue.vm, |mapping| mapping.writable), synced)
    }
}

#[cfg(test)]
mod tests;
