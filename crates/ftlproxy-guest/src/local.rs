// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use ftlproxy_core::driver::{Condition, GuestServices};
use ftlproxy_core::rewrite::ClockId;
use ftlproxy_core::walk::{FactObject, ObjectFact};
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::QueueId;

use crate::wait::{self, Waits};
use crate::{Facts, File, UserMemory};

pub(crate) struct LocalCall<'a, F, M> {
    file: &'a mut F,
    memory: &'a mut M,
    waits: &'a mut dyn Waits,
    facts: &'a mut dyn Facts,
}

impl<'a, F, M> LocalCall<'a, F, M> {
    pub(crate) fn new(
        file: &'a mut F,
        memory: &'a mut M,
        waits: &'a mut dyn Waits,
        facts: &'a mut dyn Facts,
    ) -> Self {
        LocalCall {
            file,
            memory,
            waits,
            facts,
        }
    }
}

impl<F: File, M: UserMemory> GuestServices for LocalCall<'_, F, M> {
    fn mmap_offset(&mut self, handle: u32) -> Result<u64, Errno> {
        let object = FactObject::Handle(handle);
        self.file.object_fact(object, ObjectFact::MmapOffset)
    }

    fn check_queue(&mut self, queue: QueueId) -> Result<(), Errno> {
        self.file.queue(queue).map(|_| ())
    }

    fn queue_banned(&mut self, queue: QueueId) -> Result<bool, Errno> {
        self.file.queue_banned(queue)
    }

    fn clock(&mut self, clock: ClockId) -> Result<u64, Errno> {
        self.facts.clock(clock)
    }

    fn ticks(&mut self, timeout: i64, absolute: bool) -> u64 {
        self.waits.ticks(timeout, absolute)
    }

    fn wait(
        &mut self,
        addr: u64,
        condition: Condition,
        queue: Option<QueueId>,
        ticks: u64,
    ) -> Result<(), Errno> {
        wait::wait(self.waits, self.memory, addr, condition, queue, ticks)
    }
}
