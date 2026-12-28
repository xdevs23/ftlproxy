// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_core::host::HostVendor;
use ftlproxy_executor::CallError;
use ftlproxy_residency::ExecutorForm;
use ftlproxy_wire::session::{QueueWatch, Watch, WatchId};
use ftlproxy_wire::{Errno, SessionFile};
use vm_memory::GuestMemoryMmap;

use super::sync::synced_objects;
use super::watches::Purpose;
use super::{Failure, Objects, SessionOps};

impl<R: HostVendor, S: SessionOps + ?Sized> Objects<R, S> {
    /// # Errors
    ///
    /// Fails with `EBUSY` for an id of a watch of the guest that runs, and with the error of the
    /// executor otherwise.
    pub fn watch(
        &mut self,
        session: &mut S,
        memory: &GuestMemoryMmap,
        watch: Watch,
    ) -> Result<(), CallError> {
        if self.watches.of_guest(watch.watch).is_some() {
            return Err(Errno::EBUSY.into());
        }
        if self.synced > 0 {
            let used = self.usage.used_by_watch(watch.object);
            self.write_back(session, memory, used)?;
        }
        let id = self.watches.next();
        let guest = self.residents.get_mut(&watch.object).and_then(|resident| {
            match resident.executor_form() {
                ExecutorForm::GuestPages(runs) => Some(runs),
                _ => None,
            }
        });
        if let Some(runs) = guest {
            let memory = runs.watch(memory, watch.offset)?;
            session.in_process().ok_or(Errno::EINVAL)?.watch_memory(
                Watch {
                    watch: id.into(),
                    ..watch
                },
                memory,
            )?;
        } else {
            session.watch(Watch {
                watch: id.into(),
                ..watch
            })?;
        }
        let synced = synced_objects(&mut self.residents, self.synced);
        let changed = self.usage.changed_by_watch(watch.object, synced);
        let purpose = Purpose::Guest {
            watch: watch.watch,
            object: watch.object,
            queue: watch.queue,
        };
        self.watches.insert(id, purpose, changed);
        Ok(())
    }

    /// # Errors
    /// Fails with a [`Failure`] naming the cause.
    pub fn watch_queue(
        &mut self,
        session: &mut S,
        memory: &GuestMemoryMmap,
        watch: QueueWatch,
    ) -> Result<(), Failure> {
        if self.watches.of_guest(watch.watch).is_some() {
            return Err(Failure::Call(Errno::EBUSY.into()));
        }
        let id = self.watches.next();
        let started = session.watch_queue(QueueWatch {
            watch: id.into(),
            ..watch
        });
        if let Err(CallError::Refused(errno)) = &started {
            let ended = self.queue_ended(watch.queue, Err(*errno));
            self.read_back(session, memory, ended)?;
        }
        started?;
        let purpose = Purpose::GuestQueue {
            watch: watch.watch,
            queue: watch.queue,
        };
        self.watches.insert(id, purpose, Vec::new());
        Ok(())
    }

    /// # Errors
    ///
    /// Fails with `ENODEV` on a render session, with `EBUSY` for an id of a watch of the guest
    /// that runs, and with the error of the executor otherwise.
    pub fn watch_file(&mut self, session: &mut S, watch: WatchId) -> Result<(), CallError> {
        if self.registry.file() == SessionFile::Render {
            return Err(Errno::ENODEV.into());
        }
        if self.watches.of_guest(watch).is_some() {
            return Err(Errno::EBUSY.into());
        }
        let id = self.watches.next();
        session.watch_file(id.into())?;
        self.watches
            .insert(id, Purpose::GuestFile { watch }, Vec::new());
        Ok(())
    }

    /// # Errors
    ///
    /// Fails with the error of the executor.
    pub fn cancel_watch(&mut self, session: &mut S, watch: WatchId) -> Result<(), CallError> {
        let Some(id) = self.watches.of_guest(watch) else {
            return Ok(());
        };
        session.cancel_watch(id.into())?;
        let _changes_of_cancelled_watch = self.watches.end(id);
        Ok(())
    }
}
