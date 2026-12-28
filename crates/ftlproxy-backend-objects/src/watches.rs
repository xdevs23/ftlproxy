// SPDX-License-Identifier: GPL-3.0-only

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::ops::RangeBounds;

use ftlproxy_wire::session::{ObjectId, QueueId, WatchId};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct HostWatch(WatchId);

impl From<HostWatch> for WatchId {
    fn from(watch: HostWatch) -> WatchId {
        watch.0
    }
}

impl fmt::Display for HostWatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "watch {} on the executor", self.0.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Purpose {
    Guest {
        watch: WatchId,
        object: ObjectId,
        queue: Option<QueueId>,
    },
    GuestQueue {
        watch: WatchId,
        queue: QueueId,
    },
    GuestFile {
        watch: WatchId,
    },
    Completion {
        queue: QueueId,
        exec: u64,
        object: ObjectId,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Running {
    pub(crate) purpose: Purpose,
    pub(crate) changed: Vec<ObjectId>,
}

#[derive(Default)]
pub(crate) struct Watches {
    running: HashMap<HostWatch, Running>,
    guest: HashMap<WatchId, HostWatch>,
    completions: HashMap<QueueId, BTreeMap<u64, HostWatch>>,
    last: u32,
}

impl Watches {
    pub(crate) fn next(&mut self) -> HostWatch {
        loop {
            self.last = self.last.wrapping_add(1);
            let id = HostWatch(WatchId(self.last));
            if !self.running.contains_key(&id) {
                return id;
            }
        }
    }

    pub(crate) fn insert(&mut self, id: HostWatch, purpose: Purpose, changed: Vec<ObjectId>) {
        let earlier = match purpose {
            Purpose::Guest { watch, .. }
            | Purpose::GuestQueue { watch, .. }
            | Purpose::GuestFile { watch } => self.guest.insert(watch, id),
            Purpose::Completion { queue, exec, .. } => {
                self.completions.entry(queue).or_default().insert(exec, id)
            }
        };
        let replaced = self.running.insert(id, Running { purpose, changed });
        assert!(
            earlier.is_none() && replaced.is_none(),
            "{id} is the only watch of {purpose:?}"
        );
    }

    pub(crate) fn of_guest(&self, watch: WatchId) -> Option<HostWatch> {
        self.guest.get(&watch).copied()
    }

    pub(crate) fn fired(&mut self, watch: WatchId) -> Option<Running> {
        self.end(HostWatch(watch))
    }

    #[must_use]
    pub(crate) fn end(&mut self, id: HostWatch) -> Option<Running> {
        let running = self.running.remove(&id)?;
        let purpose = running.purpose;
        let recorded = match purpose {
            Purpose::Guest { watch, .. }
            | Purpose::GuestQueue { watch, .. }
            | Purpose::GuestFile { watch } => self.guest.remove(&watch),
            Purpose::Completion { queue, exec, .. } => self.remove_completion(queue, exec),
        };
        assert_eq!(recorded, Some(id), "{id} is the only watch of {purpose:?}");
        Some(running)
    }

    fn remove_completion(&mut self, queue: QueueId, exec: u64) -> Option<HostWatch> {
        let watches = self.completions.get_mut(&queue)?;
        let removed = watches.remove(&exec);
        if watches.is_empty() {
            let _empty = self.completions.remove(&queue);
        }
        removed
    }

    pub(crate) fn end_completions(
        &mut self,
        queue: QueueId,
        execs: impl RangeBounds<u64>,
    ) -> Vec<HostWatch> {
        let Some(watches) = self.completions.get(&queue) else {
            return Vec::new();
        };
        let selected: Vec<HostWatch> = watches.range(execs).map(|(_, id)| *id).collect();
        self.end_all(selected)
    }

    pub(crate) fn end_guest_on(&mut self, queue: QueueId) -> Vec<(HostWatch, WatchId)> {
        let mut selected: Vec<(HostWatch, WatchId)> = (self.running.iter())
            .filter_map(|(id, running)| match running.purpose {
                Purpose::Guest {
                    watch,
                    queue: Some(on),
                    ..
                }
                | Purpose::GuestQueue { watch, queue: on }
                    if on == queue =>
                {
                    Some((*id, watch))
                }
                _ => None,
            })
            .collect();
        selected.sort_unstable();
        let ended = selected.into_iter();
        ended.filter(|(id, _)| self.end(*id).is_some()).collect()
    }

    pub(crate) fn end_completions_in(&mut self, object: ObjectId) -> Vec<HostWatch> {
        let mut selected: Vec<HostWatch> = (self.running.iter())
            .filter(|(_, running)| {
                matches!(running.purpose, Purpose::Completion { object: fence, .. } if fence == object)
            })
            .map(|(id, _)| *id)
            .collect();
        selected.sort_unstable();
        self.end_all(selected)
    }

    fn end_all(&mut self, selected: Vec<HostWatch>) -> Vec<HostWatch> {
        let ended = selected.into_iter();
        ended.filter(|id| self.end(*id).is_some()).collect()
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use super::*;

    fn guest(watch: u32) -> Purpose {
        Purpose::Guest {
            watch: WatchId(watch),
            object: ObjectId::new(1).unwrap(),
            queue: None,
        }
    }

    fn completion(exec: u64, object: u32) -> Purpose {
        Purpose::Completion {
            queue: QueueId(NonZeroU32::MIN),
            exec,
            object: ObjectId::new(object).unwrap(),
        }
    }

    #[test]
    fn an_id_comes_back_only_once_no_watch_runs_with_it() {
        let mut watches = Watches::default();
        let first = watches.next();
        let changed = vec![ObjectId::new(2).unwrap()];
        watches.insert(first, guest(9), changed.clone());
        watches.last = u32::MAX;
        assert_eq!(watches.next(), HostWatch(WatchId(0)));
        assert_ne!(watches.next(), first, "{first} runs");
        assert_eq!(watches.of_guest(WatchId(9)), Some(first));
        let running = Running {
            purpose: guest(9),
            changed,
        };
        assert_eq!(watches.fired(first.into()), Some(running));
        assert_eq!(watches.fired(first.into()), None, "a watch ends once");
        assert_eq!(watches.of_guest(WatchId(9)), None);
    }

    #[test]
    #[should_panic(expected = "is the only watch")]
    fn a_watch_of_the_guest_runs_once() {
        let mut watches = Watches::default();
        let (id, other) = (watches.next(), watches.next());
        watches.insert(id, guest(9), Vec::new());
        watches.insert(other, guest(9), Vec::new());
    }

    #[test]
    fn the_completions_of_a_queue_end_by_their_execs_or_their_object() {
        let mut watches = Watches::default();
        let ids: Vec<HostWatch> = [(1, 5), (2, 6), (4, 5)]
            .into_iter()
            .map(|(exec, object)| {
                let id = watches.next();
                watches.insert(id, completion(exec, object), Vec::new());
                id
            })
            .collect();
        assert_eq!(
            watches.end_completions_in(ObjectId::new(6).unwrap()),
            [ids[1]]
        );
        let queue = QueueId(NonZeroU32::MIN);
        assert_eq!(watches.end_completions(queue, ..4), [ids[0]]);
        assert_eq!(watches.end_completions(queue, ..4), [], "they ended");
        assert_eq!(watches.end_completions(queue, ..), [ids[2]]);
        assert_eq!(watches.fired(ids[2].into()), None);
    }

    #[test]
    fn the_end_of_a_queue_ends_the_watches_of_the_guest_on_it_and_no_other() {
        let mut watches = Watches::default();
        let (queue, other) = (QueueId(NonZeroU32::MIN), QueueId(NonZeroU32::MAX));
        let on_value = |watch, queue| Purpose::Guest {
            watch: WatchId(watch),
            object: ObjectId::new(1).unwrap(),
            queue,
        };
        let on_queue = |watch, queue| Purpose::GuestQueue {
            watch: WatchId(watch),
            queue,
        };
        let purposes = [
            on_value(1, Some(queue)),
            on_queue(2, queue),
            on_value(3, None),
            on_queue(4, other),
            completion(1, 1),
        ];
        let ids: Vec<HostWatch> = (purposes.into_iter())
            .map(|purpose| {
                let id = watches.next();
                watches.insert(id, purpose, Vec::new());
                id
            })
            .collect();
        let ended = [(ids[0], WatchId(1)), (ids[1], WatchId(2))];
        assert_eq!(watches.end_guest_on(queue), ended);
        assert_eq!(watches.end_guest_on(queue), [], "they ended");
        assert_eq!(watches.of_guest(WatchId(2)), None);
        assert_eq!(watches.of_guest(WatchId(3)), Some(ids[2]));
        assert_eq!(watches.end_completions(queue, ..), [ids[4]]);
    }
}
