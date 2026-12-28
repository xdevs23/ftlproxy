// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_core::host::HostVendor;
use ftlproxy_executor::CallError;
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::{ObjectId, QueueId, SessionEvent};
use vm_memory::GuestMemoryMmap;

use super::watches::Purpose;
use super::{Failure, Objects, SessionOps};

impl<R: HostVendor, S: SessionOps + ?Sized> Objects<R, S> {
    /// # Errors
    ///
    /// Fails with the error of the loss or with [`Failure::Completion`].
    pub fn reported(
        &mut self,
        session: &mut S,
        memory: &GuestMemoryMmap,
        events: Vec<SessionEvent>,
    ) -> Result<Vec<SessionEvent>, Failure> {
        let mut changed = Vec::new();
        let mut reported = Vec::new();
        for event in events {
            match event {
                SessionEvent::FenceSignalled(fence) => {
                    let point = fence.point.get();
                    changed.extend(self.usage.completed(fence.queue, point));
                    reported.push(event);
                }
                SessionEvent::WatchFired { watch, result } => {
                    let Some(running) = self.watches.fired(watch) else {
                        continue;
                    };
                    match running.purpose {
                        Purpose::Guest {
                            watch,
                            object,
                            queue,
                        } => {
                            changed.extend(running.changed);
                            changed.push(object);
                            if let Some(queue) = queue {
                                changed.extend(self.queue_ended(queue, result));
                            }
                            reported.push(SessionEvent::WatchFired { watch, result });
                        }
                        Purpose::GuestQueue { watch, queue } => {
                            changed.extend(self.queue_ended(queue, result));
                            reported.push(SessionEvent::WatchFired { watch, result });
                        }
                        Purpose::GuestFile { watch } => {
                            reported.push(SessionEvent::WatchFired { watch, result });
                        }
                        Purpose::Completion {
                            queue,
                            exec,
                            object,
                        } => {
                            let completed = self.completed(session, queue, exec, result)?;
                            changed.extend(completed);
                            changed.push(object);
                        }
                    }
                }
                SessionEvent::Lost(errno) => return Err(CallError::Refused(errno).into()),
                SessionEvent::TimelineSignalled { .. } | SessionEvent::QueueBanned(_) => {
                    reported.push(event);
                }
            }
        }
        self.read_back(session, memory, changed)?;
        Ok(reported)
    }

    pub(super) fn queue_ended(
        &mut self,
        queue: QueueId,
        result: Result<(), Errno>,
    ) -> Vec<ObjectId> {
        if result == Err(Errno::EIO) {
            self.usage.ended(queue)
        } else {
            Vec::new()
        }
    }
}
